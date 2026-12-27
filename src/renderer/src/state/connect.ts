import { create } from "zustand";
import { isLocalTrack, type ConnectCommand, type ConnectDevice, type ConnectPlayback, type ConnectState, type Track } from "@shared/types";
import * as engine from "@/audio/engine";
import { call, on } from "@/lib/sky";
import { inRoom, player, usePlayer } from "./player";

/**
 * Renderer side of Spotify Connect–style multi-device control: mirrors the hub state pushed by `main/connect.ts`,
 * debounces local playback snapshots up to the server when active or starting playback, and applies incoming remote
 * commands without triggering echo loops.
 */

const EMPTY_STATE: ConnectState = {
  connected: false,
  selfId: null,
  activeDevice: null,
  devices: [],
  playback: null,
  now: 0,
};

const MAX_QUEUE = 50;
const PUSH_DEBOUNCE_MS = 300;
const POSITION_INTERVAL_MS = 10_000;
const REMOTE_GUARD_MS = 600;
const REMOTE_GUARD_MAX_MS = 5_000;

export interface ConnectStore {
  state: ConnectState;
  open: boolean;
  setOpen: (open: boolean) => void;
}

export const useConnect = create<ConnectStore>((set) => ({
  state: EMPTY_STATE,
  open: false,
  setOpen: (open) => set({ open }),
}));

export const connectActions = {
  async transferTo(deviceId?: number): Promise<void> {
    const { state } = useConnect.getState();
    let localPlayback: ConnectPlayback | undefined;
    if (state.playback === null) {
      const p = usePlayer.getState();
      const cur = p.queue[p.index];
      if (cur && !isLocalTrack(cur.id)) {
        localPlayback = buildPlayback();
      }
    }
    await call("connect:transfer", deviceId, localPlayback);
  },
  async command(cmd: ConnectCommand, targetDevice?: number): Promise<void> {
    await call("connect:command", cmd, targetDevice);
  },
  isRemoteControlling(): boolean {
    const { state } = useConnect.getState();
    return state.connected && state.activeDevice !== null && state.selfId !== null && state.activeDevice !== state.selfId && !inRoom();
  },
  activeDeviceInfo(): ConnectDevice | null {
    const { state } = useConnect.getState();
    return state.devices.find((d) => d.id === state.activeDevice) ?? null;
  },
};

function isActiveDevice(): boolean {
  const { state } = useConnect.getState();
  return state.connected && state.selfId !== null && state.activeDevice === state.selfId && !inRoom();
}

function sliceQueue(queue: Track[], rawIndex: number): { track: Track | null; queue: Track[]; index: number } {
  const rawTrack = queue[rawIndex] ?? null;
  const track = rawTrack && !isLocalTrack(rawTrack.id) ? rawTrack : null;
  const nonLocal: { t: Track; origIdx: number }[] = [];
  for (let i = 0; i < queue.length; i++) {
    const item = queue[i]!;
    if (!isLocalTrack(item.id)) nonLocal.push({ t: item, origIdx: i });
  }
  const curPos = track ? nonLocal.findIndex((x) => x.origIdx === rawIndex) : -1;
  let start = 0;
  if (nonLocal.length > MAX_QUEUE && curPos >= 0) {
    start = Math.max(0, Math.min(curPos - 10, nonLocal.length - MAX_QUEUE));
  }
  const sliced = nonLocal.slice(start, start + MAX_QUEUE);
  return {
    track,
    queue: sliced.map((x) => x.t),
    index: curPos >= 0 ? curPos - start : -1,
  };
}

function buildPlayback(positionOverride?: number): ConnectPlayback {
  const p = usePlayer.getState();
  const { track, queue, index } = sliceQueue(p.queue, p.index);
  return {
    track,
    queue,
    index,
    position: Math.max(0, positionOverride ?? (engine.currentTime() || 0)),
    playing: p.status === "playing",
    volume: p.volume,
    muted: p.muted,
    shuffle: p.shuffle,
    repeat: p.repeat,
    at: Date.now(),
  };
}

function playerKey(): string {
  const p = usePlayer.getState();
  const { track, queue, index } = sliceQueue(p.queue, p.index);
  const status = p.status === "playing" ? "playing" : p.status === "loading" ? "loading" : "paused";
  const ids = queue.map((t) => t.id).join(",");
  return `${track?.id ?? "none"}|${status}|${p.volume.toFixed(3)}|${p.muted ? 1 : 0}|${p.shuffle ? 1 : 0}|${p.repeat}|${index}|${ids}`;
}

let initialized = false;
let applyingRemote = false;
/** Remains set while a remote transfer/playTrack is still loading past REMOTE_GUARD_MS so it won't re-claim activeDevice. */
let remotePendingTransfer = false;
let remoteGuardTimer = 0;
let remoteGuardMaxTimer = 0;
let pushTimer = 0;
let positionTimer = 0;
let pendingClaim = false;
let wasPlaying = false;
let lastKey = "";

function pushNow(claim: boolean, positionOverride?: number) {
  const { state } = useConnect.getState();
  if (!state.connected || inRoom()) return;
  void call("connect:push", buildPlayback(positionOverride), claim).catch(() => undefined);
}

/** Pushes an immediate position snapshot when the local active device seeks. */
export function notifySeek(position?: number): void {
  if (applyingRemote || !isActiveDevice()) return;
  pushNow(false, position);
}

function schedulePush(claim: boolean) {
  if (claim) pendingClaim = true;
  window.clearTimeout(pushTimer);
  pushTimer = window.setTimeout(() => {
    const shouldClaim = pendingClaim;
    pendingClaim = false;
    if (!applyingRemote && (shouldClaim || isActiveDevice())) pushNow(shouldClaim);
  }, PUSH_DEBOUNCE_MS);
}

