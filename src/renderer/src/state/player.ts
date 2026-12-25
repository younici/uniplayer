import { create } from "zustand";
import type { PlayerSnapshot, RepeatMode } from "@shared/ipc";
import { isLocalTrack, type ErrorCode, type Page, type QueueSource, type Track } from "@shared/types";
import * as engine from "@/audio/engine";
import { getActivity, subscribeActivity } from "@/lib/activity";
import { AUTOPILOT_REJECTED_TTL_MS, isAlteredVersion, normalizeTrackKey, pickWeightedAutopilotSeeds, primaryArtistKey, rankAutopilotCandidates } from "@/lib/autopilot";
import { isHidden } from "@/lib/hidden";
import { call } from "@/lib/sky";
import { artistKey, balancedShuffle, spaceBatch } from "@/lib/smart-shuffle";
import { useLikes } from "./likes";
import { useSettings } from "./settings";
import { useUi } from "./ui";

export type PlayerStatus = "idle" | "loading" | "playing" | "paused" | "error";

interface PlayerStore {
  queue: Track[];
  index: number;
  source: QueueSource;
  shuffle: boolean;
  /** the loaded list in its own order, kept while shuffled (to go back to it) */
  original: Track[] | null;
  /**
   * Track ids still to come, in play order: the rest of a shuffled list, or the list in order after what's loaded.
   * Filled into the queue a few at a time as it plays.
   */
  pending: number[];
  /** where the autopilot's similar tracks begin in the queue, -1 when there are none */
  autoFrom: number;
  status: PlayerStatus;
  error: ErrorCode | null;
  duration: number;
  volume: number;
  muted: boolean;
  repeat: RepeatMode;
}

const HISTORY_LIMIT = 300;
const FILL = 20; // tracks fetched from `pending` at a time
const AHEAD = 3; // keep at least this many tracks queued after the current one
/** Can this track be played (directly, or through another upload that may be found)? */
export const canPlay = (t: Track | undefined) => playable(t);
const playable = (t: Track | undefined): boolean =>
  !!t && !isHidden(t) && (t.playability === "ok" || t.playability === "preview" || (needsSub(t) && useSubs.getState().byTrack[t.id]?.state !== "none"));

// ---- substitutes: another playable upload of a track SoundCloud only streams with DRM (or as a preview) -----------

interface Sub {
  state: "searching" | "found" | "none";
  candidates: Track[];
  pick: number;
  /** "none" because the search failed (timeout, network), not because nothing exists: searched again next time */
  failed?: boolean;
  /** the deep search ("try another upload" ran out of candidates) was done */
  deep?: boolean;
}

/** What was found for each protected track this session (main also remembers it on disk). */
export const useSubs = create<{ byTrack: Record<number, Sub> }>(() => ({ byTrack: {} }));
const setSub = (id: number, sub: Sub) => useSubs.setState((s) => ({ byTrack: { ...s.byTrack, [id]: sub } }));

/** Should this track be played from another upload? (Settings → substitute, and not switched off for this track.) */
export function needsSub(t: Track) {
  const p = useSettings.getState().prefs;
  return p.substitute && t.playability !== "ok" && !p.noSubstitute.includes(t.id);
}

/** The upload that plays instead of `t`, once found. */
export function substituteFor(t: Track): Track | null {
  const s = useSubs.getState().byTrack[t.id];
  return s?.state === "found" ? (s.candidates[s.pick] ?? null) : null;
}

/** For the player bar and the waveform: the track whose sound actually plays. */
export function useStreamTrack(track: Track | null): Track | null {
  const sub = useSubs((s) => (track ? s.byTrack[track.id] : undefined));
  const on = useSettings((s) => !!track && s.prefs.substitute && !s.prefs.noSubstitute.includes(track.id));
  if (!track || track.playability === "ok" || !on || sub?.state !== "found") return track;
  return sub.candidates[sub.pick] ?? track;
}

const pendingSubs = new Map<number, Promise<Track | null>>();

/** Finds (once) the other upload for a protected track; null when there is none. */
function resolveSub(t: Track): Promise<Track | null> {
  const known = useSubs.getState().byTrack[t.id];
  if (known?.state === "found") return Promise.resolve(known.candidates[known.pick] ?? null);
  if (known?.state === "none" && !known.failed) return Promise.resolve(null);
  const pending = pendingSubs.get(t.id);
  if (pending) return pending;
  setSub(t.id, { state: "searching", candidates: [], pick: 0 });
  const timeout = new Promise<never>((_, reject) => setTimeout(() => reject(new Error("timeout")), 25_000));
  const run = Promise.race([call("data:alternatives", t.id), timeout])
    .then((list) => {
      const ok = list.filter((c) => !isHidden(c));
      setSub(t.id, ok.length ? { state: "found", candidates: ok, pick: 0 } : { state: "none", candidates: [], pick: 0 });
      return ok[0] ?? null;
    })
    .catch(() => {
      setSub(t.id, { state: "none", candidates: [], pick: 0, failed: true });
      return null;
    })
    .finally(() => pendingSubs.delete(t.id));
  pendingSubs.set(t.id, run);
  return run;
}

/** Look for the next track's substitute while this one plays, so the change (and the crossfade) is seamless. */
function prefetchNextSub() {
  const { index, repeat, queue } = get();
  const next = queue[nextIndex(index, repeat === "all")];
  if (next && needsSub(next)) void resolveSub(next);
}

export const usePlayer = create<PlayerStore>(() => ({
  queue: [],
  index: -1,
  source: { kind: "static" },
  shuffle: false,
  original: null,
  pending: [],
  autoFrom: -1,
  status: "idle",
  error: null,
  duration: 0,
  volume: 0.8,
  muted: false,
  repeat: "off",
}));

/** Position in seconds, ~4 updates a second (from the audio element); kept apart so lists don't re-render. */
export const usePosition = create<{ position: number }>(() => ({ position: 0 }));

export const currentTrack = () => {
  const { queue, index } = usePlayer.getState();
  return queue[index] ?? null;
};
export const useCurrentTrack = () => usePlayer((s) => s.queue[s.index] ?? null);

const set = usePlayer.setState;
const get = usePlayer.getState;

function shuffled<T>(list: T[]): T[] {
  const a = [...list];
  for (let i = a.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1));
    [a[i], a[j]] = [a[j]!, a[i]!];
  }
  return a;
}

