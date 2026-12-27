import { useEffect, useRef, useState } from "react";
import type { ConnectCommand, ConnectDevice, ConnectPlayback, ConnectState } from "@shared/types";
import { useT } from "@/i18n";
import { connectActions, useConnect } from "@/state/connect";
import { player, usePlayer } from "@/state/player";
import { useRoom } from "@/state/room";
import { useUi } from "@/state/ui";

const REMOTE_DEBOUNCE_MS = 150;

export interface ConnectBarState {
  connectState: ConnectState;
  connectOpen: boolean;
  setConnectOpen: (open: boolean) => void;
  /** True when another device is active on the account and we are not in a listening room. */
  remoteActive: boolean;
  remoteDevice: ConnectDevice | null;
  remotePlayback: ConnectPlayback | null;
  /** True when the main player bar should display and control the remote device (local player is idle/paused). */
  showRemote: boolean;
  shownRemote: ConnectPlayback | null;
  remoteDurationS: number;
  remotePos: number;
  remoteVolume: number;
  remoteMuted: boolean;
  onRemoteError: () => void;
  /** Sends a command directly to the active remote device (e.g. from the remote banner pill). */
  sendToRemote: (cmd: ConnectCommand) => void;
  onTransferHere: () => void;
  onToggle: () => void;
  onPrev: () => void;
  onNext: () => void;
  onShuffle: () => void;
  onRepeat: () => void;
  onRemoteSeek: (pos: number) => void;
  onSetVolume: (next: number) => void;
  onToggleMute: () => void;
}

/**
 * Computes a smoothly advancing playback position for a remote device without calling Date.now() during render.
 */
export function useRemotePosition(playback: ConnectPlayback | null, serverNow: number, durationS: number): number {
  const [tickState, setTickState] = useState<{ at: number; elapsed: number }>({ at: 0, elapsed: 0 });
  const clockOffsetRef = useRef(0);

  useEffect(() => {
    if (!playback?.playing) return;
    clockOffsetRef.current = serverNow > 0 ? serverNow - Date.now() : 0;
    const at = playback.at;
    const tick = () => {
      setTickState({ at, elapsed: Math.max(0, (Date.now() + clockOffsetRef.current - at) / 1000) });
    };
    const immediate = window.setTimeout(tick, 0);
    const interval = window.setInterval(tick, 500);
    return () => {
      window.clearTimeout(immediate);
      window.clearInterval(interval);
    };
  }, [playback?.playing, playback?.at, playback?.position, serverNow]);

  if (!playback) return 0;
  const elapsed = playback.playing && tickState.at === playback.at ? tickState.elapsed : 0;
  const raw = playback.playing ? playback.position + elapsed : playback.position;
  return durationS > 0 ? Math.min(durationS, Math.max(0, raw)) : Math.max(0, raw);
}

export interface RemoteSliderControls {
  pos: number;
  volume: number;
  muted: boolean;
  seek: (pos: number) => void;
  setVolume: (next: number) => void;
  toggleMute: () => void;
}

/**
 * Manages debounced seek and volume/mute commands against a remote Connect device while keeping optimistic slider state.
 */
export function useRemoteSliders(
  active: boolean,
  targetDevice: number | undefined,
  livePos: number,
  remoteVolume: number,
  remoteMuted: boolean,
  onError: () => void,
): RemoteSliderControls {
  const [seekDraft, setSeekDraft] = useState<number | null>(null);
  const [volumeDraft, setVolumeDraft] = useState<{ volume: number; muted: boolean } | null>(null);
  const seekTimerRef = useRef<number | null>(null);
  const volumeTimerRef = useRef<number | null>(null);
  const seekSeqRef = useRef(0);
  const volumeSeqRef = useRef(0);

  useEffect(() => {
    return () => {
      if (seekTimerRef.current !== null) window.clearTimeout(seekTimerRef.current);
      if (volumeTimerRef.current !== null) window.clearTimeout(volumeTimerRef.current);
    };
  }, []);

  const currentVolume = volumeDraft?.volume ?? remoteVolume;
  const currentMuted = volumeDraft?.muted ?? remoteMuted;

  const seek = (pos: number) => {
    if (!active) return;
    const seq = ++seekSeqRef.current;
    setSeekDraft(pos);
    if (seekTimerRef.current !== null) window.clearTimeout(seekTimerRef.current);
    seekTimerRef.current = window.setTimeout(() => {
      seekTimerRef.current = null;
      void connectActions
        .command({ op: "seek", position: pos }, targetDevice)
        .catch(onError)
        .finally(() => {
          if (seekSeqRef.current === seq) setSeekDraft(null);
        });
    }, REMOTE_DEBOUNCE_MS);
  };

  const setVolume = (next: number) => {
    if (!active) return;
    const clamped = Math.max(0, Math.min(1, next));
    const seq = ++volumeSeqRef.current;
    setVolumeDraft({ volume: clamped, muted: false });
    if (volumeTimerRef.current !== null) window.clearTimeout(volumeTimerRef.current);
    volumeTimerRef.current = window.setTimeout(() => {
      volumeTimerRef.current = null;
      void connectActions
        .command({ op: "volume", volume: clamped, muted: false }, targetDevice)
        .catch(onError)
        .finally(() => {
          if (volumeSeqRef.current === seq) setVolumeDraft(null);
        });
    }, REMOTE_DEBOUNCE_MS);
  };

  const toggleMute = () => {
    if (!active) return;
    if (volumeTimerRef.current !== null) {
      window.clearTimeout(volumeTimerRef.current);
      volumeTimerRef.current = null;
    }
    const seq = ++volumeSeqRef.current;
    const nextMuted = !currentMuted;
    setVolumeDraft({ volume: currentVolume, muted: nextMuted });
    void connectActions
      .command({ op: "volume", volume: currentVolume, muted: nextMuted }, targetDevice)
      .catch(onError)
      .finally(() => {
        if (volumeSeqRef.current === seq) setVolumeDraft(null);
      });
  };

  return {
    pos: seekDraft ?? livePos,
    volume: currentVolume,
    muted: currentMuted,
    seek,
    setVolume,
    toggleMute,
  };
}

