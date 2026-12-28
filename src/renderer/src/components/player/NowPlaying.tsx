import { AnimatePresence, motion } from "framer-motion";
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { artwork, isLocalTrack, type Lyrics, type Track } from "@shared/types";
import { analyser, currentTime } from "@/audio/engine";
import { useT } from "@/i18n";
import { registerBackHandler } from "@/lib/androidBack";
import { onPalette, palette } from "@/lib/look";
import { usePlayingLoop } from "@/lib/playingLoop";
import { duration } from "@/lib/format";
import { useConnectBar } from "@/lib/useConnectBar";
import { useIsMobile } from "@/lib/useMobile";
import type { RepeatMode } from "@shared/ipc";
import { player, useCurrentTrack, usePlayer, usePosition, useStreamTrack } from "@/state/player";
import { useNav } from "@/state/nav";
import { useRoom } from "@/state/room";
import { useSettings } from "@/state/settings";
import { useSocial } from "@/state/social";
import { useUi, type FullTab } from "@/state/ui";
import RoomPanel from "../room/RoomPanel";
import { ReviewBar, useReviewing } from "../settings/LyricsReview";
import { Avatar } from "../social/bits";
import { IconButton } from "../ui/Buttons";
import Icon from "../ui/Icon";
import { WindowButtons } from "../chrome/TitleBar";
import { AutopilotControls, QueueList, useSourceLabel } from "../studio/Queue";
import { outlinePoints, spectrum } from "./CoverRing";
import { LyricsSource, ManualSearch, SuggestLink, useShownLyrics } from "./LyricsPanel";
import { BottomSpectrum, SpectrumPopover } from "./Spectrum";
import { AddToPlaylistButton, LikeButton } from "./PlayerBar";
import Waveform from "./Waveform";

const BANDS = 48;


/**
 * The big cover with thin spectrum lines standing out of its outline: the lows at the bottom, the highs at the top,
 * mirrored left and right; the loud ones take the accent, a faint light breathes behind.
 */
function Halo({ track, size }: { track: Track; size: number }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const reach = Math.round(size * 0.25);
  const gap = Math.round(size * 0.04);
  const pad = gap + reach + 6;
  const box = size + pad * 2;
  const levels = useRef(new Float32Array(BANDS));
  const buf = useRef<Uint8Array<ArrayBuffer> | null>(null);
  const accentRef = useRef("178, 160, 230");
  const outlineRef = useRef<{ n: number; size: number; scale: number; pts: Float32Array } | null>(null);
  // Spectrum settings: rays here only when the sound is drawn around the cover
  const look = useSettings((s) => s.prefs.spectrum);
  const rays = look.place === "cover" || look.place === "both";

  // cache the palette accent so frames never call getComputedStyle
  useEffect(() => {
    accentRef.current = palette().accent.map(Math.round).join(", ");
    return onPalette((p) => {
      accentRef.current = p.accent.map(Math.round).join(", ");
    });
  }, []);

  useEffect(() => {
    const cv = canvas.current;
    if (!cv) return;
    const s = Math.min(2, window.devicePixelRatio || 1);
    const bw = Math.round(box * s);
    const bh = Math.round(box * s);
    if (cv.width !== bw || cv.height !== bh) {
      cv.width = bw;
      cv.height = bh;
    }
  }, [box]);

  usePlayingLoop(
    () => {
      const cv = canvas.current;
      if (!cv) return;
      const s = Math.min(2, window.devicePixelRatio || 1);
      const bw = Math.round(box * s);
      const bh = Math.round(box * s);
      if (cv.width !== bw || cv.height !== bh) {
        cv.width = bw;
        cv.height = bh;
      }
      const g = cv.getContext("2d")!;
      const node = analyser();
      buf.current ??= new Uint8Array(node.frequencyBinCount);
      spectrum(node, buf.current, levels.current);
      const lv = levels.current;
      g.clearRect(0, 0, cv.width, cv.height);
      const accent = accentRef.current;
      const bass = (lv[1]! + lv[2]! + lv[3]!) / 3;
      const c = (pad + size / 2) * s;
      const bloom = g.createRadialGradient(c, c, size * 0.3 * s, c, c, size * 0.85 * s);
      bloom.addColorStop(0, `rgba(${accent}, ${0.1 + bass * 0.08})`);
      bloom.addColorStop(1, "rgba(0,0,0,0)");
      g.fillStyle = bloom;
      g.fillRect(0, 0, cv.width, cv.height);
      if (!rays) return;
      const n = Math.round(size * (look.style === "bars" ? 0.32 : 0.55));
      let outline = outlineRef.current;
      if (!outline || outline.n !== n || outline.size !== size || outline.scale !== s) {
        outline = {
          n,
          size,
          scale: s,
          pts: outlinePoints(n, (pad - gap) * s, (pad - gap) * s, (size + gap * 2) * s, (size + gap * 2) * s, (8 + gap) * s),
        };
        outlineRef.current = outline;
      }
      const pts = outline.pts;
      g.lineWidth = (look.style === "bars" ? 3.4 : 1.6) * s;
      g.lineCap = look.style === "bars" ? "round" : "butt";
      for (let i = 0; i < n; i++) {
        const m = Math.abs((((i / n) * 2 + 1) % 2) - 1);
        const v = lv[Math.min(BANDS - 1, Math.floor(m * BANDS * 0.85))]!;
        const o = i * 4;
        const px = pts[o]!;
        const py = pts[o + 1]!;
        const nx = pts[o + 2]!;
        const ny = pts[o + 3]!;
        const len = Math.min(reach, 3 + v * v * reach * 0.9) * s;
        const color = look.color === "white" ? `rgba(255,255,255,${0.2 + v * 0.7})` : v > 0.55 ? `rgba(${accent}, ${0.55 + v * 0.35})` : `rgba(255,255,255,${0.14 + v * 0.4})`;
        if (look.style === "dots") {
          g.fillStyle = color;
          const d = 2.6 * s;
          for (let k = 0; k * d * 1.7 <= len; k++) {
            g.beginPath();
            g.arc(px + nx * (k * d * 1.7 + d / 2), py + ny * (k * d * 1.7 + d / 2), d / 2, 0, Math.PI * 2);
            g.fill();
          }
          continue;
        }
        g.strokeStyle = color;
        g.beginPath();
        g.moveTo(px, py);
        g.lineTo(px + nx * len, py + ny * len);
        g.stroke();
      }
    },
    () => {
      levels.current.fill(0);
      const cv = canvas.current;
      cv?.getContext("2d")!.clearRect(0, 0, cv.width, cv.height);
    },
    [size, box, gap, pad, reach, rays, look.style, look.color],
  );

  return (
    <div className="relative shrink-0" style={{ width: size, height: size }}>
      <canvas ref={canvas} width={box} height={box} aria-hidden="true" className="pointer-events-none absolute" style={{ width: box, height: box, left: -pad, top: -pad }} />
      <div className="np-cover relative h-full w-full overflow-hidden rounded-lg bg-[var(--paper)] shadow-[0_30px_70px_rgba(0,0,0,0.55)]">
        {track.artworkUrl && <img src={artwork(track.artworkUrl, "t500x500") ?? undefined} alt="" className="h-full w-full object-cover" draggable={false} />}
      </div>
    </div>
  );
}