/** Tracks added by hand ("play next", "add to queue"): they stay put when the queue is rebuilt. */
const manual = new WeakSet<Track>();

const RECENT_PLAYED_LIMIT = 60;
const recentPlayedIds: number[] = [];

const REJECTED_MAX = 200;
const SESSION_REROLLED_MAX = 100;
const COMPLETED_MAX = 5;
const LIKED_SESSION_MAX = 5;
const ANCHOR_STALE_AFTER = 10;

/** Keeps `autoFrom` pointing at a valid queue index, or -1 when there are no autopilot tracks left. */
const clampAutoFrom = (autoFrom: number, len: number) => (autoFrom >= 0 && autoFrom < len ? autoFrom : -1);

/** Session signals driving multi-seed autopilot: anchor, completed and liked tracks, skips, boosts, and rerolls. */
let anchorTrack: Track | null = null;
let tracksPlayedSinceStart = 0;
const completedTracks: Track[] = [];
const likedSessionTracks: Track[] = [];
const skippedArtists = new Map<string, number>();
const boostedArtists = new Map<string, number>();
const sessionRerolledIds = new Set<number>();
const localSeedCache = new Map<number, Track | null>();

function resetSessionSignals(anchor: Track | null) {
  anchorTrack = anchor;
  tracksPlayedSinceStart = 0;
  completedTracks.length = 0;
  likedSessionTracks.length = 0;
  skippedArtists.clear();
  boostedArtists.clear();
  sessionRerolledIds.clear();
}

function recordCompleted(track: Track | null, natural: boolean) {
  if (!track || isLocalTrack(track.id)) return;
  const pos = currentPlaybackPosition();
  const dur = get().duration || track.durationMs / 1000;
  const qualified = natural || pos >= 45 || (dur > 0 && pos / dur >= 0.6);
  if (!qualified) return;
  const idx = completedTracks.findIndex((t) => t.id === track.id);
  if (idx >= 0) completedTracks.splice(idx, 1);
  completedTracks.push(track);
  if (completedTracks.length > COMPLETED_MAX) completedTracks.shift();
}

/** Rejected track IDs still within their 14-day TTL, unioned with tracks discarded by refresh in this session. */
function activeRejectedIds(): Set<number> {
  const cutoff = Date.now() - AUTOPILOT_REJECTED_TTL_MS;
  const ids = new Set<number>(sessionRerolledIds);
  for (const entry of useSettings.getState().autopilotRejected) {
    if (entry.at >= cutoff) ids.add(entry.id);
  }
  return ids;
}

/** Persists a rejected track ID for TTL-decayed avoidance and penalizes its primary artist for this session. */
function recordRejectedTrack(track: Track, artistWeight: number) {
  if (isLocalTrack(track.id)) return;
  const now = Date.now();
  const cutoff = now - AUTOPILOT_REJECTED_TTL_MS;
  const { autopilotRejected, save } = useSettings.getState();
  const next = [{ id: track.id, at: now }, ...autopilotRejected.filter((e) => e.id !== track.id && e.at >= cutoff)].slice(0, REJECTED_MAX);
  save({ autopilotRejected: next });
  const key = primaryArtistKey(track);
  if (key && artistWeight > 0) skippedArtists.set(key, (skippedArtists.get(key) ?? 0) + artistWeight);
}

function rememberRerolled(tracks: Track[]) {
  for (const t of tracks) {
    if (isLocalTrack(t.id)) continue;
    sessionRerolledIds.delete(t.id);
    sessionRerolledIds.add(t.id);
    if (sessionRerolledIds.size > SESSION_REROLLED_MAX) {
      const oldest = sessionRerolledIds.values().next().value;
      if (oldest !== undefined) sessionRerolledIds.delete(oldest);
    }
  }
}

async function resolveLocalSeed(track: Track): Promise<Track | null> {
  if (localSeedCache.has(track.id)) return localSeedCache.get(track.id) ?? null;
  const query = `${track.artist} ${track.title}`.trim();
  if (!query) {
    localSeedCache.set(track.id, null);
    return null;
  }
  try {
    const page = (await call("data:search", query, "tracks", null)) as Page<Track>;
    const found = page.items.find((t) => !isLocalTrack(t.id) && playable(t)) ?? null;
    localSeedCache.set(track.id, found);
    return found;
  } catch {
    return null;
  }
}

function remember(track: Track) {
  const idx = recentPlayedIds.indexOf(track.id);
  if (idx >= 0) recentPlayedIds.splice(idx, 1);
  recentPlayedIds.push(track.id);
  if (recentPlayedIds.length > RECENT_PLAYED_LIMIT) recentPlayedIds.shift();
  const { history, save } = useSettings.getState();
  save({ history: [track, ...history.filter((t) => t.id !== track.id)].slice(0, HISTORY_LIMIT) });
  void call("history:recordTrack", track).catch(() => undefined);
}

/**
 * A listening room (state/room.ts) takes the controls while this app is in one: the buttons, keys and track menus
 * send their wish to the room, and the room plays it back here through `roomPlayer`. Meanwhile the queue doesn't grow
 * by itself (no autopilot, no crossfade) and a track's end waits for the room's next one.
 */
export interface Remote {
  /** a list started at `index` (or, shuffled, in a random order) */
  playFrom(tracks: Track[], index: number, source: QueueSource, shuffle?: boolean): void;
  toggle(): void;
  play(): void;
  pause(): void;
  next(): void;
  prev(): void;
  seek(seconds: number): void;
  playNext(track: Track): void;
  addToQueue(track: Track): void;
  /** the sleep timer ran out: this app leaves the room (the others play on) */
  sleep(): void;
}
let remote: Remote | null = null;
export const inRoom = () => !!remote;

/** The sleep timer's end: pause, or in a room, leave it rather than pause everyone. */
export function fallAsleep() {
  if (remote) remote.sleep();
  else engine.pause();
}

/** the sleep timer's "stop at the end of this track": no crossfade, no next track */
let stopAtEnd = false;
let onStopAtEnd: (() => void) | null = null;
export function stopAfterTrack(on: boolean, done?: () => void) {
  stopAtEnd = on;
  onStopAtEnd = on ? (done ?? null) : null;
}

