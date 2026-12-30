import { useEffect, useRef, useState, type CSSProperties } from "react";
import { isLocalTrack, artwork, type AudioOutputDevice, type Track } from "@shared/types";
import * as engine from "@/audio/engine";
import { errorText, useT } from "@/i18n";
import { duration } from "@/lib/format";
import { useReducedMotion } from "@/lib/reduced-motion";
import { useConnectBar } from "@/lib/useConnectBar";
import { toggleLike, useLiked, useCanLike } from "@/state/likes";
import { useNav } from "@/state/nav";
import { player, useCurrentTrack, usePlayer, usePosition, useStreamTrack } from "@/state/player";
import { useRoom, useRoomSheet } from "@/state/room";
import { useSettings } from "@/state/settings";
import { sleep, useSleep } from "@/state/sleep";
import { useSocial } from "@/state/social";
import { useUi } from "@/state/ui";
import CoverRing from "../player/CoverRing";
import Waveform from "../player/Waveform";
import Icon, { type IconName } from "../ui/Icon";

const SLEEP_CHOICES = [15, 30, 45, 60, 90, 120];

function Btn({ icon, label, on = false, onClick, size = 17, disabled = false, dot = false, expanded }: { icon: IconName; label: string; on?: boolean; onClick: () => void; size?: number; disabled?: boolean; dot?: boolean; expanded?: boolean }) {
  return (
    <button
      type="button"
      className={`s-ib relative !h-8 !w-8 max-[1060px]:!h-[30px] max-[1060px]:!w-[30px] ${on ? "on" : ""}`}
      aria-label={label}
      title={label}
      aria-pressed={expanded === undefined ? on || undefined : undefined}
      aria-expanded={expanded}
      onClick={onClick}
      disabled={disabled}
    >
      <Icon name={icon} size={size} />
      {dot && <span aria-hidden="true" className="pointer-events-none absolute right-1 top-1 h-[6px] w-[6px] rounded-full bg-[var(--accent)] shadow-[0_0_6px_var(--accent)]" />}
      {on && !dot && <span aria-hidden="true" className="absolute bottom-0.5 h-[3px] w-[3px] rounded-full bg-[var(--accent)]" />}
    </button>
  );
}

function Like({ track }: { track: Track }) {
  const t = useT();
  const canLike = useCanLike();
  // files from this computer: only with likes kept here
  const local = useSettings((s) => s.prefs.localLikes);
  const liked = useLiked(track.id);
  if (!canLike || (isLocalTrack(track.id) && !local)) return null;
  return (
    <button type="button" onClick={() => void toggleLike(track)} aria-pressed={liked} aria-label={liked ? t.unlike : t.like} title={liked ? t.unlike : t.like} className={`grid h-8 w-8 shrink-0 place-items-center rounded-md ${liked ? "text-[var(--accent)]" : "text-muted hover:text-text"}`}>
      <Icon name="heart" size={15} filled={liked} />
    </button>
  );
}

/** "Add to playlist" for what plays, next to the ♥ (before only in the track's ⋯ menu) */
function AddTo({ track }: { track: Track }) {
  const t = useT();
  const openPicker = useUi((s) => s.openPicker);
  return (
    <button type="button" onClick={() => openPicker(track)} aria-label={t.addToPlaylist} title={t.addToPlaylist} className="grid h-8 w-8 shrink-0 place-items-center rounded-md text-muted hover:text-text">
      <Icon name="playlistAdd" size={16} />
    </button>
  );
}

function Elapsed({ override }: { override?: number }) {
  const position = usePosition((s) => s.position);
  const shown = override !== undefined ? override : position;
  return <span className="w-9 shrink-0 text-right text-[10.5px] tabular-nums text-[var(--s-dim)]">{duration(shown * 1000)}</span>;
}

/** Minutes left, refreshed every 15 s while the sleep timer runs (no per-second re-renders). */
function useMinutesLeft(endsAt: number | null) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!endsAt) return;
    const tick = () => setNow(Date.now());
    const first = window.setTimeout(tick, 0);
    const id = window.setInterval(tick, 15_000);
    return () => {
      window.clearTimeout(first);
      window.clearInterval(id);
    };
  }, [endsAt]);
  return endsAt ? Math.max(1, Math.ceil((endsAt - now) / 60_000)) : null;
}