function Elapsed({ override }: { override?: number }) {
  const position = usePosition((s) => s.position);
  const shown = override !== undefined ? override : position;
  return <span className="font-type text-xs tabular-nums text-muted">{duration(shown * 1000)}</span>;
}

/** Studio, full screen: the volume under the transport. */
function FullVolume({ width, volume, muted, onSetVolume, onToggleMute }: { width: number | string; volume: number; muted: boolean; onSetVolume: (next: number) => void; onToggleMute: () => void }) {
  const t = useT();
  const shown = muted ? 0 : volume;
  return (
    <div className="mt-3 flex items-center gap-2.5" style={{ width }}>
      <button type="button" onClick={onToggleMute} aria-label={muted ? t.unmute : t.mute} title={muted ? t.unmute : t.mute} className="grid h-7 w-7 shrink-0 place-items-center rounded-md text-muted hover:text-text">
        <Icon name={muted || volume === 0 ? "mute" : "volume"} size={16} />
      </button>
      <input
        type="range"
        min={0}
        max={1}
        step={0.01}
        value={shown}
        aria-label={t.volume}
        onChange={(e) => onSetVolume(Number(e.target.value))}
        onWheel={(e) => onSetVolume(volume + (e.deltaY < 0 ? 0.05 : -0.05))}
        className="s-vol !w-auto flex-1"
        style={{ "--fill": `${shown * 100}%` } as CSSProperties}
      />
    </div>
  );
}

function StudioPlay({ active, onToggle }: { active: boolean; onToggle: () => void }) {
  const t = useT();
  return (
    <button type="button" onClick={onToggle} aria-label={active ? t.pause : t.play} title={active ? t.pause : t.play} className="s-pp h-[52px] w-[52px]">
      <Icon name={active ? "pause" : "play"} size={22} />
    </button>
  );
}

interface StageProps {
  track: Track;
  sound: Track | null;
  showRemote: boolean;
  remotePos: number;
  durationS: number;
  active: boolean;
  repeat: RepeatMode;
  shuffle: boolean;
  volume: number;
  muted: boolean;
  inRoom: boolean;
  roomMember: boolean;
  onToggle: () => void;
  onPrev: () => void;
  onNext: () => void;
  onShuffle: () => void;
  onRepeat: () => void;
  onRemoteSeek: (pos: number) => void;
  onSetVolume: (next: number) => void;
  onToggleMute: () => void;
}

/** Touch-first mobile full-screen player stage with compact halo spacing and fluid controls. */
function MobileStage({
  track,
  sound,
  showRemote,
  remotePos,
  durationS,
  active,
  repeat,
  shuffle,
  volume,
  muted,
  inRoom,
  roomMember,
  onToggle,
  onPrev,
  onNext,
  onShuffle,
  onRepeat,
  onRemoteSeek,
  onSetVolume,
  onToggleMute,
}: StageProps) {
  const t = useT();
  const go = useNav((s) => s.go);
  const close = useUi((s) => s.closeFull);
  const white = useSettings((s) => s.prefs.spectrum.color === "white");
  const box = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState(0);

  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const fit = () => {
      const { width, height } = el.getBoundingClientRect();
      // Measure the grid cell left after the controls and insets have taken their actual space.
      setSize(Math.max(0, Math.floor(Math.min(360, width * 0.9, height * 0.88))));
    };
    fit();
    const ro = new ResizeObserver(fit);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const repeatLabel = repeat === "off" ? t.repeatOff : repeat === "all" ? t.repeatAll : t.repeatOne;

  return (
    <div className="m-stage">
      <div ref={box} className="m-stage-cover">
        {size > 0 && <Halo track={track} size={size} />}
      </div>
      <div className="m-stage-title np-ui flex items-center gap-1">
        <div className="min-w-0 flex-1">
          <p className="np-title truncate text-[20px] font-semibold leading-tight tracking-[-0.015em] text-text" title={track.title}>
            {track.title}
          </p>
          <button
            type="button"
            onClick={() => {
              close();
              go({ name: "profile", userId: track.user.id });
            }}
            className="mt-1 block max-w-full truncate text-sm text-muted hover:text-text hover:underline"
          >
            {track.artist}
          </button>
        </div>
        <LikeButton track={track} white={white} />
        <AddToPlaylistButton track={track} />
      </div>
      <div className="m-stage-seek np-ui">
        {showRemote ? (
          <div className="flex h-11 items-center">
            <input
              type="range"
              min={0}
              max={Math.max(1, durationS)}
              step={0.5}
              value={Math.min(remotePos, Math.max(1, durationS))}
              aria-label={t.seek}
              onChange={(e) => onRemoteSeek(Number(e.target.value))}
              className="s-vol !w-full"
              style={{ "--fill": `${durationS > 0 ? Math.min(100, (remotePos / durationS) * 100) : 0}%` } as CSSProperties}
            />
          </div>
        ) : sound ? (
          <Waveform key={sound.id} track={sound} height={44} white={white} />
        ) : (
          <div className="h-11" />
        )}
        <div className="mt-1 flex justify-between">
          <Elapsed override={showRemote ? remotePos : undefined} />
          <span className="font-type text-xs tabular-nums text-muted">{duration((durationS || 0) * 1000)}</span>
        </div>
      </div>
      <div className="m-stage-controls np-ui flex items-center justify-between">
        <IconButton icon="shuffle" label={t.shuffle} on={shuffle && !inRoom} aria-pressed={shuffle && !inRoom} disabled={inRoom} onClick={onShuffle} className="h-10 w-10" />
        <IconButton icon="prev" label={t.previous} disabled={roomMember} onClick={onPrev} className="h-11 w-11" />
        <button type="button" onClick={onToggle} aria-label={active ? t.pause : t.play} title={active ? t.pause : t.play} className="s-pp h-[56px] w-[56px]">
          <Icon name={active ? "pause" : "play"} size={24} />
        </button>
        <IconButton icon="next" label={t.next} disabled={roomMember} onClick={onNext} className="h-11 w-11" />
        <IconButton icon={repeat === "one" ? "repeatOne" : "repeat"} label={repeatLabel} on={repeat !== "off" && !inRoom} disabled={inRoom} onClick={onRepeat} className="h-10 w-10" />
      </div>
      <div className="m-stage-volume np-ui">
        <FullVolume width="100%" volume={volume} muted={muted} onSetVolume={onSetVolume} onToggleMute={onToggleMute} />
      </div>
    </div>
  );
}