/**
 * The own-lyrics editor is open (typing the words, tapping their times): the track doesn't give way to the next one
 * at its end (no crossfade, no next track); it stops there, so the editor and what's in it stay. Released by the call
 * this returns.
 */
let holds = 0;
export function holdTrack(): () => void {
  holds++;
  let released = false;
  return () => {
    if (!released) holds = Math.max(0, holds - 1);
    released = true;
  };
}

/** bumped on every start: a substitute found late for a track that is no longer current is not played */
let starts = 0;
/** false while resolving a substitute before engine.load() replaces the previous track's audio element */
let trackLoadedInEngine = false;
const currentPlaybackPosition = () => (trackLoadedInEngine ? engine.currentTime() : usePosition.getState().position);

function start(index: number, opts: { autoplay?: boolean; startAt?: number } = {}) {
  const track = get().queue[index];
  if (!track) return;
  const gen = ++starts;
  trackLoadedInEngine = false;
  const autoplay = opts.autoplay ?? true;
  const sameAsAnchor = tracksPlayedSinceStart === 0 && track === anchorTrack;
  if (autoplay && !remote && opts.startAt === undefined && !sameAsAnchor && index !== get().index) tracksPlayedSinceStart++;
  set({ index, error: null, duration: track.durationMs / 1000 });
  usePosition.setState({ position: opts.startAt ?? 0 });
  if (autoplay) remember(track);
  void topUp();
  if (!needsSub(track)) {
    trackLoadedInEngine = true;
    void engine.load(track, { autoplay, startAt: opts.startAt });
    prefetchNextSub();
    return;
  }
  // a protected track: play another upload of it; a preview plays as is if there is none; otherwise skip
  set({ status: "loading" });
  void resolveSub(track).then((alt) => {
    if (gen !== starts) return;
    if (alt) {
      set({ duration: alt.durationMs / 1000 });
      trackLoadedInEngine = true;
      void engine.load(track, { autoplay, startAt: opts.startAt, streamId: alt.id });
    } else if (track.playability === "preview") {
      trackLoadedInEngine = true;
      void engine.load(track, { autoplay, startAt: opts.startAt });
    } else {
      set({ status: "error", error: "unavailable" });
      // not a silent skip: it plays on SoundCloud itself
      useUi.getState().noteSkipped(track);
      window.clearTimeout(skipTimer);
      // in a room: quiet here until the room's next track
      if (!remote) skipTimer = window.setTimeout(() => void advance(true), 600);
      return;
    }
    prefetchNextSub();
  });
}

// ---- whole lists --------------------------------------------------------------------------------------------------

const sourceKey = (s: QueueSource) => JSON.stringify({ ...s, cursor: null });
const idCache = new Map<string, { at: number; ids: number[] }>();
const ID_TTL = 10 * 60_000;

/** Every track id of the list a queue came from (all likes, the whole playlist), cached for a few minutes. */
async function sourceIds(source: QueueSource): Promise<number[]> {
  if (source.kind === "static") return [];
  const key = sourceKey(source);
  const hit = idCache.get(key);
  if (hit && Date.now() - hit.at < ID_TTL) return hit.ids;
  const ids = await call("data:sourceIds", source);
  idCache.set(key, { at: Date.now(), ids });
  return ids;
}
const cachedSourceIds = (source: QueueSource) => {
  const hit = idCache.get(sourceKey(source));
  return hit && Date.now() - hit.at < ID_TTL ? hit.ids : null;
};

/** bumped whenever the queue is rebuilt: a whole-list shuffle that arrives late for an older queue is dropped */
let rebuild = 0;

/**
 * A true shuffle: the rest of the WHOLE list (not just the loaded page) in one uniform random order. What has been
 * played stays, tracks added by hand stay next, everything else is replaced by the shuffled remainder.
 */
async function shuffleWholeList() {
  const gen = ++rebuild;
  const { source } = get();
  let ids: number[];
  try {
    ids = await sourceIds(source);
  } catch {
    return; // keep the shuffle of the loaded tracks
  }
  const now = get();
  if (gen !== rebuild || !now.shuffle || !ids.length) return;
  const played = new Set(now.queue.slice(0, now.index + 1).map((t) => t.id));
  const keep = now.queue.slice(now.index + 1).filter((t) => manual.has(t));
  engine.clearPrefetch();
  set({ queue: [...now.queue.slice(0, now.index + 1), ...keep], pending: shuffled(ids.filter((id) => !played.has(id))), autoFrom: -1 });
  await topUp(true);
}

// ---- keeping the queue filled -------------------------------------------------------------------------------------

let activeTopUp: Promise<void> | null = null;

async function fetchPage(source: QueueSource): Promise<Page<Track> | null> {
  switch (source.kind) {
    case "likes":
      if (!source.cursor) return null;
      return source.userId === "me" ? call("data:likes", source.cursor) : call("data:userLikes", source.userId, source.cursor);
    case "userTracks":
      return source.cursor ? call("data:userTracks", source.userId, source.cursor) : null;
    case "playlist":
      return source.cursor ? call("data:playlistTracks", source.playlistId, source.cursor) : null;
    case "search":
      return source.cursor ? ((await call("data:search", source.query, "tracks", source.cursor)) as Page<Track>) : null;
    case "feed":
      return source.cursor ? call("data:feed", source.cursor) : null;
    default:
      return null;
  }
}

const append = (tracks: Track[]) => {
  const fresh = tracks.filter(playable);
  if (fresh.length) set({ queue: [...get().queue, ...fresh] });
  return fresh.length;
};

/**
 * Keeps a few tracks queued ahead. In order: the next ids from `pending`; else the next page of the list (in list
 * order); else the list is really over: repeat "all" starts it again (a fresh shuffle when shuffled), and with
 * repeat off the autopilot continues with similar tracks. The autopilot never steps in while any of the list is left.
 */