/** Secondary player utilities grouped into one Studio popover so the right bar never overflows the waveform. */
function MoreControls({ track, rooms, inRoom, canSend, sideQueue, toggleSideQueue, openSend }: { track: Track | null; rooms: boolean; inRoom: boolean; canSend: boolean; sideQueue: boolean; toggleSideQueue: () => void; openSend: (track: Track) => void }) {
  const t = useT();
  const { endsAt, endOfTrack } = useSleep();
  const left = useMinutesLeft(endsAt);
  const sleepActive = !!endsAt || endOfTrack;
  const outputDevice = useSettings((s) => s.prefs.outputDevice);
  const setPref = useSettings((s) => s.setPref);
  const toast = useUi((s) => s.showToast);
  const [open, setOpen] = useState(false);
  const [view, setView] = useState<"main" | "sleep" | "device">("main");
  const [devices, setDevices] = useState<AudioOutputDevice[]>([]);
  const [confirmedOutput, setConfirmedOutput] = useState<engine.ConfirmedOutput>(() => engine.getConfirmedOutput());
  const [switchingDevice, setSwitchingDevice] = useState(false);
  const box = useRef<HTMLDivElement>(null);

  useEffect(() => engine.subscribeOutput(setConfirmedOutput), []);

  useEffect(() => {
    if (!open) return;
    const away = (e: PointerEvent) => !box.current?.contains(e.target as Node) && setOpen(false);
    const esc = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    window.addEventListener("pointerdown", away);
    window.addEventListener("keydown", esc);
    return () => {
      window.removeEventListener("pointerdown", away);
      window.removeEventListener("keydown", esc);
    };
  }, [open]);

  useEffect(() => {
    if (!open || view !== "device") return;
    let alive = true;
    void engine.listOutputDevices().then((d) => {
      if (alive) setDevices(d);
    }, () => undefined);
    return () => {
      alive = false;
    };
  }, [open, view, confirmedOutput]);

  const toggle = () => {
    setOpen((o) => {
      if (!o) setView("main");
      return !o;
    });
  };
  const close = () => setOpen(false);
  const defaultLabel = confirmedOutput.id === "" && confirmedOutput.activeName ? `${t.systemDefault} (${confirmedOutput.activeName})` : t.systemDefault;
  const options = [{ id: "", label: defaultLabel }, ...devices.map((d, i) => ({ id: d.id, label: d.name || `${t.outputDevice} ${i + 1}` }))];
  if (outputDevice && !options.some((o) => o.id === outputDevice)) {
    options.push({
      id: outputDevice,
      label: confirmedOutput.id === outputDevice && confirmedOutput.activeName ? confirmedOutput.activeName : outputDevice,
    });
  }
  const selectDevice = async (id: string) => {
    if (switchingDevice) return;
    setSwitchingDevice(true);
    try {
      await engine.setOutput(id);
      setPref("outputDevice", id);
      close();
    } catch {
      toast(t.audioOutputSwitchFailed);
    } finally {
      setSwitchingDevice(false);
    }
  };
  const sleepLabel = endOfTrack ? "♪" : left ? `${left}m` : null;
  const hasActive = inRoom || sleepActive;

  return (
    <div ref={box} className="relative">
      <Btn icon="more" label={t.moreControls} on={open} dot={hasActive} expanded={open} onClick={toggle} />
      {open && view === "main" && (
        <div role="dialog" aria-label={t.moreControls} className="s-pop s-glass !absolute bottom-11 right-0 w-60">
          {rooms && (
            <button
              type="button"
              className={`s-opt ${inRoom ? "on" : ""}`}
              onClick={() => {
                if (inRoom) {
                  if (!sideQueue) toggleSideQueue();
                } else {
                  useRoomSheet.setState({ open: true });
                }
                close();
              }}
            >
              <Icon name="users" size={16} />
              <span className="min-w-0 flex-1 truncate">{t.listenTogether}</span>
              {inRoom && <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-[var(--accent)]" />}
            </button>
          )}
          {canSend && track && !isLocalTrack(track.id) && (
            <button
              type="button"
              className="s-opt"
              onClick={() => {
                openSend(track);
                close();
              }}
            >
              <Icon name="send" size={16} />
              <span className="min-w-0 flex-1 truncate">{t.sendToFriends}</span>
            </button>
          )}
          <button type="button" className={`s-opt ${sleepActive ? "on" : ""}`} onClick={() => setView("sleep")}>
            <Icon name="moon" size={16} />
            <span className="min-w-0 flex-1 truncate">{t.sleepTimer}</span>
            {sleepLabel && <span className="text-[11px] font-semibold tabular-nums text-[var(--accent)]">{sleepLabel}</span>}
            <Icon name="forward" size={13} className="text-[var(--s-dim)]" />
          </button>
          <button type="button" className={`s-opt ${outputDevice ? "on" : ""}`} onClick={() => setView("device")}>
            <Icon name="speaker" size={16} />
            <span className="min-w-0 flex-1 truncate">{t.outputDevice}</span>
            {outputDevice && <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-[var(--accent)]" />}
            <Icon name="forward" size={13} className="text-[var(--s-dim)]" />
          </button>
        </div>
      )}
      {open && view === "sleep" && (
        <div role="dialog" aria-label={t.sleepTimer} className="s-pop s-glass !absolute bottom-11 right-0 w-56">
          <button type="button" className="s-opt mb-1 !py-1.5 text-[var(--s-dim)]" onClick={() => setView("main")}>
            <Icon name="back" size={14} />
            <span className="s-lbl">{t.sleepTimer}</span>
          </button>
          {SLEEP_CHOICES.map((m) => (
            <button
              key={m}
              type="button"
              className="s-opt"
              onClick={() => {
                sleep.inMinutes(m);
                close();
              }}
            >
              <span className="min-w-0 flex-1 truncate">{t.sleepMinutes(m)}</span>
            </button>
          ))}
          <button
            type="button"
            className={`s-opt ${endOfTrack ? "on" : ""}`}
            onClick={() => {
              sleep.endOfTrack();
              close();
            }}
          >
            <span className="min-w-0 flex-1 truncate">{t.sleepEndOfTrack}</span>
            {endOfTrack && <Icon name="check" size={14} />}
          </button>
          {sleepActive && (
            <button
              type="button"
              className="s-opt text-muted"
              onClick={() => {
                sleep.off();
                close();
              }}
            >
              <span className="min-w-0 flex-1 truncate">{t.sleepOff}</span>
            </button>
          )}
        </div>
      )}
      {open && view === "device" && (
        <div role="dialog" aria-label={t.outputDevice} className="s-pop s-glass !absolute bottom-11 right-0 w-72">
          <button type="button" className="s-opt mb-1 !py-1.5 text-[var(--s-dim)]" onClick={() => setView("main")}>
            <Icon name="back" size={14} />
            <Icon name="speaker" size={14} />
            <span className="s-lbl">{t.outputDevice}</span>
          </button>
          {options.map((o) => (
            <button
              key={o.id || "default"}
              type="button"
              disabled={switchingDevice}
              className={`s-opt ${o.id === outputDevice ? "on" : ""}`}
              onClick={() => void selectDevice(o.id)}
            >
              <span className="min-w-0 flex-1 truncate">{o.label}</span>
              {o.id === outputDevice && <Icon name="check" size={14} />}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

function Volume({ volume, muted, onSetVolume, onToggleMute }: { volume: number; muted: boolean; onSetVolume: (next: number) => void; onToggleMute: () => void }) {
  const t = useT();
  const shown = muted ? 0 : volume;
  return (
    <div className="flex items-center gap-1">
      <Btn icon={muted || volume === 0 ? "mute" : "volume"} label={muted ? t.unmute : t.mute} onClick={onToggleMute} />
      <input
        type="range"
        min={0}
        max={1}
        step={0.01}
        value={shown}
        aria-label={t.volume}
        onChange={(e) => onSetVolume(Number(e.target.value))}
        onWheel={(e) => onSetVolume(volume + (e.deltaY < 0 ? 0.05 : -0.05))}
        className="s-vol max-[1060px]:!w-[48px]"
        style={{ "--fill": `${shown * 100}%` } as CSSProperties}
      />
    </div>
  );
}

/** Studio player: the cover with its spectrum, transport over the waveform, and the side controls. */
export default function StudioPlayerBar() {
  const t = useT();
  const localTrack = useCurrentTrack();
  const sound = useStreamTrack(localTrack);
  const go = useNav((s) => s.go);
  const localStatus = usePlayer((s) => s.status);
  const hasLocalTrack = usePlayer((s) => s.index >= 0);
  const localRepeat = usePlayer((s) => s.repeat);
  const localShuffle = usePlayer((s) => s.shuffle);
  const error = usePlayer((s) => (s.status === "error" ? s.error : null));
  const audioUnavailable = usePlayer((s) => s.audioUnavailable);
  const localTotal = usePlayer((s) => s.duration);
  const sideQueue = useUi((s) => s.sideQueue);
  const toggleSideQueue = useUi((s) => s.toggleSideQueue);
  const openFull = useUi((s) => s.openFull);
  const setFullTab = useUi((s) => s.setFullTab);
  const canSend = useSocial((s) => !!s.status?.profile);
  const openSend = useSocial((s) => s.openSend);
  // listening rooms: with uni player's server in this build
  const rooms = useSocial((s) => !!s.status?.available);
  const inRoom = useRoom((s) => !!s.room);
  const roomMember = useRoom((s) => !!s.room && s.room.host !== s.me);
  const reducedMotion = useReducedMotion();
  const showRing = useSettings((s) => s.prefs.spectrum.place !== "off") && !reducedMotion;

  const {
    connectOpen,
    setConnectOpen,
    remoteActive,
    remoteDevice,
    remotePlayback,
    showRemote,
    shownRemote,
    remoteDurationS,
    remotePos,
    remoteVolume,
    remoteMuted,
    sendToRemote,
    onTransferHere,
    onToggle,
    onPrev,
    onNext,
    onShuffle,
    onRepeat,
    onRemoteSeek,
    onSetVolume,
    onToggleMute,
  } = useConnectBar();

  const track = shownRemote ? shownRemote.track : localTrack;
  const total = showRemote ? remoteDurationS : localTotal;
  const repeat = shownRemote ? shownRemote.repeat : localRepeat;
  const shuffle = shownRemote ? shownRemote.shuffle : localShuffle;
  const active = showRemote ? !!shownRemote?.playing : localStatus === "playing" || localStatus === "loading";
  const hasTrack = showRemote ? !!shownRemote?.track : hasLocalTrack;
  const repeatLabel = repeat === "off" ? t.repeatOff : repeat === "all" ? t.repeatAll : t.repeatOne;

  return (
    <footer className="s-player s-glass relative">
        {remoteActive && remoteDevice && (
          <div
            className="s-pop s-glass !absolute -top-9 right-2 !z-40 flex items-center gap-2 rounded-full !px-3 !py-1 text-[11.5px] text-[var(--accent)] shadow-[0_6px_20px_rgba(0,0,0,0.4)]"
            style={{ borderColor: "color-mix(in srgb, var(--accent) 45%, transparent)" }}
          >
            <span className={`inline-block h-1.5 w-1.5 rounded-full bg-[var(--accent)] ${remotePlayback?.playing ? "animate-pulse" : "opacity-60"}`} aria-hidden="true" />
            <button type="button" onClick={() => setConnectOpen(true)} className="max-w-[14rem] truncate font-medium hover:underline">
              {t.connectPlayingOn(remoteDevice.name)}
            </button>
            <div className="flex items-center gap-0.5 pl-0.5">
              <button
                type="button"
                onClick={() => sendToRemote({ op: "toggle" })}
                disabled={!remotePlayback?.track}
                aria-label={remotePlayback?.playing ? t.pause : t.play}
                title={remotePlayback?.playing ? t.pause : t.play}
                className="grid h-5 w-5 place-items-center rounded-full text-[var(--accent)] hover:bg-white/[0.08] disabled:opacity-40"
              >
                <Icon name={remotePlayback?.playing ? "pause" : "play"} size={12} />
              </button>
              <button type="button" onClick={() => sendToRemote({ op: "next" })} aria-label={t.next} title={t.next} className="grid h-5 w-5 place-items-center rounded-full text-[var(--accent)] hover:bg-white/[0.08]">
                <Icon name="next" size={12} />
              </button>
            </div>
            <button
              type="button"
              onClick={onTransferHere}
              className="rounded-full border px-2 py-px text-[10.5px] font-medium text-[var(--accent)] hover:bg-white/[0.08]"
              style={{ borderColor: "color-mix(in srgb, var(--accent) 45%, transparent)" }}
            >
              {t.connectTransferHere}
            </button>
          </div>
        )}

        {(error || audioUnavailable) && !showRemote && (
          <div
            role="alert"
            className={`s-pop s-glass !absolute ${remoteActive ? "-top-[76px]" : "-top-9"} right-2 !z-40 flex items-center gap-2 rounded-full !px-3 !py-1 text-[11.5px] text-text shadow-[0_6px_20px_rgba(0,0,0,0.4)]`}
            style={{ borderColor: "color-mix(in srgb, #d9645a 55%, transparent)" }}
          >
            <span className="inline-block h-1.5 w-1.5 shrink-0 rounded-full bg-[#d9645a]" aria-hidden="true" />
            <span className="max-w-[18rem] truncate text-[#f09d96]">
              {audioUnavailable && !error ? t.audioEngineUnavailable : errorText(t, error!)}
            </span>
            <button type="button" onClick={player.retry} className="s-btn !h-6 !px-2 text-[11px]">
              {error === "audio_device" || audioUnavailable ? t.audioOutputRetry : t.retry}
            </button>
          </div>
        )}

        <div className="flex min-w-0 items-center gap-[22px] pl-1.5">
          <button type="button" onClick={openFull} disabled={!track} aria-label={t.fullPlayer} title={t.fullPlayer} className="relative h-[52px] w-[52px] shrink-0 enabled:cursor-zoom-in">
            {track && !showRemote && showRing && <CoverRing size={52} />}
            <span className="block h-full w-full overflow-hidden rounded-[5px] bg-white/[0.06]">
              {track?.artworkUrl && <img src={artwork(track.artworkUrl, "t300x300") ?? undefined} alt="" className="h-full w-full object-cover" draggable={false} />}
            </span>
          </button>
          <div className="min-w-0">
            {track ? (
              <>
                <div className="truncate text-[13.5px] font-semibold text-text" title={track.title}>
                  {track.title}
                </div>
                <button type="button" onClick={() => go({ name: "profile", userId: track.user.id })} className="mt-0.5 block max-w-full truncate text-[12px] text-muted hover:text-text hover:underline">
                  {track.artist}
                </button>
              </>
            ) : (
              <span className="text-[12px] text-[var(--s-dim)]">{t.nothingPlaying}</span>
            )}
          </div>
          {track && (
            <div className="ml-auto flex shrink-0 items-center">
              <Like track={track} />
              <AddTo track={track} />
            </div>
          )}
        </div>

        <div className="flex min-w-0 flex-col items-center gap-1">
          <div className="flex items-center gap-[18px]">
            {/* in a listening room: no shuffle or repeat (the host's queue), tracks changed by the host only */}
            <Btn icon="shuffle" label={t.shuffle} on={shuffle && !inRoom} onClick={onShuffle} size={15} disabled={inRoom} />
            <Btn icon="prev" label={t.previous} onClick={onPrev} disabled={roomMember} />
            <button type="button" onClick={onToggle} disabled={!hasTrack} aria-label={active ? t.pause : t.play} title={active ? t.pause : t.play} className="s-pp h-[34px] w-[34px]">
              <Icon name={active ? "pause" : "play"} size={15} />
            </button>
            <Btn icon="next" label={t.next} onClick={onNext} disabled={roomMember} />
            <Btn icon={repeat === "one" ? "repeatOne" : "repeat"} label={repeatLabel} on={repeat !== "off" && !inRoom} onClick={onRepeat} size={15} disabled={inRoom} />
          </div>
          <div className="flex w-full max-w-[560px] items-center gap-2.5">
            <Elapsed override={showRemote ? remotePos : undefined} />
            <div className="min-w-0 flex-1">
              {showRemote ? (
                <div className="flex h-6 items-center">
                  <input
                    type="range"
                    min={0}
                    max={Math.max(1, remoteDurationS)}
                    step={0.5}
                    value={Math.min(remotePos, Math.max(1, remoteDurationS))}
                    disabled={!shownRemote?.track}
                    aria-label={t.seek}
                    onChange={(e) => onRemoteSeek(Number(e.target.value))}
                    className="s-vol !w-full"
                    style={{ "--fill": `${remoteDurationS > 0 ? Math.min(100, (remotePos / remoteDurationS) * 100) : 0}%` } as CSSProperties}
                  />
                </div>
              ) : sound ? (
                <Waveform key={sound.id} track={sound} height={24} />
              ) : (
                <div className="h-6" />
              )}
            </div>
            <span className="w-9 shrink-0 text-[10.5px] tabular-nums text-[var(--s-dim)]">{duration((total || 0) * 1000)}</span>
          </div>
        </div>

        <div className="flex items-center justify-end gap-0.5">
          <Btn icon="device" label={t.connectDevices} on={remoteActive || connectOpen} dot={remoteActive} onClick={() => setConnectOpen(!connectOpen)} />
          <Btn
            icon="lyrics"
            label={t.lyrics}
            disabled={!track}
            onClick={() => {
              setFullTab("lyrics");
              openFull();
            }}
          />
          <Btn icon="queue" label={t.queue} on={sideQueue} onClick={toggleSideQueue} />
          <MoreControls track={track} rooms={rooms} inRoom={inRoom} canSend={canSend} sideQueue={sideQueue} toggleSideQueue={toggleSideQueue} openSend={openSend} />
          <Volume volume={remoteVolume} muted={remoteMuted} onSetVolume={onSetVolume} onToggleMute={onToggleMute} />
          <Btn icon="expand" label={t.fullPlayer} onClick={openFull} disabled={!track} />
        </div>
      </footer>
  );
}