/** Cover, title, waveform and transport, sized to the space they have. */
function Stage({
  track,
  sound,
  showRemote,
  remotePos,
  durationS,
  active,
  repeat,
  shuffle,
  volume,
  muted,
  inRoom,
  roomMember,
  onToggle,
  onPrev,
  onNext,
  onShuffle,
  onRepeat,
  onRemoteSeek,
  onSetVolume,
  onToggleMute,
}: StageProps) {
  const t = useT();
  const go = useNav((s) => s.go);
  const close = useUi((s) => s.closeFull);
  // Spectrum → White / Accent colours the waveform and the ♥ here too
  const white = useSettings((s) => s.prefs.spectrum.color === "white");
  const box = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState(300);

  useLayoutEffect(() => {
    const el = box.current!;
    const fit = () => {
      const { width, height } = el.getBoundingClientRect();
      // the halo needs ~0.24 of the cover on each side; title, waveform, transport and volume ~252 px under it
      setSize(Math.round(Math.max(150, Math.min(340, (height - 252) / 1.5, width / 1.6))));
    };
    fit();
    const ro = new ResizeObserver(fit);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const repeatLabel = repeat === "off" ? t.repeatOff : repeat === "all" ? t.repeatAll : t.repeatOne;
  const width = Math.max(300, Math.min(440, size + 80));

  return (
    <div ref={box} className="flex h-full min-h-0 w-full min-w-0 flex-col items-center justify-center">
      <div style={{ margin: `${Math.round(size * 0.24)}px 0` }}>
        <Halo track={track} size={size} />
      </div>
      <div className="np-ui flex items-end gap-3" style={{ width }}>
        <div className="min-w-0 flex-1">
          <p className="np-title truncate text-[22px] font-semibold leading-tight tracking-[-0.015em] text-text" title={track.title}>
            {track.title}
          </p>
          <button
            type="button"
            onClick={() => {
              close();
              go({ name: "profile", userId: track.user.id });
            }}
            className="mt-1 block max-w-full truncate text-sm text-muted hover:text-text hover:underline"
          >
            {track.artist}
          </button>
        </div>
        <LikeButton track={track} white={white} />
        <AddToPlaylistButton track={track} />
      </div>
      <div className="np-ui mt-3" style={{ width }}>
        {showRemote ? (
          <div className="flex h-[34px] items-center">
            <input
              type="range"
              min={0}
              max={Math.max(1, durationS)}
              step={0.5}
              value={Math.min(remotePos, Math.max(1, durationS))}
              aria-label={t.seek}
              onChange={(e) => onRemoteSeek(Number(e.target.value))}
              className="s-vol !w-full"
              style={{ "--fill": `${durationS > 0 ? Math.min(100, (remotePos / durationS) * 100) : 0}%` } as CSSProperties}
            />
          </div>
        ) : sound ? (
          <Waveform key={sound.id} track={sound} height={34} white={white} />
        ) : (
          <div className="h-[34px]" />
        )}
        <div className="mt-1 flex justify-between">
          <Elapsed override={showRemote ? remotePos : undefined} />
          <span className="font-type text-xs tabular-nums text-muted">{duration((durationS || 0) * 1000)}</span>
        </div>
      </div>
      <div className="np-ui mt-2 flex items-center justify-between" style={{ width }}>
        <IconButton icon="shuffle" label={t.shuffle} on={shuffle && !inRoom} aria-pressed={shuffle && !inRoom} disabled={inRoom} onClick={onShuffle} />
        <IconButton icon="prev" label={t.previous} disabled={roomMember} onClick={onPrev} />
        <StudioPlay active={active} onToggle={onToggle} />
        <IconButton icon="next" label={t.next} disabled={roomMember} onClick={onNext} />
        <IconButton icon={repeat === "one" ? "repeatOne" : "repeat"} label={repeatLabel} on={repeat !== "off" && !inRoom} disabled={inRoom} onClick={onRepeat} />
      </div>
      <div className="np-ui">
        <FullVolume width={width} volume={volume} muted={muted} onSetVolume={onSetVolume} onToggleMute={onToggleMute} />
      </div>
    </div>
  );
}

/** how far (0..1) each word of a line has been sung: the line's time is shared out by the length of its words */
function sweep(words: string[], start: number, next: number, now: number) {
  const total = words.reduce((n, w) => n + w.length + 1, 0);
  const span = Math.min((next - start) * 0.9, Math.max(1.2, total * 0.075));
  const p = (now - start) / span;
  let at = 0;
  return words.map((w) => {
    const a = at / total;
    const b = (at + w.length) / total;
    at += w.length + 1;
    return Math.max(0, Math.min(1, (p - a) / (b - a)));
  });
}

/**
 * Synced words, big: the line being sung lights up word by word (timed by word length, since the words come with line
 * times only), the lines around it soften with distance. It follows the song unless you scrolled in the last 4 s; a
 * click on a line jumps there.
 */
function SweepLines({ lines, remotePos, onSeek, mobile = false }: { lines: NonNullable<Lyrics["synced"]>; remotePos?: number; onSeek?: (seconds: number) => void; mobile?: boolean }) {
  const t = useT();
  const box = useRef<HTMLDivElement>(null);
  const userScroll = useRef(0);
  const activeLineCache = useRef<{ lines: NonNullable<Lyrics["synced"]>; cur: number; spans: HTMLElement[]; lastK: string[] } | null>(null);
  const [at, setAt] = useState(-1);
  const words = useMemo(() => lines.map((l) => l.text.split(/\s+/).filter(Boolean)), [lines]);
  const isRemoteMode = remotePos !== undefined;

  const paintAt = (now: number) => {
    let cur = -1;
    for (let i = 0; i < lines.length; i++) if (lines[i]!.t <= now) cur = i;
    else break;
    setAt(cur);
    if (cur < 0) return;
    let cached = activeLineCache.current;
    if (!cached || cached.lines !== lines || cached.cur !== cur || !cached.spans[0]?.isConnected) {
      const row = box.current?.querySelector<HTMLElement>(`[data-line="${cur}"]`);
      const nodeList = row?.querySelectorAll<HTMLElement>(".w");
      if (!nodeList?.length) {
        activeLineCache.current = null;
        return;
      }
      const spans = Array.from(nodeList);
      cached = { lines, cur, spans, lastK: new Array<string>(spans.length).fill("") };
      activeLineCache.current = cached;
    }
    const { spans, lastK } = cached;
    const timed = lines[cur]!.words;
    // the source's own word times when it has them (a small lead only), else shared out by word length
    const k = timed
      ? timed.map((w) => Math.max(0, Math.min(1, (now - 0.15 - w.t) / Math.max(0.05, w.end - w.t))))
      : sweep(words[cur]!, lines[cur]!.t, lines[cur + 1]?.t ?? lines[cur]!.t + 5, now);
    for (let i = 0; i < spans.length; i++) {
      const pct = `${(k[i] ?? 0) * 100}%`;
      if (pct !== lastK[i]) {
        lastK[i] = pct;
        spans[i]!.style.setProperty("--k", pct);
      }
    }
  };
  const paintLocal = () => paintAt(currentTime() + 0.2);
  // 15 times a second while the window is visible behind another one (a second screen): fast rap changes lines more
  // often than the player's time updates come
  usePlayingLoop(
    () => {
      if (!isRemoteMode) paintLocal();
    },
    () => {
      if (!isRemoteMode) paintLocal();
    },
    [lines, isRemoteMode],
    66,
  );
  // paused, a seek still moves the light; new times show at once
  useEffect(
    () => {
      if (isRemoteMode) return;
      const first = requestAnimationFrame(paintLocal);
      const off = usePosition.subscribe(() => usePlayer.getState().status !== "playing" && paintLocal());
      return () => {
        cancelAnimationFrame(first);
        off();
      };
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [lines, isRemoteMode],
  );

  // when controlling a remote device, sync active lyric line to live remote position
  useEffect(
    () => {
      if (remotePos === undefined) return;
      const raf = requestAnimationFrame(() => paintAt(remotePos + 0.2));
      return () => cancelAnimationFrame(raf);
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [lines, remotePos],
  );

  // lines coming quicker than every 1.5 s (fast rap): the easing would keep them behind the voice
  const fast = useMemo(() => {
    const gaps = lines.slice(1).map((l, i) => l.t - lines[i]!.t).filter((g) => g > 0).sort((a, b) => a - b);
    return gaps.length > 4 && gaps[gaps.length >> 1]! < 1.5;
  }, [lines]);

  useEffect(() => {
    const el = box.current;
    if (!el || Date.now() - userScroll.current < 4000) return;
    const row = el.querySelector<HTMLElement>(`[data-line="${Math.max(0, at)}"]`);
    if (row) el.scrollTo({ top: row.offsetTop - el.clientHeight * 0.4 + row.offsetHeight / 2, behavior: fast ? "instant" : "smooth" });
  }, [at, fast]);

  return (
    <div ref={box} onTouchMove={() => (userScroll.current = Date.now())} onWheel={() => (userScroll.current = Date.now())} className={`np-lines relative h-full overflow-y-auto ${mobile ? "pr-0" : "pr-10"}${fast ? " fast" : ""}`} data-keys-own>
      <div className="h-[40%]" />
      {lines.map((l, i) => {
        const d = Math.abs(i - at);
        return (
          <button
            key={`${l.t}-${i}`}
            type="button"
            data-line={i}
            onClick={() => {
              userScroll.current = 0;
              if (onSeek) onSeek(l.t);
              else player.seek(l.t);
            }}
            className={`np-line ${i === at ? "on" : d === 1 ? "near" : d > 2 ? "far" : ""}`}
          >
            {l.words?.length ? (
              l.words.map((w, j) => (
                <span key={j} className={w.bg ? "w bg" : "w"}>
                  {w.text}
                </span>
              ))
            ) : words[i]!.length ? (
              words[i]!.map((w, j) => (
                <span key={j}>
                  {j > 0 && " "}
                  <span className="w">{w}</span>
                </span>
              ))
            ) : (
              <span className="np-gap">{t.instrumentalShort}</span>
            )}
          </button>
        );
      })}
      <div className="h-[55%]" />
    </div>
  );
}

/** The right side: synced words, plain words (until they are synced, when Auto-sync is on), or nothing. */
function Words({ track, remotePos, onSeek, mobile = false }: { track: Track; remotePos?: number; onSeek?: (seconds: number) => void; mobile?: boolean }) {
  const q = useShownLyrics(track);
  const l = q.data;
  if (q.isPending) return <LyricsSkeleton />;
  if (l?.synced?.length) return <SweepLines key={l.aligned ? "aligned" : "source"} lines={l.synced} remotePos={remotePos} onSeek={onSeek} mobile={mobile} />;
  if (l?.plain)
    return (
      <div className={`np-lines h-full overflow-y-auto ${mobile ? "pr-0" : "pr-10"}`} data-keys-own>
        <p className={`whitespace-pre-line font-medium leading-relaxed text-text/80 ${mobile ? "py-[10vh] text-[1.1rem]" : "py-[18vh] text-[1.35rem]"}`}>{l.plain}</p>
      </div>
    );
  return null;
}

function hasWords(l: Lyrics | null | undefined) {
  return !!(l?.synced?.length || l?.plain);
}

const TABS: { id: FullTab; icon: "lyrics" | "queue" | "wave" }[] = [
  { id: "lyrics", icon: "lyrics" },
  { id: "queue", icon: "queue" },
  { id: "visualizer", icon: "wave" },
];

/**
 * Studio: the full screen player over the whole window, with its own top bar ("Playing from …", Send to friends, back,
 * window buttons), the cover with its spectrum on the left, and on the right the words, the queue or nothing but the
 * picture (Visualizer); a dock at the bottom right switches them and opens Background.
 */
/**
 * The stage keeps its width; without a right side it glides to the middle (and grows a little for Visualizer) instead
 * of jumping there, and the right side fades in and out.
 */
function StudioBody({ stage, right, scale, bottom, children }: { stage: StageProps; right: boolean; scale: number; bottom: number; children: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  const [inner, setInner] = useState(0);
  useLayoutEffect(() => {
    const el = box.current!;
    const fit = () => {
      const cs = getComputedStyle(el);
      setInner(el.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight));
    };
    fit();
    const ro = new ResizeObserver(fit);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const width = Math.round(Math.min(620, Math.max(360, inner * 0.45)));
  const x = right ? 0 : Math.max(0, (inner - width) / 2);
  return (
    <div ref={box} className="absolute inset-x-0 bottom-0 top-12 flex min-h-0 gap-6 pl-6 pr-14" style={{ paddingBottom: bottom }}>
      <motion.div className="flex min-h-0 shrink-0" style={{ width }} initial={false} animate={{ x, scale }} transition={{ duration: 0.6, ease: [0.22, 1, 0.36, 1] }}>
        <Stage {...stage} />
      </motion.div>
      <AnimatePresence initial={false}>
        {right && (
          <motion.div
            key="right"
            className="flex min-h-0 min-w-0 flex-1 justify-center pt-4"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1, transition: { delay: 0.15, duration: 0.4 } }}
            exit={{ opacity: 0, transition: { duration: 0.2 } }}
          >
            {children}
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}

/** Waiting for the words: a few quiet lines where they will be. */
function LyricsSkeleton() {
  const t = useT();
  return (
    <div className="flex w-full flex-col justify-center gap-6 pb-[8vh]" aria-label={t.loadingMore} role="status">
      {[72, 58, 84, 46, 66].map((w, i) => (
        <span key={i} className="np-skel block h-[26px] rounded-md" style={{ width: `${w}%`, animationDelay: `${i * 0.12}s` }} />
      ))}
    </div>
  );
}

/**
 * Resting (Settings → Appearance → Let the player rest): true after a few seconds without the mouse or keys, false at
 * the first move. Only while `on`.
 */
function useResting(on: boolean) {
  const [resting, setResting] = useState(false);
  useEffect(() => {
    if (!on) return;
    const rest = () => setResting(true);
    let timer = window.setTimeout(rest, 3000);
    const wake = () => {
      setResting(false);
      window.clearTimeout(timer);
      timer = window.setTimeout(rest, 3000);
    };
    const events = ["pointermove", "pointerdown", "keydown", "wheel"] as const;
    for (const e of events) window.addEventListener(e, wake, { passive: true });
    return () => {
      window.clearTimeout(timer);
      for (const e of events) window.removeEventListener(e, wake);
      setResting(false);
    };
  }, [on]);
  return on && resting;
}

function StudioFull() {
  const t = useT();
  const mobile = useIsMobile();
  const fullOpen = useUi((s) => s.fullOpen);
  const close = useUi((s) => s.closeFull);
  const tab = useUi((s) => s.fullTab);
  const setTab = useUi((s) => s.setFullTab);
  const appearance = useUi((s) => s.appearance);
  const setAppearance = useUi((s) => s.setAppearance);
  const [queueOptions, setQueueOptions] = useState(false);
  const [mobileView, setMobileView] = useState<"player" | "lyrics" | "queue">(() => (useReviewing.getState().item ? "lyrics" : "player"));
  const localTrack = useCurrentTrack();
  const localSound = useStreamTrack(localTrack);
  const localStatus = usePlayer((s) => s.status);
  const localRepeat = usePlayer((s) => s.repeat);
  const localShuffle = usePlayer((s) => s.shuffle);
  const localDurationS = usePlayer((s) => s.duration);
  const inRoom = useRoom((s) => !!s.room);
  const roomMember = useRoom((s) => !!s.room && s.room.host !== s.me);
  const from = useSourceLabel();
  const {
    connectOpen,
    setConnectOpen,
    remoteActive,
    remoteDevice,
    showRemote,
    shownRemote,
    remoteDurationS,
    remotePos,
    remoteVolume,
    remoteMuted,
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
  const sound = showRemote ? null : localSound;
  const active = showRemote ? !!shownRemote?.playing : localStatus === "playing" || localStatus === "loading";
  const repeat = shownRemote ? shownRemote.repeat : localRepeat;
  const shuffle = shownRemote ? shownRemote.shuffle : localShuffle;
  const durationS = showRemote ? remoteDurationS : localDurationS;

  const canSend = useSocial((s) => !!s.status?.profile);
  const openSend = useSocial((s) => s.openSend);
  const words = useShownLyrics(track);
  const hasLyrics = words.isPending || hasWords(words.data);
  // looking for the words by hand (for this track only)
  const [searchFor, setSearchFor] = useState<number | null>(null);
  const searching = !!track && searchFor === track.id;
  // in a listening room: who's here (the queue tab shows the room)
  const listeners = useRoom((s) => s.room?.members ?? null);
  const searchVisible = searching && (mobile ? mobileView === "lyrics" : tab === "lyrics");
  const queueOptionsVisible = mobile && mobileView === "queue" && !listeners && !showRemote && queueOptions;

  // Android Back stack: unwind manual lyrics search -> autopilot panel -> sub-view -> full player.
  useLayoutEffect(() => {
    if (!fullOpen || !searchVisible) return;
    const unregister = registerBackHandler(50, () => {
      unregister();
      setSearchFor(null);
      return true;
    });
    return unregister;
  }, [fullOpen, searchVisible]);

  useLayoutEffect(() => {
    if (!fullOpen || !queueOptionsVisible) return;
    const unregister = registerBackHandler(45, () => {
      unregister();
      setQueueOptions(false);
      return true;
    });
    return unregister;
  }, [fullOpen, queueOptionsVisible]);

  useLayoutEffect(() => {
    if (!fullOpen || !mobile || mobileView === "player") return;
    const unregister = registerBackHandler(40, () => {
      unregister();
      setMobileView("player");
      return true;
    });
    return unregister;
  }, [fullOpen, mobile, mobileView]);

  useLayoutEffect(() => {
    if (!fullOpen) return;
    const unregister = registerBackHandler(30, () => {
      unregister();
      close();
      return true;
    });
    return unregister;
  }, [fullOpen, close]);

  // Esc leaves the full screen player, unless something on top of it takes the key: a menu, a sheet or a dialog
  // closes itself on the same press (its element is still in the page while this runs), and a text field keeps it
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      if ((e.target as HTMLElement | null)?.closest?.("input, textarea, select, [contenteditable='true']")) return;
      if (document.querySelector('[role="dialog"], [role="alertdialog"], [role="menu"]')) return;
      if (searchVisible) setSearchFor(null);
      else if (queueOptionsVisible) setQueueOptions(false);
      else if (mobile && mobileView !== "player") setMobileView("player");
      else close();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [close, mobile, mobileView, queueOptionsVisible, searchVisible]);
  const right = !!track && (tab === "queue" || (tab === "lyrics" && (hasLyrics || searching)));
  const label = (id: FullTab) => (id === "lyrics" ? t.lyrics : id === "queue" ? t.queue : t.visualizer);
  // the sound along the bottom (Spectrum settings) takes room from the stage
  const spec = useSettings((s) => s.prefs.spectrum);
  const bottomBand = spec.place === "bottom" || spec.place === "both";
  const [specOpen, setSpecOpen] = useState(false);
  // nothing to read here (the visualizer, a track without words) and nobody touching: the buttons fade back
  const restingOn = useSettings((s) => s.prefs.restingPlayer);
  const resting = useResting(!mobile && restingOn && !!track && !specOpen && (tab === "visualizer" || (tab === "lyrics" && !hasLyrics && !searching)));

  const stageProps: StageProps | null = track
    ? {
        track,
        sound,
        showRemote,
        remotePos,
        durationS,
        active,
        repeat,
        shuffle,
        volume: remoteVolume,
        muted: remoteMuted,
        inRoom,
        roomMember,
        onToggle,
        onPrev,
        onNext,
        onShuffle,
        onRepeat,
        onRemoteSeek,
        onSetVolume,
        onToggleMute,
      }
    : null;

  if (mobile) {
    return (
      <motion.section
        aria-label={t.nowPlaying}
        initial={{ opacity: 0, y: 24 }}
        animate={{ opacity: 1, y: 0 }}
        exit={{ opacity: 0, y: 24 }}
        transition={{ duration: 0.22, ease: [0.22, 1, 0.36, 1] }}
        className="now-playing m-np absolute inset-0 z-40 flex flex-col overflow-hidden"
      >
        <div className={`m-np-shade pointer-events-none absolute inset-0${mobileView === "player" ? "" : " reading"}`} aria-hidden="true" />
        <header className="m-np-top">
          <button
            type="button"
            className="s-ib s-glass !h-11 !w-11 shrink-0"
            onClick={close}
            aria-label={t.fullPlayerClose}
            title={t.fullPlayerClose}
          >
            <Icon name="back" size={20} className="-rotate-90" />
          </button>
          <div className="flex min-w-0 flex-1 justify-center">
            {showRemote && remoteDevice ? (
              <button type="button" onClick={() => setConnectOpen(true)} className="s-from s-glass max-w-full text-[var(--accent)] hover:underline">
                <span className={`inline-block h-2 w-2 shrink-0 rounded-full bg-[var(--accent)] ${shownRemote?.playing ? "animate-pulse" : "opacity-60"}`} aria-hidden="true" />
                <b className="truncate">{t.connectPlayingOn(remoteDevice.name)}</b>
              </button>
            ) : (
              track &&
              from && (
                <div className="s-from s-glass max-w-full">
                  <span className="h-5 w-5 shrink-0 overflow-hidden rounded-[3px] bg-white/10">
                    {track.artworkUrl && <img src={artwork(track.artworkUrl, "large") ?? undefined} alt="" className="h-full w-full object-cover" draggable={false} />}
                  </span>
                  <span className="min-w-0" title={from}>
                    <span className="block truncate text-[10px] leading-tight">{t.playingFrom}</span>
                    <b className="block truncate leading-tight">{from}</b>
                  </span>
                </div>
              )
            )}
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            {listeners && (
              <button
                type="button"
                className="s-btn s-glass !h-11 !min-w-11 shrink-0 !px-2.5"
                onClick={() => {
                  setMobileView("queue");
                  setTab("queue");
                }}
                aria-label={t.roomListeners(listeners.length)}
                title={t.listenTogether}
              >
                <Icon name="users" size={15} />
                <span className="text-xs font-semibold tabular-nums">{listeners.length}</span>
              </button>
            )}
            {canSend && track && !isLocalTrack(track.id) && (
              <button
                type="button"
                className="s-ib s-glass !h-11 !w-11 shrink-0"
                onClick={() => openSend(track)}
                aria-label={t.sendToFriends}
                title={t.sendToFriends}
              >
                <Icon name="send" size={16} />
              </button>
            )}
            <button
              type="button"
              className={`s-ib s-glass relative !h-11 !w-11 shrink-0 ${remoteActive || connectOpen ? "on" : ""}`}
              onClick={() => setConnectOpen(true)}
              aria-label={t.connectDevices}
              title={t.connectDevices}
            >
              <Icon name="device" size={16} />
              {remoteActive && <span aria-hidden="true" className="pointer-events-none absolute right-2 top-2 h-[5px] w-[5px] rounded-full bg-[var(--accent)] shadow-[0_0_6px_var(--accent)]" />}
            </button>
          </div>
        </header>
        <div className="m-np-body">
          {!track || !stageProps ? (
            <p className="relative grid flex-1 place-items-center text-sm text-muted">{t.nothingPlaying}</p>
          ) : mobileView === "player" ? (
            <MobileStage {...stageProps} />
          ) : (
            <>
              <div className="m-current mx-3 mb-1 flex shrink-0 items-center gap-2 rounded-[var(--r2,10px)] bg-white/[0.06] px-2 py-1">
                <span className="h-10 w-10 shrink-0 overflow-hidden rounded-[6px] bg-white/10">
                  {track.artworkUrl && <img src={artwork(track.artworkUrl, "t300x300") ?? undefined} alt="" className="h-full w-full object-cover" draggable={false} />}
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-[13px] font-semibold text-text">{track.title}</span>
                  <span className="block truncate text-[11.5px] text-muted">{track.artist}</span>
                </span>
                {mobileView === "queue" && !listeners && !showRemote && (
                  <button
                    type="button"
                    className={`m-np-icon${queueOptions ? " on" : ""}`}
                    aria-label={t.autopilot}
                    aria-expanded={queueOptions}
                    aria-controls="mobile-autopilot"
                    onClick={() => setQueueOptions((open) => !open)}
                  >
                    <Icon name="radio" size={19} />
                  </button>
                )}
                <button
                  type="button"
                  onClick={onToggle}
                  aria-label={active ? t.pause : t.play}
                  title={active ? t.pause : t.play}
                  className="s-pp h-11 w-11 shrink-0"
                >
                  <Icon name={active ? "pause" : "play"} size={18} />
                </button>
              </div>
              {mobileView === "queue" ? (
                <div className="m-queue min-h-0 flex-1 overflow-y-auto px-3 pb-2">
                  {!listeners && !showRemote && (
                    <div id="mobile-autopilot" hidden={!queueOptions}>
                      <AutopilotControls />
                    </div>
                  )}
                  {listeners ? <RoomPanel /> : <QueueList showActions />}
                </div>
              ) : (
                <div className="flex min-h-0 flex-1 flex-col">
                  {searching ? (
                    <div className="min-h-0 flex-1 overflow-y-auto px-1 pt-2" data-keys-own>
                      <ManualSearch track={track} onDone={() => setSearchFor(null)} />
                    </div>
                  ) : hasLyrics ? (
                    <div className="flex min-h-0 flex-1 flex-col px-4">
                      <Words key={track.id} track={track} remotePos={showRemote ? remotePos : undefined} onSeek={showRemote ? onRemoteSeek : undefined} mobile />
                    </div>
                  ) : words.isError ? (
                    <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 px-6 text-center">
                      <Icon name="lyrics" size={28} className="text-muted/60" />
                      <p className="text-sm text-muted">{t.lyricsOffline}</p>
                      <button type="button" className="s-btn s-glass" onClick={() => void words.refetch()}>
                        {t.tryAgain}
                      </button>
                    </div>
                  ) : (
                    <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 px-6 text-center">
                      <Icon name="lyrics" size={28} className="text-muted/60" />
                      <p className="text-sm text-muted">{t.noLyricsShort}</p>
                      <button type="button" className="s-btn s-glass" onClick={() => setSearchFor(track.id)}>
                        {t.lyricsSearch}
                      </button>
                    </div>
                  )}
                  {!words.isPending && (
                    <p className="np-ui flex shrink-0 flex-wrap items-center gap-x-1.5 gap-y-1 px-4 py-2 text-[11px] text-[var(--s-dim)]">
                      <Icon name="lyrics" size={14} />
                      {searching ? (
                        <button type="button" className="hover:text-text" onClick={() => setSearchFor(null)}>
                          {t.cancel}
                        </button>
                      ) : hasWords(words.data) ? (
                        <>
                          <LyricsSource lyrics={words.data} syncing={words.syncing} />
                          <SuggestLink track={track} lyrics={words.data} /> ·
                          <button type="button" className="hover:text-text" onClick={() => setSearchFor(track.id)}>
                            {t.lyricsWrong}
                          </button>
                        </>
                      ) : words.isError ? (
                        <>
                          {t.lyricsOffline}
                          <button type="button" className="text-muted hover:text-text" onClick={() => void words.refetch()}>
                            {t.tryAgain}
                          </button>
                        </>
                      ) : (
                        <>
                          {t.noLyricsShort} ·
                          <button type="button" className="text-muted hover:text-text" onClick={() => setSearchFor(track.id)}>
                            {t.lyricsSearch}
                          </button>
                        </>
                      )}
                    </p>
                  )}
                  <ReviewBar track={track} />
                </div>
              )}
            </>
          )}
        </div>
        {track && !showRemote && bottomBand && mobileView === "player" && <BottomSpectrum look={spec} />}
        <SpectrumPopover open={specOpen} onClose={() => setSpecOpen(false)} />
        <div className="m-np-dock s-glass">
          <div className="flex min-w-0 flex-1 gap-0.5" role="tablist" aria-label={t.nowPlaying}>
            <button
              type="button"
              role="tab"
              aria-selected={mobileView === "player"}
              className={`m-np-tab ${mobileView === "player" ? "on" : ""}`}
              onClick={() => setMobileView("player")}
            >
              <Icon name="disc" size={17} />
              <span>{t.playerTab}</span>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mobileView === "lyrics"}
              className={`m-np-tab ${mobileView === "lyrics" ? "on" : ""}`}
              onClick={() => {
                setMobileView("lyrics");
                setTab("lyrics");
              }}
            >
              <Icon name="lyrics" size={17} />
              <span>{t.lyrics}</span>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mobileView === "queue"}
              className={`m-np-tab ${mobileView === "queue" ? "on" : ""}`}
              onClick={() => {
                setMobileView("queue");
                setTab("queue");
              }}
            >
              <Icon name="queue" size={17} />
              <span>{t.queue}</span>
            </button>
          </div>
          <span aria-hidden="true" className="mx-1 my-1 w-px self-stretch bg-white/[0.12]" />
          <div className="flex shrink-0 gap-0.5">
            <button
              type="button"
              className={`m-np-icon ${specOpen ? "on" : ""}`}
              onClick={() => {
                setAppearance(null);
                setSpecOpen((o) => !o);
              }}
              aria-expanded={specOpen}
              aria-label={t.spectrum}
              title={t.spectrum}
              data-spectrum-toggle
            >
              <Icon name="sparkle" size={18} />
            </button>
            <button
              type="button"
              className={`m-np-icon ${appearance === "full" ? "on" : ""}`}
              onClick={() => {
                setSpecOpen(false);
                setAppearance(appearance === "full" ? null : "full");
              }}
              aria-expanded={appearance === "full"}
              aria-label={t.background}
              title={t.background}
              data-appearance-toggle
            >
              <Icon name="image" size={18} />
            </button>
          </div>
        </div>
      </motion.section>
    );
  }

  return (
    <motion.section
      aria-label={t.nowPlaying}
      initial={{ opacity: 0, scale: 0.985 }}
      animate={{ opacity: 1, scale: 1 }}
      exit={{ opacity: 0, scale: 0.985 }}
      transition={{ duration: 0.24, ease: "easeOut" }}
      className={`now-playing absolute inset-0 z-40 overflow-hidden${resting ? " resting" : ""}`}
    >
      <div className="absolute inset-0 bg-[rgba(4,4,7,0.22)]" />
      <header className="s-ftb" data-tauri-drag-region>
        {showRemote && remoteDevice ? (
          <button type="button" onClick={() => setConnectOpen(true)} className="s-from s-glass text-[var(--accent)] hover:underline">
            <span className={`inline-block h-2 w-2 shrink-0 rounded-full bg-[var(--accent)] ${shownRemote?.playing ? "animate-pulse" : "opacity-60"}`} aria-hidden="true" />
            <b className="truncate">{t.connectPlayingOn(remoteDevice.name)}</b>
          </button>
        ) : (
          track &&
          from && (
            <div className="s-from s-glass">
              <span className="h-5 w-5 shrink-0 overflow-hidden rounded-[3px] bg-white/10">{track.artworkUrl && <img src={artwork(track.artworkUrl, "large") ?? undefined} alt="" className="h-full w-full object-cover" draggable={false} />}</span>
              {t.playingFrom} <b className="truncate">{from}</b>
            </div>
          )
        )}
        <div className="ml-auto flex h-full items-center gap-1.5">
          {listeners && (
            <button type="button" className="s-btn s-glass" onClick={() => setTab("queue")} title={t.listenTogether}>
              <span className="flex -space-x-1.5">
                {listeners.slice(0, 4).map((m) => (
                  <Avatar key={m.code} name={m.name} code={m.code} size={18} />
                ))}
              </span>
              {t.roomListeners(listeners.length)}
            </button>
          )}
          {canSend && track && !isLocalTrack(track.id) && (
            <button type="button" className="s-btn s-glass" onClick={() => openSend(track)}>
              <Icon name="send" size={14} />
              {t.sendToFriends}
            </button>
          )}
          <button
            type="button"
            className={`s-ib s-glass relative !h-[30px] !w-[30px] ${remoteActive || connectOpen ? "on" : ""}`}
            onClick={() => setConnectOpen(true)}
            aria-label={t.connectDevices}
            title={t.connectDevices}
          >
            <Icon name="device" size={14} />
            {remoteActive && <span aria-hidden="true" className="pointer-events-none absolute right-1 top-1 h-[5px] w-[5px] rounded-full bg-[var(--accent)] shadow-[0_0_6px_var(--accent)]" />}
          </button>
          <button type="button" className="s-ib s-glass !h-[30px] !w-[30px]" onClick={close} aria-label={t.fullPlayerClose} title={t.fullPlayerClose}>
            <Icon name="collapse" size={14} />
          </button>
          <div className="ml-1 h-full">
            <WindowButtons />
          </div>
        </div>
      </header>
      {track ? (
        <StudioBody
          stage={{
            track,
            sound,
            showRemote,
            remotePos,
            durationS,
            active,
            repeat,
            shuffle,
            volume: remoteVolume,
            muted: remoteMuted,
            inRoom,
            roomMember,
            onToggle,
            onPrev,
            onNext,
            onShuffle,
            onRepeat,
            onRemoteSeek,
            onSetVolume,
            onToggleMute,
          }}
          right={right}
          scale={tab === "visualizer" ? 1.08 : 1}
          bottom={bottomBand ? spec.height + 72 : 56}
        >
          {tab === "queue" ? (
            <div className="s-fullq flex min-h-0 w-full max-w-[460px] flex-col overflow-y-auto">
              {listeners ? (
                <RoomPanel />
              ) : (
                <>
                  <QueueList showActions />
                  {!showRemote && (
                    <div className="mt-3 shrink-0">
                      <AutopilotControls />
                    </div>
                  )}
                </>
              )}
            </div>
          ) : searching ? (
            <div className="w-full max-w-[560px] overflow-y-auto pt-[12vh]" data-keys-own>
              <ManualSearch track={track} onDone={() => setSearchFor(null)} />
            </div>
          ) : (
            <div className="flex min-h-0 w-full max-w-[640px]">
              <Words key={track.id} track={track} remotePos={showRemote ? remotePos : undefined} onSeek={showRemote ? onRemoteSeek : undefined} />
            </div>
          )}
        </StudioBody>
      ) : (
        <p className="relative grid h-full place-items-center text-sm text-muted">{t.nothingPlaying}</p>
      )}
      {track && tab === "lyrics" && !words.isPending && (
        <p className="np-ui absolute bottom-5 left-6 flex items-center gap-1.5 text-[11px] text-[var(--s-dim)]">
          <Icon name="lyrics" size={14} />
          {searching ? (
            <button type="button" className="hover:text-text" onClick={() => setSearchFor(null)}>
              {t.cancel}
            </button>
          ) : hasWords(words.data) ? (
            <>
              <LyricsSource lyrics={words.data} syncing={words.syncing} />
              <SuggestLink track={track} lyrics={words.data} /> ·
              <button type="button" className="hover:text-text" onClick={() => setSearchFor(track.id)}>
                {t.lyricsWrong}
              </button>
            </>
          ) : words.isError ? (
            <>
              {t.lyricsOffline}
              <button type="button" className="text-muted hover:text-text" onClick={() => void words.refetch()}>
                {t.tryAgain}
              </button>
            </>
          ) : (
            <>
              {t.noLyricsShort} ·
              <button type="button" className="text-muted hover:text-text" onClick={() => setSearchFor(track.id)}>
                {t.lyricsSearch}
              </button>
            </>
          )}
        </p>
      )}
      {track && tab === "lyrics" && <ReviewBar track={track} />}
      {track && !showRemote && bottomBand && <BottomSpectrum look={spec} />}
      <SpectrumPopover open={specOpen} onClose={() => setSpecOpen(false)} />
      <div className="s-dock s-glass">
        <div className="flex gap-0.5" role="tablist" aria-label={t.nowPlaying}>
          {TABS.map((x) => (
            <button key={x.id} type="button" role="tab" aria-selected={tab === x.id} className={tab === x.id ? "on" : ""} onClick={() => setTab(x.id)}>
              <Icon name={x.icon} size={14} />
              {label(x.id)}
            </button>
          ))}
        </div>
        <span aria-hidden="true" className="mx-1 my-1 w-px bg-white/[0.12]" />
        <div className="flex gap-0.5">
          <button
            type="button"
            className={specOpen ? "on" : ""}
            onClick={() => {
              setAppearance(null);
              setSpecOpen((o) => !o);
            }}
            aria-expanded={specOpen}
            data-spectrum-toggle
          >
            <Icon name="sparkle" size={14} />
            {t.spectrum}
          </button>
          <button
            type="button"
            className={appearance === "full" ? "on" : ""}
            onClick={() => {
              setSpecOpen(false);
              setAppearance(appearance === "full" ? null : "full");
            }}
            aria-expanded={appearance === "full"}
            data-appearance-toggle
          >
            <Icon name="image" size={14} />
            {t.background}
          </button>
        </div>
      </div>
    </motion.section>
  );
}

/** The player over the whole window (under the title bar): opens from the player bar's cover or its ⤢ button. */
export default function NowPlaying() {
  const open = useUi((s) => s.fullOpen);
  return <AnimatePresence>{open && <StudioFull />}</AnimatePresence>;
}