async function topUp(force = false) {
  if (remote) return;
  while (activeTopUp) {
    await activeTopUp;
    if (remote) return;
  }
  if (!force && get().queue.length - get().index > AHEAD) return;
  const run = (async () => {
    const gen = rebuild;
    try {
      for (let guard = 0; guard < 6 && get().queue.length - get().index <= AHEAD; guard++) {
        const s = get();
        if (s.pending.length) {
          const take = s.pending.slice(0, FILL);
          const tracks = await call("data:tracks", take);
          if (gen !== rebuild) return;
          const now = get();
          set({ pending: now.pending.slice(take.length) });
          const ordered = now.shuffle ? spaceBatch(tracks, now.queue.slice(-4).map(artistKey), artistKey) : tracks;
          append(ordered);
          continue;
        }
        if (s.source.kind !== "static" && s.source.cursor) {
          const page = await fetchPage(s.source);
          if (gen !== rebuild) return;
          if (!page) break;
          const have = new Set(get().queue.map((t) => t.id));
          set({ source: { ...s.source, cursor: page.next } });
          append(page.items.filter((t) => !have.has(t.id)));
          continue;
        }
        // the list is over
        if (s.repeat === "all") {
          if (s.shuffle && s.source.kind !== "static") {
            const ids = await sourceIds(s.source);
            if (gen !== rebuild) return;
            const current = s.queue[s.index]?.id;
            set({ pending: shuffled(ids.filter((id) => id !== current)) });
            continue;
          }
          break; // in order: advance() wraps around to the first track
        }
        if (!useSettings.getState().prefs.autopilot) break;
        const cur = s.queue[s.index] ?? null;
        const hasScSignal =
          (!!anchorTrack && !isLocalTrack(anchorTrack.id)) ||
          likedSessionTracks.some((t) => !isLocalTrack(t.id)) ||
          completedTracks.some((t) => !isLocalTrack(t.id));
        let fallbackSeedTrack: Track | null = cur && !isLocalTrack(cur.id) ? cur : null;
        if (!fallbackSeedTrack && cur && isLocalTrack(cur.id) && !hasScSignal) {
          fallbackSeedTrack = await resolveLocalSeed(cur);
          if (gen !== rebuild) return;
        }
        const seeds = pickWeightedAutopilotSeeds({
          anchorId: anchorTrack && !isLocalTrack(anchorTrack.id) ? anchorTrack.id : null,
          anchorStale: tracksPlayedSinceStart >= ANCHOR_STALE_AFTER,
          likedSessionIds: likedSessionTracks.map((t) => t.id).filter((id) => !isLocalTrack(id)),
          completedIds: completedTracks.map((t) => t.id).filter((id) => !isLocalTrack(id)),
          fallbackId: fallbackSeedTrack && !isLocalTrack(fallbackSeedTrack.id) ? fallbackSeedTrack.id : null,
        });
        if (!seeds.length) break;
        const trackById = new Map<number, Track>();
        if (anchorTrack && !isLocalTrack(anchorTrack.id)) trackById.set(anchorTrack.id, anchorTrack);
        for (const t of likedSessionTracks) if (!isLocalTrack(t.id)) trackById.set(t.id, t);
        for (const t of completedTracks) if (!isLocalTrack(t.id)) trackById.set(t.id, t);
        if (fallbackSeedTrack && !isLocalTrack(fallbackSeedTrack.id)) trackById.set(fallbackSeedTrack.id, fallbackSeedTrack);
        const settled = await Promise.allSettled(seeds.map((seed) => call("data:related", seed.id)));
        if (gen !== rebuild) return;
        const seedLists: Track[][] = [];
        const seedWeights: number[] = [];
        const seedTracks: Track[] = [];
        for (let i = 0; i < settled.length; i++) {
          const res = settled[i]!;
          if (res.status !== "fulfilled") continue;
          const list = res.value.filter(playable);
          const seedTrack = trackById.get(seeds[i]!.id);
          if (!list.length || !seedTrack) continue;
          seedLists.push(list);
          seedWeights.push(seeds[i]!.weight);
          seedTracks.push(seedTrack);
        }
        if (!seedLists.length) break;
        const settingsState = useSettings.getState();
        const recentHistory = settingsState.history.slice(0, 200);
        const qNow = get().queue;
        const tail = qNow.slice(-200);
        const recentIds = new Set<number>([...tail.map((t) => t.id), ...recentPlayedIds, ...recentHistory.map((t) => t.id)]);
        const recentTitleKeys = new Set<string>(
          [...tail, ...recentHistory].map((t) => normalizeTrackKey(t.artist, t.title)).filter(Boolean),
        );
        const tailArtists = qNow.slice(-4).map(primaryArtistKey);
        const familiarArtists = new Set(recentHistory.map(primaryArtistKey).filter(Boolean));
        const anchorForRules = anchorTrack ?? cur;
        const picks = rankAutopilotCandidates(seedLists, {
          recentIds,
          recentTitleKeys,
          tailArtists,
          skippedArtists,
          boostedArtists,
          keyOf: primaryArtistKey,
          seedWeights,
          seedTracks,
          likedIds: useLikes.getState().ids,
          familiarArtists,
          rejectedIds: activeRejectedIds(),
          mode: settingsState.prefs.autopilotMode,
          anchorDurationMs: anchorForRules?.durationMs,
          anchorAltered: anchorForRules ? isAlteredVersion(anchorForRules.title) : false,
          preferFullPlayable: true,
          maxPerArtist: 1,
        });
        const from = get().queue.length;
        if (!append(picks)) break;
        if (get().autoFrom < 0) set({ autoFrom: from });
      }
    } catch {
      /* can't grow right now: the queue just ends here */
    }
  })();
  activeTopUp = run;
  try {
    await run;
  } finally {
    if (activeTopUp === run) activeTopUp = null;
  }
}

/** Next playable index after `from` (wrapping when allowed), or -1. */
function nextIndex(from: number, wrap: boolean) {
  const { queue } = get();
  for (let i = from + 1; i < queue.length; i++) if (playable(queue[i])) return i;
  if (wrap) for (let i = 0; i <= from && i < queue.length; i++) if (playable(queue[i])) return i;
  return -1;
}

// ---- engine → store -----------------------------------------------------------------------------------------------

let skipTimer = 0;

