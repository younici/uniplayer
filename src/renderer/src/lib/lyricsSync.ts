import { create } from "zustand";
import type { LyricsSyncBefore, LyricsSyncUnavailableReason } from "@shared/ipc";
import type { Lyrics, LyricsSyncStatus, SyncRequest, SyncResult } from "@shared/types";

/**
 * Auto-sync of plain words (main: uniplayer-lyrics/whisper): the page decodes the track's sound (Web Audio is here)
 * to mono 16 kHz and Rust's worker matches the words to it. The status of the model lives in a small store.
 */

export const useLyricsSync = create<{ status: LyricsSyncStatus | null }>(() => ({ status: null }));

export type LyricsSyncOutcome =
  | { state: "ready"; result: SyncResult }
  | { state: "noMatch" }
  | { state: "unavailable"; reason: LyricsSyncUnavailableReason }
  | { state: "cancelled" };

export interface SyncLyricsOptions {
  /** Bypass a cached `noMatch` outcome for an explicit manual retry. */
  force?: boolean;
}

export interface SyncLyricsDeps {
  before: (q: SyncRequest) => Promise<LyricsSyncBefore>;
  decode: (trackId: number, signal: AbortSignal) => Promise<Float32Array | null>;
  run: (q: SyncRequest, pcm: Float32Array, force?: boolean) => Promise<SyncResult | null>;
  cancel: () => Promise<void>;
}

let started = false;
/** Reads the status once and follows its changes (download progress, a song being worked out). */
export function watchLyricsSync() {
  if (started) return;
  started = true;
  void import("./sky").then(({ call, on }) => {
    on("lyricsSync:status", (status) => useLyricsSync.setState({ status }));
    void call("lyricsSync:status").then((status) => useLyricsSync.setState({ status }));
  });
}

const SAMPLE_RATE = 16000;

/** The whole track as mono 16 kHz samples: an HLS stream's segments glued together (and its init part), or the file. */
async function decode(trackId: number, signal: AbortSignal): Promise<Float32Array | null> {
  const { call } = await import("./sky");
  const stream = await call("data:stream", trackId);
  // a 30 s preview is not the song
  if (stream.snipped) return null;
  const get = async (url: string) => {
    const res = await fetch(url, { signal });
    if (!res.ok) throw new Error(`the stream answered ${res.status}`);
    return res.arrayBuffer();
  };
  let bytes: ArrayBuffer;
  if (stream.protocol === "hls") {
    const list = await (await fetch(stream.url, { signal })).text();
    const base = new URL(stream.url);
    const init = /#EXT-X-MAP:URI="([^"]+)"/.exec(list)?.[1];
    const segments = list
      .split(/\r?\n/)
      .filter((l) => l && !l.startsWith("#"))
      .map((l) => new URL(l, base).href);
    const parts: ArrayBuffer[] = init ? [await get(new URL(init, base).href)] : [];
    // six at a time
    for (let i = 0; i < segments.length; i += 6) parts.push(...(await Promise.all(segments.slice(i, i + 6).map(get))));
    const all = new Uint8Array(parts.reduce((n, p) => n + p.byteLength, 0));
    let at = 0;
    for (const p of parts) {
      all.set(new Uint8Array(p), at);
      at += p.byteLength;
    }
    bytes = all.buffer;
  } else bytes = await get(stream.url);
  const decoded = await new OfflineAudioContext(1, 1, 44100).decodeAudioData(bytes);
  // mono 16 kHz: an offline context of one channel mixes down and resamples
  const out = new OfflineAudioContext(1, Math.ceil(decoded.duration * SAMPLE_RATE), SAMPLE_RATE);
  const src = out.createBufferSource();
  src.buffer = decoded;
  src.connect(out.destination);
  src.start();
  return (await out.startRendering()).getChannelData(0);
}

async function defaultDeps(): Promise<SyncLyricsDeps> {
  const { call } = await import("./sky");
  return {
    before: (q) => call("lyricsSync:before", q),
    decode,
    run: (q, pcm, force) => call("lyricsSync:run", q, pcm, force),
    cancel: () => call("lyricsSync:cancel"),
  };
}

