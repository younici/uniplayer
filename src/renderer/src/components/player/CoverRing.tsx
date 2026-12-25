import { useEffect, useRef } from "react";
import { analyser } from "@/audio/engine";
import { getActivity, subscribeActivity } from "@/lib/activity";
import { onPalette, palette } from "@/lib/look";
import { useReducedMotion } from "@/lib/reduced-motion";
import { usePlayer } from "@/state/player";

const BANDS = 48;
const LINES = 64;

/** a point on a rounded square's outline at 0..1 of the way round, with its outward normal */
export function outlinePoint(u: number, x: number, y: number, w: number, h: number, r: number): [number, number, number, number] {
  const sw = w - 2 * r;
  const sh = h - 2 * r;
  const arc = (Math.PI / 2) * r;
  let d = u * (2 * sw + 2 * sh + 4 * arc);
  const corner = (cx: number, cy: number, a0: number, s: number): [number, number, number, number] => {
    const a = a0 + s / r;
    return [cx + Math.cos(a) * r, cy + Math.sin(a) * r, Math.cos(a), Math.sin(a)];
  };
  const parts: [number, (s: number) => [number, number, number, number]][] = [
    [sw, (s) => [x + r + s, y, 0, -1]],
    [arc, (s) => corner(x + w - r, y + r, -Math.PI / 2, s)],
    [sh, (s) => [x + w, y + r + s, 1, 0]],
    [arc, (s) => corner(x + w - r, y + h - r, 0, s)],
    [sw, (s) => [x + w - r - s, y + h, 0, 1]],
    [arc, (s) => corner(x + r, y + h - r, Math.PI / 2, s)],
    [sh, (s) => [x, y + h - r - s, -1, 0]],
    [arc, (s) => corner(x + r, y + r, Math.PI, s)],
  ];
  for (const [len, at] of parts) {
    if (d <= len) return at(d);
    d -= len;
  }
  return parts[0]![1](0);
}

const outlineCache = new Map<string, Float32Array>();

/** Precomputed rounded-square outline points and outward normals as [x, y, nx, ny, ...] for `n` evenly spaced samples. */
export function outlinePoints(n: number, x: number, y: number, w: number, h: number, r: number): Float32Array {
  const key = `${n}:${x}:${y}:${w}:${h}:${r}`;
  let pts = outlineCache.get(key);
  if (!pts) {
    if (outlineCache.size >= 32) outlineCache.clear();
    pts = new Float32Array(n * 4);
    for (let i = 0; i < n; i++) {
      const [px, py, nx, ny] = outlinePoint(i / n, x, y, w, h, r);
      const o = i * 4;
      pts[o] = px;
      pts[o + 1] = py;
      pts[o + 2] = nx;
      pts[o + 3] = ny;
    }
    outlineCache.set(key, pts);
  }
  return pts;
}

/** the loudest band lately, per output array: quiet tracks are lifted so the lines still move */
const peaks = new WeakMap<Float32Array, number>();

/** cached log-spaced frequency bin edges [a0, b0, a1, b1, ...] per (bands, bufLen, sampleRate, fftSize) */
const bandEdgesCache = new Map<string, Int32Array>();
let lastBands = 0;
let lastBufLen = 0;
let lastSampleRate = 0;
let lastFftSize = 0;
let lastEdges: Int32Array | null = null;

function bandEdges(bands: number, bufLen: number, sampleRate: number, fftSize: number): Int32Array {
  if (lastEdges && lastBands === bands && lastBufLen === bufLen && lastSampleRate === sampleRate && lastFftSize === fftSize) {
    return lastEdges;
  }
  const key = `${bands}:${bufLen}:${sampleRate}:${fftSize}`;
  let edges = bandEdgesCache.get(key);
  if (!edges) {
    if (bandEdgesCache.size >= 16) bandEdgesCache.clear();
    edges = new Int32Array(bands * 2);
    const hz = sampleRate / fftSize;
    const ratio = 14000 / 40;
    for (let i = 0; i < bands; i++) {
      const lo = 40 * Math.pow(ratio, i / bands);
      const hi = 40 * Math.pow(ratio, (i + 1) / bands);
      const a = Math.max(1, Math.floor(lo / hz));
      const b = Math.max(a, Math.min(bufLen - 1, Math.ceil(hi / hz)));
      edges[i * 2] = a;
      edges[i * 2 + 1] = b;
    }
    bandEdgesCache.set(key, edges);
  }
  lastBands = bands;
  lastBufLen = bufLen;
  lastSampleRate = sampleRate;
  lastFftSize = fftSize;
  lastEdges = edges;
  return edges;
}