engine.bindEngine({
  loading: () => set({ status: "loading" }),
  playing: () => set({ status: "playing", error: null }),
  paused: () => set({ status: get().status === "error" ? "error" : "paused" }),
  duration: (d) => set({ duration: d }),
  // nobody sees the time while the window is hidden: no DOM updates then (they kept the GPU process busy)
  time: (t) => {
    if (getActivity() !== "hidden") usePosition.setState({ position: t });
  },
  ended: () => {
    if (stopAtEnd) {
      // the sleep timer's "end of track"
      stopAtEnd = false;
      onStopAtEnd?.();
      if (remote) return remote.sleep();
      engine.seek(0);
      set({ status: "paused" });
      return;
    }
    // in a room the next track is the room's (it starts it for everyone when this one's time is up)
    if (remote) return;
    if (holds) {
      set({ status: "paused" });
      return;
    }
    if (get().repeat === "one") {
      engine.seek(0);
      engine.play();
      return;
    }
    recordCompleted(currentTrack(), true);
    void advance(true);
  },
  peekNext: () => {
    const { repeat, index, queue } = get();
    if (repeat === "one" || stopAtEnd || remote || holds) return null;
    const t = queue[nextIndex(index, repeat === "all")];
    if (!t) return null;
    if (!needsSub(t)) return { track: t, streamId: t.id };
    const alt = substituteFor(t);
    if (alt) return { track: t, streamId: alt.id };
    // not found yet: no crossfade into it (the normal change will search and wait)
    return t.playability === "preview" && useSubs.getState().byTrack[t.id]?.state === "none" ? { track: t, streamId: t.id } : null;
  },
  // SoundCloud sent a 30 s preview for a track its list entry called full (the subscription or region changed since
  // the list was read, or it came from history): from now on it's a preview, and another upload is looked for
  snippet: (track) => {
    track.playability = "preview";
    if (!needsSub(track)) return;
    void resolveSub(track).then((alt) => {
      if (!alt || currentTrack() !== track || engine.activeStreamId() !== track.id) return;
      set({ duration: alt.durationMs / 1000 });
      void engine.load(track, { autoplay: get().status !== "paused", streamId: alt.id });
    });
  },
  advanced: (track) => {
    const { queue, index } = get();
    let at = queue.indexOf(track, index + 1);
    if (at < 0) at = queue.findIndex((t, i) => i > index && t.id === track.id);
    // with "repeat all" the cross-fade from the last track goes into the first one: the queue starts over
    if (at < 0) at = queue.indexOf(track);
    if (at < 0) at = queue.findIndex((t) => t.id === track.id);
    if (at < 0) return;
    recordCompleted(queue[index] ?? null, true);
    tracksPlayedSinceStart++;
    starts++;
    trackLoadedInEngine = true;
    const alt = needsSub(track) ? substituteFor(track) : null;
    set({ index: at, error: null, duration: (alt ?? track).durationMs / 1000 });
    usePosition.setState({ position: 0 });
    remember(track);
    void topUp();
    prefetchNextSub();
  },
  error: (code) => {
    set({ status: "error", error: code });
    // a track SoundCloud won't stream to us (DRM, region): skip it; network trouble waits for "retry" (in a room it
    // just stays quiet here until the room's next track)
    if (!remote && (code === "unavailable" || code === "not_found")) {
      window.clearTimeout(skipTimer);
      skipTimer = window.setTimeout(() => void advance(true), 1200);
    }
  },
});

subscribeActivity(() => {
  if (getActivity() !== "hidden" && trackLoadedInEngine) usePosition.setState({ position: engine.currentTime() });
});

async function advance(auto: boolean) {
  await topUp(true);
  const { index, repeat } = get();
  const next = nextIndex(index, repeat === "all" || !auto);
  if (next >= 0) start(next);
  else {
    engine.pause();
    engine.seek(0);
    set({ status: "paused" });
  }
}

// ---- actions ------------------------------------------------------------------------------------------------------