function finishRemoteGuard() {
  window.clearTimeout(remoteGuardTimer);
  window.clearTimeout(remoteGuardMaxTimer);
  remoteGuardTimer = 0;
  remoteGuardMaxTimer = 0;
  applyingRemote = false;
  const p = usePlayer.getState();
  if (p.status !== "loading") remotePendingTransfer = false;
  wasPlaying = p.status === "playing";
  lastKey = playerKey();
  // Report the settled authoritative state without re-claiming so remote controllers stay in sync.
  if (isActiveDevice()) pushNow(false);
}

function beginRemoteGuard() {
  applyingRemote = true;
  window.clearTimeout(remoteGuardTimer);
  window.clearTimeout(remoteGuardMaxTimer);
  remoteGuardTimer = window.setTimeout(() => {
    remoteGuardTimer = 0;
    if (usePlayer.getState().status !== "loading") {
      finishRemoteGuard();
    }
  }, REMOTE_GUARD_MS);
  remoteGuardMaxTimer = window.setTimeout(() => {
    finishRemoteGuard();
  }, REMOTE_GUARD_MAX_MS);
}

function applyCommand(cmd: ConnectCommand) {
  if (inRoom()) return;
  if (cmd.op === "transfer" && !cmd.playback) return;
  beginRemoteGuard();
  switch (cmd.op) {
    case "play":
      player.play();
      break;
    case "pause":
      player.pause();
      break;
    case "toggle":
      player.toggle();
      break;
    case "next":
      player.next();
      break;
    case "prev":
      player.prev();
      break;
    case "seek":
      player.seek(Math.max(0, cmd.position));
      break;
    case "volume":
      player.setVolume(cmd.volume);
      if (cmd.muted !== undefined) player.setMuted(cmd.muted);
      break;
    case "shuffle":
      if (usePlayer.getState().shuffle !== cmd.shuffle) player.toggleShuffle();
      break;
    case "repeat":
      player.setRepeat(cmd.repeat);
      break;
    case "playTrack": {
      remotePendingTransfer = true;
      const queue = cmd.queue?.length ? cmd.queue : [cmd.track];
      const idx = cmd.index !== undefined && cmd.index >= 0 && cmd.index < queue.length ? cmd.index : 0;
      player.playFrom(queue, idx, { kind: "static" });
      break;
    }
    case "queueAdd":
      if (cmd.next) player.playNext(cmd.track);
      else player.addToQueue(cmd.track);
      break;
    case "transfer": {
      const pb = cmd.playback;
      if (!pb) return;
      remotePendingTransfer = true;
      const queue = pb.queue.length ? pb.queue : pb.track ? [pb.track] : [];
      let index = pb.index;
      if (queue.length && (index < 0 || index >= queue.length)) {
        const match = pb.track ? queue.findIndex((t) => t.id === pb.track!.id) : -1;
        index = match >= 0 ? match : 0;
      }
      player.applyTransfer(queue, index, {
        position: Math.max(0, pb.position),
        playing: pb.playing,
        volume: pb.volume,
        muted: pb.muted,
        shuffle: pb.shuffle,
        repeat: pb.repeat,
      });
      break;
    }
  }
}

function handleIncomingConnectState(next: ConnectState) {
  const prev = useConnect.getState().state;
  useConnect.setState({ state: next });
  const transitionedConnected = next.connected && !prev.connected;
  const becameUnclaimed = next.connected && next.activeDevice === null && (prev.activeDevice !== null || !prev.connected);
  if ((transitionedConnected || becameUnclaimed) && !inRoom() && !applyingRemote && !remotePendingTransfer) {
    const p = usePlayer.getState();
    const cur = p.queue[p.index];
    if (cur && !isLocalTrack(cur.id)) {
      const playing = p.status === "playing";
      if (playing || next.activeDevice === null) {
        lastKey = playerKey();
        wasPlaying = playing;
        pushNow(playing);
      }
    }
  }
}

/** Connects the renderer Connect store to main IPC events and local player changes. */
export function initConnectStore(): void {
  if (initialized) return;
  initialized = true;

  wasPlaying = usePlayer.getState().status === "playing";
  lastKey = playerKey();

  on("connect:state", handleIncomingConnectState);
  on("connect:command", applyCommand);

  void call("connect:state")
    .then(handleIncomingConnectState)
    .catch(() => undefined);

  usePlayer.subscribe((p) => {
    if (!useConnect.getState().state.connected || inRoom()) return;

    if (applyingRemote) {
      if (remoteGuardTimer === 0 && p.status !== "loading") {
        finishRemoteGuard();
      }
      return;
    }

    const isPlaying = p.status === "playing";
    const becamePlaying = isPlaying && !wasPlaying;
    if (p.status !== "loading") wasPlaying = isPlaying;

    const nextKey = playerKey();
    if (nextKey === lastKey) return;
    lastKey = nextKey;

    if (becamePlaying) {
      const suppressClaim = remotePendingTransfer;
      remotePendingTransfer = false;
      schedulePush(suppressClaim ? false : !isActiveDevice());
    } else if (isActiveDevice()) {
      if (p.status !== "loading") remotePendingTransfer = false;
      schedulePush(false);
    } else if (p.status !== "loading") {
      remotePendingTransfer = false;
    }
  });

  window.clearInterval(positionTimer);
  positionTimer = window.setInterval(() => {
    if (!applyingRemote && isActiveDevice() && usePlayer.getState().status === "playing") {
      pushNow(false);
    }
  }, POSITION_INTERVAL_MS);
}