/** the spectrum in BANDS log-spaced bands (40 Hz – 14 kHz), each 0..1, relative to the recent loudest (auto gain) */
export function spectrum(node: AnalyserNode, buf: Uint8Array<ArrayBuffer>, out: Float32Array) {
  node.getByteFrequencyData(buf);
  const edges = bandEdges(out.length, buf.length, node.context.sampleRate, node.fftSize);
  let loudest = 0;
  for (let j = 0; j < buf.length; j++) if (buf[j]! > loudest) loudest = buf[j]!;
  // falls slowly (~10 s to halve at 30 fps), rises at once; never lifts near-silence more than 4×
  const peak = Math.max((peaks.get(out) ?? 0) * 0.998, loudest / 255, 0.25);
  peaks.set(out, peak);
  const gain = 0.9 / peak;
  for (let i = 0; i < out.length; i++) {
    const a = edges[i * 2]!;
    const b = edges[i * 2 + 1]!;
    let sum = 0;
    for (let j = a; j <= b; j++) sum += buf[j]!;
    const v = Math.min(1, (sum / (b - a + 1) / 255) * gain);
    // quick up, slower down
    out[i] = v > out[i]! ? v : out[i]! + (v - out[i]!) * 0.25;
  }
}

/**
 * Thin spectrum lines standing out of the small cover's outline in the player bar (studio design): the lows at the
 * bottom, the highs at the top, the same on both sides; the loud ones take the accent. 30 frames a second, only while
 * music plays and the window is in front; otherwise it is cleared. Pauses cleanly when reduced motion is enabled.
 */
export default function CoverRing({ size }: { size: number }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const accentRef = useRef("178, 160, 230");
  const reducedMotion = useReducedMotion();

  useEffect(() => {
    accentRef.current = palette().accent.map(Math.round).join(", ");
    return onPalette((p) => {
      accentRef.current = p.accent.map(Math.round).join(", ");
    });
  }, []);

  useEffect(() => {
    const cv = canvas.current!;
    const g = cv.getContext("2d")!;
    const pad = 22;
    const box = size + 44;
    let scale = Math.min(2, window.devicePixelRatio || 1);
    const resize = () => {
      const next = Math.min(2, window.devicePixelRatio || 1);
      const bw = Math.round(box * next);
      const bh = Math.round(box * next);
      if (cv.width !== bw || cv.height !== bh) {
        cv.width = bw;
        cv.height = bh;
      }
      scale = next;
    };
    resize();
    if (reducedMotion) {
      g.clearRect(0, 0, cv.width, cv.height);
      return;
    }
    const levels = new Float32Array(BANDS);
    let buf: Uint8Array<ArrayBuffer> | null = null;
    let timer = 0;
    let ptsScale = scale;
    let pts = outlinePoints(LINES, (pad - 4) * scale, (pad - 4) * scale, (size + 8) * scale, (size + 8) * scale, 8 * scale);
    const draw = () => {
      resize();
      if (ptsScale !== scale) {
        ptsScale = scale;
        pts = outlinePoints(LINES, (pad - 4) * scale, (pad - 4) * scale, (size + 8) * scale, (size + 8) * scale, 8 * scale);
      }
      const node = analyser();
      buf ??= new Uint8Array(node.frequencyBinCount);
      spectrum(node, buf, levels);
      g.clearRect(0, 0, cv.width, cv.height);
      const accent = accentRef.current;
      g.lineWidth = 1.4 * scale;
      for (let i = 0; i < LINES; i++) {
        const m = Math.abs((((i / LINES) * 2 + 1) % 2) - 1);
        const v = levels[Math.min(BANDS - 1, Math.floor(m * BANDS * 0.8))]!;
        const o = i * 4;
        const px = pts[o]!;
        const py = pts[o + 1]!;
        const nx = pts[o + 2]!;
        const ny = pts[o + 3]!;
        const len = Math.min(9, 1 + v * v * 8) * scale;
        g.strokeStyle = v > 0.55 ? `rgba(${accent}, 0.9)` : `rgba(255,255,255,${0.12 + v * 0.35})`;
        g.beginPath();
        g.moveTo(px, py);
        g.lineTo(px + nx * len, py + ny * len);
        g.stroke();
      }
    };
    const sync = () => {
      const run = usePlayer.getState().status === "playing" && getActivity() === "active";
      if (run && !timer) timer = window.setInterval(draw, 33);
      if (!run && timer) {
        window.clearInterval(timer);
        timer = 0;
        levels.fill(0);
        g.clearRect(0, 0, cv.width, cv.height);
      }
    };
    sync();
    const offActivity = subscribeActivity(sync);
    const offPlayer = usePlayer.subscribe((s, prev) => s.status !== prev.status && sync());
    return () => {
      window.clearInterval(timer);
      offActivity();
      offPlayer();
    };
  }, [size, reducedMotion]);
  const box = size + 44;
  return <canvas ref={canvas} width={box} height={box} aria-hidden="true" className="pointer-events-none absolute" style={{ width: box, height: box, left: -22, top: -22 }} />;
}