export const player = {
  /** Play `tracks` from `index`; `source` lets the queue keep loading (or shuffle) the whole list it came from. */
  playFrom(tracks: Track[], index: number, source: QueueSource, opts?: { autoFrom?: number }) {
    const target = tracks[index];
    if (!target) return;
    if (remote) return remote.playFrom(tracks, index, source);
    rebuild++;
    engine.clearPrefetch();
    resetSessionSignals(target);
    if (get().shuffle) {
      const rest = balancedShuffle(
        tracks.filter((t, i) => i !== index && playable(t)),
        { keyOf: artistKey, idOf: (t) => t.id, recentIds: new Set(recentPlayedIds) },
      );
      set({ queue: [target, ...rest], original: [...tracks], pending: [], source, autoFrom: -1 });
      start(0);
      void shuffleWholeList();
    } else {
      const requestedAutoFrom = opts?.autoFrom ?? -1;
      set({ queue: [...tracks], original: null, pending: [], source, autoFrom: clampAutoFrom(requestedAutoFrom, tracks.length) });
      start(index);
    }
  },
  /** The Shuffle button of a list: shuffle on, a random first track from the whole list when it's known. */
  async shuffleFrom(tracks: Track[], source: QueueSource) {
    // in a room: the whole list in a random order
    if (remote) return remote.playFrom(tracks, 0, source, true);
    const gen = ++rebuild;
    set({ shuffle: true });
    let first = balancedShuffle(tracks.filter(playable), {
      keyOf: artistKey,
      idOf: (t) => t.id,
      recentIds: new Set(recentPlayedIds),
    })[0];
    try {
      // a whole-list pick when the ids come quickly (a playlist always does; huge likes may take longer)
      const ids = await Promise.race([sourceIds(source), new Promise<null>((r) => setTimeout(() => r(null), 1500))]);
      if (gen !== rebuild) return;
      if (ids?.length) {
        const picks = await call("data:tracks", shuffled(ids).slice(0, 5));
        const pick = picks.find(playable);
        if (pick) first = pick;
      }
    } catch {
      /* fall back to a loaded track */
    }
    if (!first || gen !== rebuild) return;
    const chosen = first;
    const index = tracks.findIndex((t) => t.id === chosen.id);
    player.playFrom(index >= 0 ? tracks : [chosen, ...tracks], index >= 0 ? index : 0, source);
  },
  jumpTo(index: number) {
    if (remote) return;
    if (playable(get().queue[index])) {
      recordCompleted(currentTrack(), false);
      start(index);
    }
  },
  toggle() {
    if (remote) return remote.toggle();
    const { status, index } = get();
    if (index < 0) return;
    if (status === "playing" || status === "loading") engine.pause();
    else if (status === "error") start(index);
    else engine.play();
  },
  play: () => (remote ? remote.play() : engine.play()),
  pause: () => (remote ? remote.pause() : engine.pause()),
  next() {
    if (remote) return remote.next();
    const { autoFrom, index } = get();
    const cur = currentTrack();
    const pos = currentPlaybackPosition();
    recordCompleted(cur, false);
    if (cur && autoFrom >= 0 && index >= autoFrom && pos < 25) {
      recordRejectedTrack(cur, 1);
    } else if (cur && pos < 15 && !isLocalTrack(cur.id)) {
      const key = primaryArtistKey(cur);
      if (key) skippedArtists.set(key, (skippedArtists.get(key) ?? 0) + 0.5);
    }
    void advance(false);
  },
  /** Back to the start if more than 3 s in, otherwise the previous playable track. */
  prev() {
    if (remote) return remote.prev();
    const { index, queue } = get();
    if (currentPlaybackPosition() > 3) {
      engine.seek(0);
      return;
    }
    for (let i = index - 1; i >= 0; i--) {
      if (playable(queue[i])) {
        recordCompleted(currentTrack(), false);
        return start(i);
      }
    }
    engine.seek(0);
  },
  seek(seconds: number) {
    if (remote) return remote.seek(seconds);
    engine.seek(seconds);
    usePosition.setState({ position: seconds });
  },
  seekBy(delta: number) {
    player.seek(Math.min(get().duration, Math.max(0, currentPlaybackPosition() + delta)));
  },
  setVolume(volume: number) {
    const v = Math.max(0, Math.min(1, volume));
    set({ volume: v, muted: v === 0 ? get().muted : false });
    engine.setVolume(v, get().muted);
    saveVolume();
  },
  toggleMute() {
    set({ muted: !get().muted });
    engine.setVolume(get().volume, get().muted);
    saveVolume();
  },
  setMuted(muted: boolean) {
    if (get().muted === muted) return;
    set({ muted });
    engine.setVolume(get().volume, muted);
    saveVolume();
  },
  /**
   * Shuffle on: the loaded tracks are shuffled at once (no pause in the music), then the whole list is fetched and
   * the rest of the queue becomes a uniform shuffle of all of it. Off: back to list order, right after the track
   * that is playing.
   */
  toggleShuffle() {
    // the room's order is the host's
    if (remote) return;
    const s = get();
    const current = s.queue[s.index];
    const played = s.queue.slice(0, s.index + 1);
    const upcoming = s.queue.slice(s.index + 1);
    const keep = upcoming.filter((t) => manual.has(t));
    rebuild++;
    engine.clearPrefetch();
    if (!s.shuffle) {
      const rest = balancedShuffle(
        upcoming.filter((t) => !manual.has(t)),
        { keyOf: artistKey, idOf: (t) => t.id, recentIds: new Set(recentPlayedIds) },
      );
      set({ shuffle: true, original: s.original ?? s.queue.filter((t) => !manual.has(t)), queue: [...played, ...keep, ...rest], pending: shuffled(s.pending), autoFrom: -1 });
      void shuffleWholeList();
      return;
    }
    const ids = cachedSourceIds(s.source);
    const at = current && ids ? ids.indexOf(current.id) : -1;
    if (ids && at >= 0) {
      // the list order after the current track, filled as it plays (the cursor isn't needed any more)
      set({ shuffle: false, original: null, queue: [...played, ...keep], pending: ids.slice(at + 1), source: { ...s.source, cursor: null } as QueueSource, autoFrom: -1 });
    } else {
      const list = s.original ?? [];
      const pos = current ? list.findIndex((t) => t.id === current.id) : -1;
      set({ shuffle: false, original: null, queue: [...played, ...keep, ...(pos >= 0 ? list.slice(pos + 1) : [])], pending: [], autoFrom: -1 });
    }
    void topUp(true);
  },
  cycleRepeat() {
    if (remote) return;
    const order: RepeatMode[] = ["off", "all", "one"];
    engine.clearPrefetch();
    set({ repeat: order[(order.indexOf(get().repeat) + 1) % order.length] });
  },
  setRepeat(repeat: RepeatMode) {
    if (remote || get().repeat === repeat) return;
    engine.clearPrefetch();
    set({ repeat });
  },
  /** Replaces the queue and playback options from a Connect transfer without re-shuffling the incoming order. */
  applyTransfer(queue: Track[], index: number, opts: { position: number; playing: boolean; volume: number; muted: boolean; shuffle: boolean; repeat: RepeatMode }) {
    if (remote) return;
    const v = Math.max(0, Math.min(1, opts.volume));
    set({ volume: v, muted: opts.muted, shuffle: opts.shuffle, repeat: opts.repeat });
    engine.setVolume(v, opts.muted);
    saveVolume();
    if (!queue.length || index < 0 || index >= queue.length) {
      engine.pause();
      return;
    }
    rebuild++;
    engine.clearPrefetch();
    resetSessionSignals(queue[index] ?? null);
    set({ queue: [...queue], original: null, pending: [], source: { kind: "static" }, autoFrom: -1 });
    start(index, { autoplay: opts.playing, startAt: Math.max(0, opts.position) });
  },
  playNext(track: Track) {
    if (remote) return remote.playNext(track);
    const { queue, index, autoFrom } = get();
    if (index < 0) return player.playFrom([track], 0, { kind: "static" });
    const item = { ...track };
    manual.add(item);
    const q = [...queue];
    // after the current track and any tracks already added by hand
    let at = index + 1;
    while (at < q.length && manual.has(q[at]!)) at++;
    q.splice(at, 0, item);
    if (at === index + 1) engine.clearPrefetch();
    let nextAutoFrom = autoFrom;
    if (autoFrom >= 0 && autoFrom <= index) nextAutoFrom = at + 1;
    else if (autoFrom >= at) nextAutoFrom = autoFrom + 1;
    set({ queue: q, autoFrom: clampAutoFrom(nextAutoFrom, q.length) });
  },
  addToQueue(track: Track) {
    if (remote) return remote.addToQueue(track);
    const { queue, index, autoFrom } = get();
    if (index < 0) return player.playFrom([track], 0, { kind: "static" });
    const item = { ...track };
    manual.add(item);
    // before the autopilot's upcoming suggestions, if there are any (never before the current track)
    const q = [...queue];
    let at: number;
    let nextAutoFrom: number;
    if (autoFrom >= 0 && autoFrom <= index) {
      at = index + 1;
      while (at < q.length && manual.has(q[at]!)) at++;
      nextAutoFrom = at + 1;
    } else if (autoFrom > index && autoFrom <= q.length) {
      at = autoFrom;
      nextAutoFrom = autoFrom + 1;
    } else {
      at = q.length;
      nextAutoFrom = -1;
    }
    q.splice(at, 0, item);
    if (at === index + 1) engine.clearPrefetch();
    set({ queue: q, autoFrom: clampAutoFrom(nextAutoFrom, q.length) });
  },
  removeAt(i: number) {
    const { queue, index, autoFrom } = get();
    if (remote || i === index || i < 0 || i >= queue.length) return;
    if (autoFrom >= 0 && i >= autoFrom && queue[i]) recordRejectedTrack(queue[i]!, 1);
    if (i === index + 1) engine.clearPrefetch();
    const nextQueue = queue.filter((_, k) => k !== i);
    const nextAutoFrom = autoFrom > i ? autoFrom - 1 : autoFrom;
    set({ queue: nextQueue, index: i < index ? index - 1 : index, autoFrom: clampAutoFrom(nextAutoFrom, nextQueue.length) });
  },
  /** Explicitly dislike an autopilot suggestion: reject it strongly and either skip or remove it from the queue. */
  dislikeAutopilotTrack(queueIndex: number) {
    if (remote) return;
    const { queue, index, autoFrom } = get();
    if (queueIndex < 0 || queueIndex >= queue.length) return;
    recordRejectedTrack(queue[queueIndex]!, 2);
    if (queueIndex === index) {
      void advance(false);
      return;
    }
    if (queueIndex === index + 1) engine.clearPrefetch();
    const nextQueue = queue.filter((_, k) => k !== queueIndex);
    const nextIndexVal = queueIndex < index ? index - 1 : index;
    const nextAutoFrom = clampAutoFrom(autoFrom > queueIndex ? autoFrom - 1 : autoFrom, nextQueue.length);
    set({ queue: nextQueue, index: nextIndexVal, autoFrom: nextAutoFrom });
    if (nextQueue.length - nextIndexVal <= AHEAD) void topUp();
  },
  /** Discards upcoming autopilot tracks for this session and fetches a fresh batch with the current mode and signals. */
  async refreshAutopilot(): Promise<void> {
    if (remote || !useSettings.getState().prefs.autopilot || get().index < 0) return;
    const { queue, index, autoFrom } = get();
    const cut = autoFrom >= 0 ? Math.max(index + 1, autoFrom) : queue.length;
    rememberRerolled(queue.slice(cut));
    rebuild++;
    if (cut === index + 1) engine.clearPrefetch();
    set({ queue: queue.slice(0, cut), autoFrom: -1 });
    await topUp(true);
  },
  /** Drag in the queue panel: move upcoming item `from` to `to` (queue indexes). */
  move(from: number, to: number) {
    const { queue, index, autoFrom } = get();
    if (remote || from === to || from === index || to <= index || from < 0 || from >= queue.length || to >= queue.length) return;
    const q = [...queue];
    const [item] = q.splice(from, 1);
    q.splice(to, 0, item!);
    let nextAutoFrom = autoFrom;
    if (autoFrom >= 0) {
      if (from < autoFrom && to >= autoFrom) nextAutoFrom = autoFrom - 1;
      else if (from >= autoFrom && to < autoFrom) nextAutoFrom = autoFrom + 1;
    }
    if (from === index + 1 || to === index + 1) engine.clearPrefetch();
    set({ queue: q, autoFrom: clampAutoFrom(nextAutoFrom, q.length) });
  },
  clearUpcoming() {
    if (remote) return;
    rebuild++;
    engine.clearPrefetch();
    const { queue, index } = get();
    set({ queue: queue.slice(0, index + 1), pending: [], source: { kind: "static" }, autoFrom: -1 });
  },
  restoreUpcoming(upcoming: Track[], pending: number[], source: QueueSource, autoFrom: number) {
    if (remote || (!upcoming.length && !pending.length)) return;
    const { queue, index } = get();
    if (index < 0) return;
    rebuild++;
    engine.clearPrefetch();
    const nextQueue = [...queue.slice(0, index + 1), ...upcoming];
    set({ queue: nextQueue, pending: [...pending], source, autoFrom: clampAutoFrom(autoFrom, nextQueue.length) });
  },
  retry() {
    const { index } = get();
    if (index >= 0) start(index, { startAt: usePosition.getState().position });
  },
  /** "Wrong version?": the next found upload for the current protected track, from the start. */
  /**
   * The next found upload of a substituted track (the current one when none is given). At the end of the list the
   * search runs once more, deeper; null when there is no other upload. The current track restarts with the new one.
   */
  async tryAnotherVersion(track?: Track): Promise<{ upload: Track; at: number; of: number } | null> {
    const t = track ?? currentTrack();
    let s = t ? useSubs.getState().byTrack[t.id] : undefined;
    if (!t || !s || s.state !== "found") return null;
    if (s.pick + 1 >= s.candidates.length && !s.deep) {
      const more = await call("data:alternatives", t.id, true).catch(() => [] as Track[]);
      const now = useSubs.getState().byTrack[t.id];
      if (!now || now.state !== "found") return null;
      const fresh = more.filter((c) => !isHidden(c) && !now.candidates.some((x) => x.id === c.id));
      s = { ...now, candidates: [...now.candidates, ...fresh], deep: true };
      setSub(t.id, s);
    }
    if (s.candidates.length < 2) return null;
    const pick = (s.pick + 1) % s.candidates.length;
    setSub(t.id, { ...s, pick });
    const { queue, index } = get();
    if (queue[index]?.id === t.id) start(index);
    return { upload: s.candidates[pick]!, at: pick + 1, of: s.candidates.length };
  },
  /** Substitute this track or not (the menu); the current track restarts with the new choice. */
  setSubstitute(track: Track, on: boolean) {
    const { prefs, setPref } = useSettings.getState();
    setPref("noSubstitute", on ? prefs.noSubstitute.filter((id) => id !== track.id) : [...prefs.noSubstitute.filter((id) => id !== track.id), track.id]);
    const { queue, index } = get();
    if (queue[index]?.id === track.id) start(index);
  },
};