/**
 * Shared Connect Devices controller for both player bars: keeps Listening Rooms isolated from Connect,
 * routes main transport/seek/volume controls to the remote device only when local playback is idle/paused,
 * and debounces high-frequency seek and volume slider changes.
 */
export function useConnectBar(): ConnectBarState {
  const t = useT();
  const toast = useUi((s) => s.showToast);
  const localStatus = usePlayer((s) => s.status);
  const localRepeat = usePlayer((s) => s.repeat);
  const localShuffle = usePlayer((s) => s.shuffle);
  const localVolume = usePlayer((s) => s.volume);
  const localMuted = usePlayer((s) => s.muted);
  const inRoom = useRoom((s) => !!s.room);

  const connectState = useConnect((s) => s.state);
  const connectOpen = useConnect((s) => s.open);
  const setConnectOpen = useConnect((s) => s.setOpen);

  const remoteActive =
    connectState.connected &&
    connectState.activeDevice !== null &&
    connectState.selfId !== null &&
    connectState.activeDevice !== connectState.selfId &&
    !inRoom;
  const remoteDevice = remoteActive ? (connectState.devices.find((d) => d.id === connectState.activeDevice) ?? null) : null;
  const remotePlayback = remoteActive ? connectState.playback : null;
  const localIdle = localStatus !== "playing" && localStatus !== "loading";
  const shownRemote = remoteActive && localIdle ? remotePlayback : null;
  const showRemote = shownRemote !== null;
  const remoteDurationS = shownRemote?.track ? shownRemote.track.durationMs / 1000 : 0;
  const liveRemotePos = useRemotePosition(shownRemote, connectState.now, remoteDurationS);

  const onRemoteError = () => toast(t.connectFailed);

  const sliders = useRemoteSliders(
    showRemote,
    remoteDevice?.id,
    liveRemotePos,
    shownRemote?.volume ?? localVolume,
    shownRemote?.muted ?? localMuted,
    onRemoteError,
  );

  const sendToRemote = (cmd: ConnectCommand) => {
    void connectActions.command(cmd, remoteDevice?.id).catch(onRemoteError);
  };

  const onTransferHere = () => {
    if (connectState.selfId === null) return;
    const self = connectState.devices.find((d) => d.id === connectState.selfId);
    void connectActions
      .transferTo(connectState.selfId)
      .then(() => toast(t.connectTransferred(self?.name || t.connectThisDevice)))
      .catch(onRemoteError);
  };

  const repeat = shownRemote ? shownRemote.repeat : localRepeat;
  const shuffle = shownRemote ? shownRemote.shuffle : localShuffle;

  const onToggle = () => (showRemote ? sendToRemote({ op: "toggle" }) : player.toggle());
  const onPrev = () => (showRemote ? sendToRemote({ op: "prev" }) : player.prev());
  const onNext = () => (showRemote ? sendToRemote({ op: "next" }) : player.next());
  const onShuffle = () => (showRemote ? sendToRemote({ op: "shuffle", shuffle: !shuffle }) : player.toggleShuffle());
  const onRepeat = () => {
    if (showRemote) {
      const next = repeat === "off" ? "all" : repeat === "all" ? "one" : "off";
      sendToRemote({ op: "repeat", repeat: next });
    } else {
      player.cycleRepeat();
    }
  };

  const onSetVolume = (next: number) => {
    if (showRemote) {
      sliders.setVolume(next);
    } else {
      player.setVolume(Math.max(0, Math.min(1, next)));
    }
  };

  const onToggleMute = () => {
    if (showRemote) {
      sliders.toggleMute();
    } else {
      player.toggleMute();
    }
  };

  return {
    connectState,
    connectOpen,
    setConnectOpen,
    remoteActive,
    remoteDevice,
    remotePlayback,
    showRemote,
    shownRemote,
    remoteDurationS,
    remotePos: sliders.pos,
    remoteVolume: showRemote ? sliders.volume : localVolume,
    remoteMuted: showRemote ? sliders.muted : localMuted,
    onRemoteError,
    sendToRemote,
    onTransferHere,
    onToggle,
    onPrev,
    onNext,
    onShuffle,
    onRepeat,
    onRemoteSeek: sliders.seek,
    onSetVolume,
    onToggleMute,
  };
}