/**
 * Builds an auto-sync request for plain lyrics or source-timed lyrics; returns `null` when lyrics
 * are missing or carry manual/community timings that must be preserved verbatim.
 */
export function buildSyncRequest(l: Lyrics | null | undefined, soundId: number): SyncRequest | null {
  if (!l) return null;
  // Words timed by hand (user's own or moderator-approved community timings) are kept as they are.
  if ((l.source === "own" || l.source === "community") && l.synced?.length) return null;
  const timed = l.synced?.filter((x) => x.text.trim()) ?? [];
  const words = timed.length ? timed.map((x) => x.text).join("\n") : l.plain;
  if (!words?.trim()) return null;
  return {
    trackId: soundId,
    source: l.source ?? "lrclib",
    lyricsId: l.id,
    plain: words,
    ...(timed.length ? { times: timed.map((x) => x.t) } : {}),
  };
}

const largestMove = (t: { scale: number; shift: number }, duration: number) =>
  Math.max(Math.abs(t.shift), Math.abs((t.scale - 1) * duration + t.shift));

/**
 * Applies a ready auto-sync outcome to `lyrics` while preserving manual/community timings and
 * leaving `noMatch` / `unavailable` / `cancelled` states untouched as plain lyrics.
 */
export function applySyncOutcome(
  lyrics: Lyrics | null | undefined,
  outcome: LyricsSyncOutcome | null | undefined,
  durationMs: number,
): Lyrics | null | undefined {
  if (!lyrics || !outcome || outcome.state !== "ready") return lyrics;
  if ((lyrics.source === "own" || lyrics.source === "community") && lyrics.synced?.length) return lyrics;
  const r = outcome.result;
  if ("lines" in r) return { ...lyrics, synced: r.lines, aligned: true };
  // Moving lines by under a second is within measurement tolerance, not a different upload.
  if (lyrics.synced && "shift" in r && largestMove(r, durationMs / 1000) >= 1) {
    const at = (t: number) => r.scale * t + r.shift;
    return {
      ...lyrics,
      fitted: r,
      synced: lyrics.synced.map((x) => ({
        ...x,
        t: at(x.t),
        ...(x.words ? { words: x.words.map((w) => ({ ...w, t: at(w.t), end: at(w.end) })) } : {}),
      })),
    };
  }
  return lyrics;
}

/**
 * Executes the explicit `lyricsSync:before` -> optional audio decode -> `lyricsSync:run` flow
 * using injected dependencies (used directly by unit tests and via IPC by `syncLyrics`).
 */
export async function runLyricsSync(
  q: SyncRequest,
  signal: AbortSignal,
  deps: SyncLyricsDeps,
  options?: SyncLyricsOptions,
): Promise<LyricsSyncOutcome> {
  if (signal.aborted) return { state: "cancelled" };
  const before = await deps.before(q);
  if (signal.aborted) return { state: "cancelled" };

  if (before.state === "ready") {
    return { state: "ready", result: before.result };
  }
  if (before.state === "unavailable") {
    return { state: "unavailable", reason: before.reason ?? "unsupported" };
  }
  if (before.state === "noMatch" && !options?.force) {
    return { state: "noMatch" };
  }

  let pcm: Float32Array | null;
  try {
    pcm = await deps.decode(q.trackId, signal);
  } catch (err) {
    if (signal.aborted) return { state: "cancelled" };
    throw err;
  }
  if (signal.aborted) return { state: "cancelled" };
  if (!pcm || pcm.length === 0) {
    return { state: "unavailable", reason: "unsupported" };
  }

  const onAbort = () => {
    void deps.cancel().catch(() => undefined);
  };
  signal.addEventListener("abort", onAbort, { once: true });
  try {
    const result = await deps.run(q, pcm, options?.force);
    if (signal.aborted) return { state: "cancelled" };
    if (result) return { state: "ready", result };
    return { state: "noMatch" };
  } finally {
    signal.removeEventListener("abort", onAbort);
  }
}

/** These words in this track: checks cached status first and runs alignment once on `miss`. */
export async function syncLyrics(
  q: SyncRequest,
  signal: AbortSignal,
  options?: SyncLyricsOptions,
): Promise<LyricsSyncOutcome> {
  const deps = await defaultDeps();
  return runLyricsSync(q, signal, deps, options);
}