// ---- a listening room drives the player ---------------------------------------------------------------------------

type Saved = Pick<PlayerStore, "queue" | "index" | "source" | "original" | "pending" | "autoFrom" | "shuffle" | "repeat"> & { position: number };
let beforeRoom: Saved | null = null;

/** What state/room.ts plays with while the app is in a room (the actions above go to the room instead). */
export const roomPlayer = {
  /** In a room from now on: what played before is kept, to come back to after. */
  enter(r: Remote) {
    if (!remote) {
      const s = get();
      beforeRoom = { queue: s.queue, index: s.index, source: s.source, original: s.original, pending: s.pending, autoFrom: s.autoFrom, shuffle: s.shuffle, repeat: s.repeat, position: engine.currentTime() };
    }
    remote = r;
  },
  /** Out of the room: back to what played before (paused where it was). */
  leave() {
    if (!remote) return;
    remote = null;
    engine.setRate(1);
    const b = beforeRoom;
    beforeRoom = null;
    rebuild++;
    engine.pause();
    if (!b || b.index < 0) {
      resetSessionSignals(null);
      set({ queue: [], index: -1, original: null, pending: [], source: { kind: "static" }, autoFrom: -1, status: "idle" });
      engine.stop();
      return;
    }
    resetSessionSignals(b.queue[b.index] ?? null);
    set({ queue: b.queue, index: b.index, source: b.source, original: b.original, pending: b.pending, autoFrom: b.autoFrom, shuffle: b.shuffle, repeat: b.repeat });
    start(b.index, { autoplay: false, startAt: b.position });
  },
  /** The room's track, from `at` seconds, playing or waiting. */
  load(track: Track, at: number, playing: boolean) {
    rebuild++;
    resetSessionSignals(null);
    set({ queue: [track], index: -1, original: null, pending: [], source: { kind: "static" }, autoFrom: -1 });
    start(0, { autoplay: playing, startAt: at });
  },
  play: () => engine.play(),
  pause: () => engine.pause(),
  seek(seconds: number) {
    engine.seek(seconds);
    usePosition.setState({ position: seconds });
  },
  /** a touch faster or slower for a few seconds, to meet the room without a jump */
  setRate: (rate: number) => engine.setRate(rate),
  /** where this app is in the track, seconds */
  time: () => engine.currentTime(),
};

// ---- persistence (phase 2 restores this on start) -----------------------------------------------------------------

export function snapshot(): PlayerSnapshot | null {
  const s = get();
  if (s.index < 0) return null;
  return {
    queue: s.queue,
    original: s.original,
    index: s.index,
    source: s.source,
    position: engine.currentTime(),
    volume: s.volume,
    muted: s.muted,
    repeat: s.repeat,
  };
}

/** Volume and mute are remembered between runs (settings.json); written once the slider settles. */
let volumeTimer = 0;
function saveVolume() {
  window.clearTimeout(volumeTimer);
  volumeTimer = window.setTimeout(() => {
    const { volume, muted } = get();
    useSettings.getState().save({ volume, muted });
  }, 300);
}

/** At start: the remembered volume. */
export function initVolume() {
  const { volume, muted } = useSettings.getState();
  set({ volume: Math.max(0, Math.min(1, volume)), muted });
  engine.setVolume(get().volume, get().muted);
}

// ---- reactive autopilot subscriptions ------------------------------------------------------------------------------

let prevLikedIds = useLikes.getState().ids;
let prevLikesReady = useLikes.getState().ready;
useLikes.subscribe((s) => {
  const wasReady = prevLikesReady;
  const before = prevLikedIds;
  prevLikedIds = s.ids;
  prevLikesReady = s.ready;
  // Ignore the initial load of existing likes so only in-session ♥ clicks boost autopilot.
  if (!wasReady || !s.ready || s.ids === before || remote) return;
  const { queue, index } = get();
  if (index < 0 && !queue.length) return;
  for (const id of before) {
    if (s.ids.has(id)) continue;
    const idx = likedSessionTracks.findIndex((t) => t.id === id);
    if (idx < 0) continue;
    const [removed] = likedSessionTracks.splice(idx, 1);
    if (removed) {
      const key = primaryArtistKey(removed);
      const count = (boostedArtists.get(key) ?? 0) - 1;
      if (count > 0) boostedArtists.set(key, count);
      else boostedArtists.delete(key);
    }
  }
  for (const id of s.ids) {
    if (before.has(id) || isLocalTrack(id)) continue;
    const cur = queue[index];
    const match = cur?.id === id ? cur : queue.find((t) => t.id === id);
    if (!match) continue;
    const existingIdx = likedSessionTracks.findIndex((t) => t.id === match.id);
    if (existingIdx >= 0) likedSessionTracks.splice(existingIdx, 1);
    likedSessionTracks.push(match);
    if (likedSessionTracks.length > LIKED_SESSION_MAX) likedSessionTracks.shift();
    const key = primaryArtistKey(match);
    if (key) boostedArtists.set(key, (boostedArtists.get(key) ?? 0) + 1);
  }
});

let prevAutopilot = useSettings.getState().prefs.autopilot;
let prevMode = useSettings.getState().prefs.autopilotMode;
useSettings.subscribe((s) => {
  const { autopilot, autopilotMode } = s.prefs;
  const wasAutopilot = prevAutopilot;
  const wasMode = prevMode;
  prevAutopilot = autopilot;
  prevMode = autopilotMode;
  if (autopilot !== wasAutopilot) {
    if (autopilot) {
      if (!remote && get().index >= 0) void topUp();
    } else if (!remote) {
      rebuild++;
      const { queue, index, autoFrom } = get();
      if (autoFrom >= 0) {
        const cut = Math.max(index + 1, autoFrom);
        if (cut === index + 1) engine.clearPrefetch();
        set({ queue: queue.slice(0, cut), autoFrom: -1 });
      }
    }
    return;
  }
  if (autopilotMode !== wasMode && autopilot && !remote && get().autoFrom >= 0) {
    void player.refreshAutopilot();
  }
});

// dev only: inspect the queue from DevTools (window.__player.getState()) and drive it (window.__actions.playFrom(…))
if (import.meta.env.DEV) Object.assign(window, { __player: usePlayer, __actions: player });
