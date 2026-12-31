import { create } from "zustand";
import type { PlayerSnapshot, RepeatMode } from "@shared/ipc";
import { isAndroid, isTauri } from "@shared/platform";
import { isLocalTrack, type ErrorCode, type Page, type QueueSource, type Track } from "@shared/types";
import * as engine from "@/audio/engine";
import { getActivity, subscribeActivity } from "@/lib/activity";
import {
  AUTOPILOT_REJECTED_TTL_MS,
  SOFT_ARTIST_PENALTY_DURATION,
  applySoftArtistPenalty,
  classifyTrackGenreFamily,
  decaySoftArtistPenalties,
  isAlteredVersion,
  isArtistMatch,
  normalizeAutopilotTags,
  normalizeTrackKey,
  pickWeightedAutopilotSeeds,
  primaryArtistKey,
  rankAutopilotCandidates,
  rankAutopilotCandidatesDetailed,
  rankFallbackCandidatesDetailed,
  resolveStationUserId,
  revertSoftArtistPenalty,
} from "@/lib/autopilot";
import { getAutopilotScoringVersion, getAutopilotTelemetryEntries, recordAutopilotOutcome, recordAutopilotPick, setAutopilotScoringVersion, summarizeAutopilotTelemetry } from "@/lib/autopilot-telemetry";
import { tr } from "@/i18n";
import { isHidden } from "@/lib/hidden";
import { call } from "@/lib/sky";
import { artistKey, balancedShuffle, spaceBatch } from "@/lib/smart-shuffle";
import {
  applyUndoDislikeToQueue,
  clampAutoFrom,
  createTopUpController,
  planDislikeQueueTrack,
  recomputeStationPacingFromQueue,
  removeQueueTrackAt,
  type StationSessionSignals,
  type TopUpOutcome,
  type TopUpSource,
} from "@/lib/topup-controller";
import { createTransportDispatcher } from "@/lib/transport";
import { useLikes } from "./likes";
import { connectActions, notifySeek as notifyConnectSeek, useConnect } from "./connect";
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
  audioUnavailable: boolean;
  duration: number;
  volume: number;
  muted: boolean;
  repeat: RepeatMode;
}

const HISTORY_LIMIT = 300;
const FILL = 20; // tracks fetched from `pending` at a time
const AHEAD = 3; // keep at least this many tracks queued after the current one
const AHEAD_AUTO = 5; // earlier lookahead when in or approaching the autopilot zone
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
  audioUnavailable: false,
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

/** Returns whether `track` was inserted manually via "Play Next" or "Add to Queue". */
export const isManualQueueTrack = (track: Track): boolean => manual.has(track);

const RECENT_PLAYED_LIMIT = 60;
const recentPlayedIds: number[] = [];

const REJECTED_MAX = 200;
const SESSION_REROLLED_MAX = 100;
const SESSION_PROFILE_MAX = 10;
const PROFILE_SAMPLE_COUNT = 5;
const COMPLETED_MAX = 5;
const LIKED_SESSION_MAX = 5;
const ANCHOR_STALE_AFTER = 10;
const SEED_MULT_MIN = 0.2;
const SEED_MULT_MAX = 1.6;

interface TrackProvenance {
  seedIds: number[];
  genreFamily: string | null;
  tags: string[];
}

/** Session signals driving multi-seed autopilot: anchor, context profile, provenance weights, skips, boosts, and rerolls. */
let sessionToken = 0;
let anchorTrack: Track | null = null;
let tracksPlayedSinceStart = 0;
let consecutiveAutopilotFastSkips = 0;
const sessionProfile: Track[] = [];
const completedTracks: Track[] = [];
const autopilotCompletedTracks: Track[] = [];
const likedSessionTracks: Track[] = [];
const skippedArtists = new Map<string, number>();
const softPenalizedArtists = new Map<string, number>();
const dislikedTrackIds = new Set<number>();
const softDislikeSeqs = new Map<string, Map<number, number>>();
let nextSoftDislikeSeq = 0;
const boostedArtists = new Map<string, number>();
const sessionRerolledIds = new Set<number>();
const trackProvenance = new Map<number, TrackProvenance>();
const seedMultipliers = new Map<number, number>();
const penalizedGenreFamilies = new Map<string, number>();
const penalizedTags = new Map<string, number>();
const localSeedCache = new Map<number, Track | null>();

const stationSession: StationSessionSignals = {
  seed: null,
  artistKey: null,
  userId: null,
  artistName: null,
  catalogTracks: [],
  catalogCursor: null,
  catalogSearchCursor: null,
  catalogLoaded: false,
  catalogExhausted: false,
  catalogMode: "userTracks",
  seenCatalogCursors: [],
  autoCount: 0,
  primaryCount: 0,
  lastPickedWasGuest: false,
  lastGuestGlobalSlot: null,
};

/** Recomputes continuous station pacing counters from the live queue when a station is active. */
function syncStationPacingFromQueue() {
  const { queue, autoFrom, source } = get();
  if (source.kind !== "station" || !stationSession.artistKey) return;
  Object.assign(
    stationSession,
    recomputeStationPacingFromQueue(
      queue,
      autoFrom,
      queue.length,
      stationSession.artistKey,
      stationSession.userId,
      (t) => manual.has(t),
      isArtistMatch,
    ),
  );
}

function isStationPrimaryOrAnchor(track: Track | null): boolean {
  if (!track) return false;
  if (stationSession.seed && track.id === stationSession.seed.id) return true;
  return isArtistMatch(track, stationSession.artistKey, stationSession.userId);
}

function applySeedMultiplier(seedIds: readonly number[], factor: number) {
  for (const seedId of seedIds) {
    const prev = seedMultipliers.get(seedId) ?? 1;
    const next = Math.min(SEED_MULT_MAX, Math.max(SEED_MULT_MIN, prev * factor));
    seedMultipliers.set(seedId, next);
  }
}

function penalizeAutopilotFeatures(track: Track, genreWeight: number, tagWeight: number) {
  const prov = trackProvenance.get(track.id);
  if (prov && prov.seedIds.length > 0) {
    applySeedMultiplier(prov.seedIds, 0.6);
  }
  const family = prov?.genreFamily ?? classifyTrackGenreFamily(track.genre, track.tags);
  if (family && genreWeight > 0) {
    penalizedGenreFamilies.set(family, (penalizedGenreFamilies.get(family) ?? 0) + genreWeight);
  }
  const tags = prov?.tags ?? normalizeAutopilotTags(track.tags);
  if (tagWeight > 0) {
    for (const tag of tags) {
      penalizedTags.set(tag, (penalizedTags.get(tag) ?? 0) + tagWeight);
    }
  }
}

/** Records seed/genre/tag provenance for newly picked autopilot tracks so skips and likes adapt session weights. */
export function recordAutopilotProvenance(
  picks: readonly { track: Track; seedIds: readonly number[]; genreFamily: string | null }[],
): void {
  for (const pick of picks) {
    trackProvenance.set(pick.track.id, {
      seedIds: [...pick.seedIds],
      genreFamily: pick.genreFamily,
      tags: normalizeAutopilotTags(pick.track.tags),
    });
  }
}

function addToSessionProfile(track: Track | null) {
  if (!track || isLocalTrack(track.id)) return;
  if (anchorTrack && track.id === anchorTrack.id) {
    if (!sessionProfile.some((t) => t.id === track.id)) {
      sessionProfile.unshift(track);
      if (sessionProfile.length > SESSION_PROFILE_MAX) sessionProfile.splice(1, sessionProfile.length - SESSION_PROFILE_MAX);
    }
    return;
  }
  const existingIdx = sessionProfile.findIndex((t) => t.id === track.id);
  if (existingIdx >= 0) sessionProfile.splice(existingIdx, 1);
  sessionProfile.push(track);
  while (sessionProfile.length > SESSION_PROFILE_MAX) {
    const evictIdx = anchorTrack && sessionProfile[0]?.id === anchorTrack.id ? 1 : 0;
    sessionProfile.splice(evictIdx, 1);
  }
}

function resetSessionSignals(anchor: Track | null, tracks?: Track[], index?: number, source?: QueueSource) {
  sessionToken++;
  anchorTrack = anchor;
  tracksPlayedSinceStart = 0;
  consecutiveAutopilotFastSkips = 0;
  sessionProfile.length = 0;
  completedTracks.length = 0;
  autopilotCompletedTracks.length = 0;
  likedSessionTracks.length = 0;
  skippedArtists.clear();
  softPenalizedArtists.clear();
  dislikedTrackIds.clear();
  softDislikeSeqs.clear();
  boostedArtists.clear();
  sessionRerolledIds.clear();
  trackProvenance.clear();
  seedMultipliers.clear();
  penalizedGenreFamilies.clear();
  penalizedTags.clear();
  if (source?.kind === "station" && anchor) {
    const artistKeyVal = primaryArtistKey(anchor) || null;
    const userIdVal = resolveStationUserId(anchor, artistKeyVal);
    Object.assign(stationSession, {
      seed: anchor,
      artistKey: artistKeyVal,
      userId: userIdVal,
      artistName: anchor.artist.trim() || anchor.user.username.trim() || null,
      catalogTracks: [],
      catalogCursor: null,
      catalogSearchCursor: null,
      catalogLoaded: false,
      catalogExhausted: false,
      catalogMode: userIdVal !== null ? "userTracks" : "search",
      seenCatalogCursors: [],
      autoCount: 0,
      primaryCount: 0,
      lastPickedWasGuest: false,
      lastGuestGlobalSlot: null,
    });
  } else {
    Object.assign(stationSession, {
      seed: null,
      artistKey: null,
      userId: null,
      artistName: null,
      catalogTracks: [],
      catalogCursor: null,
      catalogSearchCursor: null,
      catalogLoaded: false,
      catalogExhausted: false,
      catalogMode: "userTracks",
      seenCatalogCursors: [],
      autoCount: 0,
      primaryCount: 0,
      lastPickedWasGuest: false,
      lastGuestGlobalSlot: null,
    });
  }
  if (!anchor) return;
  if (!isLocalTrack(anchor.id)) sessionProfile.push(anchor);
  if (tracks && source && source.kind !== "static" && source.kind !== "station") {
    const seen = new Set<number>(isLocalTrack(anchor.id) ? [] : [anchor.id]);
    const candidates: Track[] = [];
    for (let i = 0; i < tracks.length; i++) {
      if (i === index) continue;
      const t = tracks[i]!;
      if (isLocalTrack(t.id) || !playable(t) || seen.has(t.id)) continue;
      seen.add(t.id);
      candidates.push(t);
    }
    const sampleCount = Math.min(PROFILE_SAMPLE_COUNT, candidates.length);
    for (let k = 0; k < sampleCount; k++) {
      const pickIdx = sampleCount === candidates.length ? k : Math.floor((k * candidates.length) / sampleCount);
      addToSessionProfile(candidates[pickIdx] ?? null);
    }
  }
}

function recordCompleted(track: Track | null, natural: boolean): boolean {
  if (!track || isLocalTrack(track.id)) return false;
  const pos = currentPlaybackPosition();
  const dur = get().duration || track.durationMs / 1000;
  const qualified = natural || (dur > 0 && pos / dur >= 0.8);
  if (!qualified) return false;
  const { index, autoFrom, source } = get();
  const inAutopilot = autoFrom >= 0 && index >= autoFrom;
  const targetList = inAutopilot ? autopilotCompletedTracks : completedTracks;
  const idx = targetList.findIndex((t) => t.id === track.id);
  if (idx >= 0) targetList.splice(idx, 1);
  targetList.push(track);
  if (targetList.length > COMPLETED_MAX) targetList.shift();
  if (inAutopilot) {
    consecutiveAutopilotFastSkips = 0;
    const prov = trackProvenance.get(track.id);
    if (prov && prov.seedIds.length > 0) {
      applySeedMultiplier(prov.seedIds, 1.15);
    }
  }
  if (!inAutopilot || (source.kind === "station" && isStationPrimaryOrAnchor(track))) {
    addToSessionProfile(track);
  }
  return true;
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
  cancelPendingSkip();
  if (remote) remote.sleep();
  else engine.pause();
}

/** Cancels any pending nonstop retry timer and restores paused state if the player was waiting on it. */
function cancelRetryAndSettle() {
  const wasRetrying = topUpController.hasActiveRetry();
  topUpController.cancelRetry();
  if (wasRetrying && get().status === "loading") {
    set({ status: "paused" });
  }
}

/** the sleep timer's "stop at the end of this track": no crossfade, no next track */
let stopAtEnd = false;
let onStopAtEnd: (() => void) | null = null;
export function stopAfterTrack(on: boolean, done?: () => void) {
  stopAtEnd = on;
  onStopAtEnd = on ? (done ?? null) : null;
  if (on) {
    cancelRetryAndSettle();
    engine.clearPrefetch();
  }
}

/**
 * The own-lyrics editor is open (typing the words, tapping their times): the track doesn't give way to the next one
 * at its end (no crossfade, no next track); it stops there, so the editor and what's in it stay. Released by the call
 * this returns.
 */
let holds = 0;
export function holdTrack(): () => void {
  holds++;
  cancelRetryAndSettle();
  engine.clearPrefetch();
  let released = false;
  return () => {
    if (!released) holds = Math.max(0, holds - 1);
    released = true;
  };
}

/** bumped on every start: a substitute found late for a track that is no longer current is not played */
let starts = 0;
/** bumped on explicit user/transfer/room playback transitions so async callers (e.g. stations) can discard stale results */
let playIntent = 0;
/** Monotonic playback-intent generation for cancelling superseded async starts such as station lookups. */
export const playbackGeneration = () => playIntent;
let skipTimer = 0;

/** Cancels any pending automatic skip from a failed playback attempt. */
function cancelPendingSkip() {
  if (skipTimer) {
    window.clearTimeout(skipTimer);
    skipTimer = 0;
  }
}

/** false while resolving a substitute before engine.load() replaces the previous track's audio element */
let trackLoadedInEngine = false;
const currentPlaybackPosition = () => (trackLoadedInEngine ? engine.currentTime() : usePosition.getState().position);

function start(index: number, opts: { autoplay?: boolean; startAt?: number } = {}) {
  const track = get().queue[index];
  if (!track) return;
  cancelPendingSkip();
  topUpController.cancelRetry();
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
      scheduleSkip(600);
      return;
    }
    prefetchNextSub();
  });
}

// ---- whole lists --------------------------------------------------------------------------------------------------

const sourceKey = (s: QueueSource) =>
  JSON.stringify(s.kind === "static" || s.kind === "station" ? s : { ...s, cursor: null });
const idCache = new Map<string, { at: number; ids: number[] }>();
const ID_TTL = 10 * 60_000;

/** Every track id of the list a queue came from (all likes, the whole playlist), cached for a few minutes. */
async function sourceIds(source: QueueSource): Promise<number[]> {
  if (source.kind === "static" || source.kind === "station") return [];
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
  if (get().source.kind === "station") return;
  const gen = ++rebuild;
  const { source } = get();
  let ids: number[];
  try {
    ids = await sourceIds(source);
  } catch {
    if (gen === rebuild) void topUp();
    return; // keep the shuffle of the loaded tracks
  }
  const now = get();
  if (gen !== rebuild || !now.shuffle) return;
  if (!ids.length) {
    void topUp();
    return;
  }
  const played = new Set(now.queue.slice(0, now.index + 1).map((t) => t.id));
  const keep = now.queue.slice(now.index + 1).filter((t) => manual.has(t));
  engine.clearPrefetch();
  set({ queue: [...now.queue.slice(0, now.index + 1), ...keep], pending: shuffled(ids.filter((id) => !played.has(id))), autoFrom: -1 });
  await topUp(true);
}

// ---- keeping the queue filled -------------------------------------------------------------------------------------

async function fetchPage(source: TopUpSource): Promise<Page<Track> | null> {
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

const topUpController = createTopUpController({
  ahead: AHEAD,
  aheadAuto: AHEAD_AUTO,
  fill: FILL,
  anchorStaleAfter: ANCHOR_STALE_AFTER,
  isDev: import.meta.env?.DEV ?? false,
  isRemote: () => !!remote,
  isStoppedAtEnd: () => stopAtEnd,
  hasHolds: () => holds > 0,
  getRebuildGen: () => rebuild,
  getStartsGen: () => starts,
  getState: () => {
    const s = get();
    return {
      queue: s.queue,
      index: s.index,
      source: s.source,
      shuffle: s.shuffle,
      pending: s.pending,
      autoFrom: s.autoFrom,
      repeat: s.repeat,
    };
  },
  setState: (patch) => set(patch as Partial<PlayerStore>),
  getSignals: () => {
    const settingsState = useSettings.getState();
    const curSource = get().source;
    return {
      anchorTrack,
      tracksPlayedSinceStart,
      sessionProfile,
      completedTracks,
      autopilotCompletedTracks,
      likedSessionTracks,
      recentPlayedIds,
      history: settingsState.history,
      likedIds: useLikes.getState().ids,
      skippedArtists,
      softPenalizedArtists,
      boostedArtists,
      rejectedIds: activeRejectedIds(),
      seedMultipliers,
      penalizedGenreFamilies,
      penalizedTags,
      autopilotEnabled: settingsState.prefs.autopilot,
      autopilotMode: settingsState.prefs.autopilotMode,
      station: curSource.kind === "station" ? stationSession : undefined,
    };
  },
  updateStation: (patch) => Object.assign(stationSession, patch),
  playable,
  isLocalTrack,
  fetchTracks: (ids) => call("data:tracks", ids),
  fetchPage,
  fetchSourceIds: (source) => sourceIds(source as QueueSource),
  fetchRelated: (trackId) => call("data:related", trackId),
  fetchTrackStation: (trackId) => call("data:trackStation", trackId),
  fetchUserTracks: (userId, cursor) => call("data:userTracks", userId, cursor),
  fetchSearchTracks: (query, cursor) => call("data:search", query, "tracks", cursor) as Promise<Page<Track>>,
  fetchLikes: (cursor) => call("data:likes", cursor),
  fetchOfflineTracks: () => call("offline:tracks"),
  resolveLocalSeed,
  shuffled,
  spaceBatch,
  artistKey,
  primaryArtistKey,
  isArtistMatch,
  normalizeTrackKey,
  isAlteredVersion,
  pickWeightedAutopilotSeeds,
  rankAutopilotCandidates,
  rankAutopilotCandidatesDetailed,
  rankFallbackCandidatesDetailed,
  decaySoftArtistPenalties,
  getAutopilotScoringVersion,
  onAutopilotPicked: (picks) => {
    recordAutopilotProvenance(picks);
    for (const pick of picks) {
      recordAutopilotPick({
        trackId: pick.track.id,
        scoringVersion: pick.scoringVersion,
        seedIds: pick.seedIds,
        genreFamily: pick.genreFamily,
        breakdown: pick.breakdown,
        ...(pick.source ? { source: pick.source } : {}),
        ...(pick.stationDeviationReason !== undefined ? { stationDeviationReason: pick.stationDeviationReason } : {}),
      });
    }
  },
  nextIndex,
  onStart: (index) => start(index),
  onRetryLoading: () => set({ status: "loading" }),
  onStopPaused: () => {
    if (remote) return;
    engine.pause();
    engine.seek(0);
    usePosition.setState({ position: 0 });
    set({ status: "paused" });
  },
  scheduleTimer: (fn, ms) => window.setTimeout(fn, ms),
  clearTimer: (id) => window.clearTimeout(id),
});

/**
 * Keeps a few tracks queued ahead. In order: the next ids from `pending`; else the next page of the list (in list
 * order); else the list is really over: repeat "all" starts it again (a fresh shuffle when shuffled), and with
 * repeat off the autopilot continues with similar tracks. The autopilot never steps in while any of the list is left.
 */
function topUp(force = false, opts?: { refresh?: boolean }): Promise<TopUpOutcome> {
  return topUpController.topUp(force, opts);
}

/** Next playable index after `from` (wrapping when allowed), or -1. */
function nextIndex(from: number, wrap: boolean) {
  const { queue } = get();
  for (let i = from + 1; i < queue.length; i++) if (playable(queue[i])) return i;
  if (wrap) for (let i = 0; i <= from && i < queue.length; i++) if (playable(queue[i])) return i;
  return -1;
}

// ---- engine → store -----------------------------------------------------------------------------------------------

// A delayed skip belongs to one failed attempt. Manual changes and rooms own their own timeline.
function scheduleSkip(delay: number) {
  cancelPendingSkip();
  if (remote) return;
  const attempt = starts;
  skipTimer = window.setTimeout(() => {
    skipTimer = 0;
    if (starts === attempt && !remote && get().status === "error") void advance(true);
  }, delay);
}

engine.bindEngine({
  loading: () => set({ status: "loading" }),
  playing: () => set({ status: "playing", error: null, audioUnavailable: false }),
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
      usePosition.setState({ position: 0 });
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
      const track = currentTrack();
      if (track) {
        cancelPendingSkip();
        topUpController.cancelRetry();
        trackLoadedInEngine = true;
        usePosition.setState({ position: 0 });
        void engine.load(track, {
          autoplay: true,
          startAt: 0,
          streamId: engine.activeStreamId() || track.id,
        });
      }
      return;
    }
    const endedTrack = currentTrack();
    const { autoFrom, index } = get();
    consecutiveAutopilotFastSkips = 0;
    if (recordCompleted(endedTrack, true) && endedTrack && autoFrom >= 0 && index >= autoFrom) {
      recordAutopilotOutcome(endedTrack.id, "completed");
    }
    void advance(true);
  },
  peekNext: () => {
    const { repeat, index, queue } = get();
    if (repeat === "one" || stopAtEnd || remote || holds) return null;
    const nextIdx = nextIndex(index, repeat === "all");
    const t = queue[nextIdx];
    if (!t) return null;
    if (!needsSub(t)) return { track: t, streamId: t.id, queueIndex: nextIdx };
    const alt = substituteFor(t);
    if (alt) return { track: t, streamId: alt.id, queueIndex: nextIdx };
    // not found yet: no crossfade into it (the normal change will search and wait)
    return t.playability === "preview" && useSubs.getState().byTrack[t.id]?.state === "none" ? { track: t, streamId: t.id, queueIndex: nextIdx } : null;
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
  advanced: (track, opts) => {
    const { queue, index, autoFrom } = get();
    let at =
      opts?.queueIndex !== undefined && opts.queueIndex >= 0 && opts.queueIndex < queue.length && queue[opts.queueIndex]?.id === track.id
        ? opts.queueIndex
        : -1;
    if (at < 0) at = queue.indexOf(track, index + 1);
    if (at < 0) at = queue.findIndex((t, i) => i > index && t.id === track.id);
    // with "repeat all" the cross-fade from the last track goes into the first one: the queue starts over
    if (at < 0) at = queue.indexOf(track);
    if (at < 0) at = queue.findIndex((t) => t.id === track.id);
    if (at < 0) return;
    const prevTrack = queue[index] ?? null;
    consecutiveAutopilotFastSkips = 0;
    if (recordCompleted(prevTrack, true) && prevTrack && autoFrom >= 0 && index >= autoFrom) {
      recordAutopilotOutcome(prevTrack.id, "completed");
    }
    tracksPlayedSinceStart++;
    starts++;
    trackLoadedInEngine = true;
    const alt = needsSub(track) ? substituteFor(track) : null;
    const position = opts?.positionSec !== undefined && Number.isFinite(opts.positionSec) ? Math.max(0, opts.positionSec) : 0;
    set({ index: at, status: "playing", error: null, duration: (alt ?? track).durationMs / 1000 });
    usePosition.setState({ position });
    remember(track);
    void topUp();
    prefetchNextSub();
  },
  error: (code) => {
    set({ status: "error", error: code });
    // a track SoundCloud won't stream to us (DRM, region): skip it; audio device and network trouble preserve queue
    // and wait for user retry or device selection (in a room it stays quiet until the room's next track)
    cancelPendingSkip();
    if (code === "audio_device") return;
    if (code === "unavailable" || code === "not_found") scheduleSkip(1200);
  },
  outputChanged: (info) => {
    if (!info.fallbackToDefault) {
      set({ audioUnavailable: false });
    }
  },
  deviceLost: () => {
    cancelPendingSkip();
    topUpController.cancelRetry();
    set({ status: "paused" });
    useUi.getState().showToast(tr.audioDeviceLost);
  },
});

let lastActivity = getActivity();
subscribeActivity(() => {
  const next = getActivity();
  const resumedFromHidden = lastActivity === "hidden" && next !== "hidden";
  lastActivity = next;
  if (resumedFromHidden && get().index >= 0 && trackLoadedInEngine) {
    usePosition.setState({ position: engine.currentTime() });
  }
});

function clearUpcomingAutopilotTail() {
  const { queue, index, autoFrom, repeat } = get();
  const upcomingIdx = nextIndex(index, repeat === "all");
  const cut = autoFrom >= 0 ? Math.max(index + 1, autoFrom) : queue.length;
  rememberRerolled(queue.slice(cut));
  rebuild++;
  topUpController.cancelRetry();
  if (cut === index + 1 || upcomingIdx >= cut) engine.clearPrefetch();
  const nextAutoFrom = autoFrom >= 0 && autoFrom <= index ? autoFrom : -1;
  set({ queue: queue.slice(0, cut), autoFrom: nextAutoFrom });
  syncStationPacingFromQueue();
}

function advance(auto: boolean) {
  return topUpController.advance(auto);
}

// ---- actions ------------------------------------------------------------------------------------------------------

function sendRemotePlayTrack(tracks: Track[], index: number): boolean {
  const target = tracks[index];
  if (!target || isLocalTrack(target.id)) return false;
  const nonLocal = tracks.filter((t) => !isLocalTrack(t.id));
  const maxQueue = 50;
  let center = 0;
  for (let i = 0; i < index && i < tracks.length; i++) {
    if (!isLocalTrack(tracks[i]!.id)) center++;
  }
  const startAt = nonLocal.length > maxQueue ? Math.max(0, Math.min(center - 10, nonLocal.length - maxQueue)) : 0;
  const sliced = nonLocal.slice(startAt, startAt + maxQueue);
  const idx = Math.max(0, center - startAt);
  const targetDevice = useConnect.getState().state.activeDevice ?? undefined;
  void connectActions
    .command({ op: "playTrack", track: target, queue: sliced.length ? sliced : [target], index: idx }, targetDevice)
    .catch(() => useUi.getState().showToast(tr.connectFailed));
  return true;
}

/**
 * Strictly local playback executor used both by the unified transport dispatcher and by incoming
 * Connect commands. Never forwards commands back out over Connect, preventing echo loops.
 */
export const localPlayer = {
  playFrom(tracks: Track[], index: number, source: QueueSource, opts?: { autoFrom?: number }) {
    const target = tracks[index];
    if (!target) return;
    if (remote) {
      cancelPendingSkip();
      playIntent++;
      return remote.playFrom(tracks, index, source);
    }
    playIntent++;
    rebuild++;
    topUpController.cancelRetry();
    engine.clearPrefetch();
    resetSessionSignals(target, tracks, index, source);
    const requestedAutoFrom = opts?.autoFrom ?? -1;
    if (get().shuffle && requestedAutoFrom < 0) {
      const rest = balancedShuffle(
        tracks.filter((t, i) => i !== index && playable(t)),
        { keyOf: artistKey, idOf: (t) => t.id, recentIds: new Set(recentPlayedIds) },
      );
      set({ queue: [target, ...rest], original: [...tracks], pending: [], source, autoFrom: -1 });
      start(0);
      void shuffleWholeList();
    } else {
      set({ queue: [...tracks], original: null, pending: [], source, autoFrom: clampAutoFrom(requestedAutoFrom, tracks.length) });
      start(index);
    }
  },
  jumpTo(index: number) {
    if (remote) return;
    if (playable(get().queue[index])) {
      playIntent++;
      consecutiveAutopilotFastSkips = 0;
      recordCompleted(currentTrack(), false);
      start(index);
    }
  },
  toggle() {
    if (remote) return remote.toggle();
    const { status, index } = get();
    if (index < 0) return;
    if (status === "playing" || status === "loading") {
      cancelPendingSkip();
      engine.pause();
    } else if (status === "error" || !trackLoadedInEngine || engine.hasEnded()) {
      start(index, { startAt: engine.hasEnded() ? 0 : usePosition.getState().position });
    } else {
      engine.play();
    }
  },
  play() {
    if (remote) return remote.play();
    const { status, index } = get();
    if (index < 0) return;
    if (status === "error" || !trackLoadedInEngine || engine.hasEnded()) {
      start(index, { startAt: engine.hasEnded() ? 0 : usePosition.getState().position });
    } else {
      engine.play();
    }
  },
  pause() {
    cancelPendingSkip();
    if (remote) return remote.pause();
    engine.pause();
  },
  next() {
    cancelPendingSkip();
    playIntent++;
    if (remote) return remote.next();
    const { autoFrom, index } = get();
    const cur = currentTrack();
    const pos = currentPlaybackPosition();
    const completed = recordCompleted(cur, false);
    if (cur && autoFrom >= 0 && index >= autoFrom) {
      if (pos < 25) {
        consecutiveAutopilotFastSkips++;
        const isStationPrimary = get().source.kind === "station" && isStationPrimaryOrAnchor(cur);
        if (!isStationPrimary) {
          penalizeAutopilotFeatures(cur, 1.0, 0.75);
          const artistKeyVal = primaryArtistKey(cur);
          if (artistKeyVal && !isLocalTrack(cur.id)) {
            skippedArtists.set(artistKeyVal, (skippedArtists.get(artistKeyVal) ?? 0) + 1);
            const { queue } = get();
            let prunedNext = false;
            const prunedTracks: Track[] = [];
            const nextQueue = queue.filter((t, i) => {
              if (i > index && i >= autoFrom && !manual.has(t) && primaryArtistKey(t) === artistKeyVal) {
                if (i === index + 1) prunedNext = true;
                prunedTracks.push(t);
                return false;
              }
              return true;
            });
            if (prunedTracks.length > 0) {
              rememberRerolled(prunedTracks);
              if (prunedNext) engine.clearPrefetch();
              set({ queue: nextQueue, autoFrom: clampAutoFrom(autoFrom, nextQueue.length) });
            }
          }
        }
        recordAutopilotOutcome(cur.id, "skip<25s");
        rememberRerolled([cur]);
        if (consecutiveAutopilotFastSkips >= 2) {
          recordRejectedTrack(cur, 0);
          consecutiveAutopilotFastSkips = 0;
          clearUpcomingAutopilotTail();
          void advance(false);
          return;
        }
      } else {
        consecutiveAutopilotFastSkips = 0;
        if (completed) recordAutopilotOutcome(cur.id, "completed");
      }
    } else {
      consecutiveAutopilotFastSkips = 0;
      if (cur && pos < 15 && !isLocalTrack(cur.id)) {
        const key = primaryArtistKey(cur);
        if (key) skippedArtists.set(key, (skippedArtists.get(key) ?? 0) + 0.5);
      }
    }
    void advance(false);
  },
  /** Back to the start if more than 3 s in, otherwise the previous playable track. */
  prev() {
    cancelPendingSkip();
    playIntent++;
    if (remote) return remote.prev();
    const { index, queue } = get();
    if (currentPlaybackPosition() > 3) {
      engine.seek(0);
      return;
    }
    for (let i = index - 1; i >= 0; i--) {
      if (playable(queue[i])) {
        consecutiveAutopilotFastSkips = 0;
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
    notifyConnectSeek(seconds);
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
    topUpController.cancelRetry();
    engine.clearPrefetch();
    if (!s.shuffle) {
      const rest = balancedShuffle(
        upcoming.filter((t) => !manual.has(t)),
        { keyOf: artistKey, idOf: (t) => t.id, recentIds: new Set(recentPlayedIds) },
      );
      set({ shuffle: true, original: s.original ?? s.queue.filter((t) => !manual.has(t)), queue: [...played, ...keep, ...rest], pending: shuffled(s.pending), autoFrom: -1 });
      syncStationPacingFromQueue();
      void shuffleWholeList();
      return;
    }
    const ids = cachedSourceIds(s.source);
    const at = current && ids ? ids.indexOf(current.id) : -1;
    if (ids && at >= 0 && s.source.kind !== "static" && s.source.kind !== "station") {
      // the list order after the current track, filled as it plays (the cursor isn't needed any more)
      set({ shuffle: false, original: null, queue: [...played, ...keep], pending: ids.slice(at + 1), source: { ...s.source, cursor: null }, autoFrom: -1 });
    } else {
      const list = s.original ?? [];
      const pos = current ? list.findIndex((t) => t.id === current.id) : -1;
      set({ shuffle: false, original: null, queue: [...played, ...keep, ...(pos >= 0 ? list.slice(pos + 1) : [])], pending: [], autoFrom: -1 });
    }
    syncStationPacingFromQueue();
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
    cancelPendingSkip();
    playIntent++;
    const v = Math.max(0, Math.min(1, opts.volume));
    set({ volume: v, muted: opts.muted, shuffle: opts.shuffle, repeat: opts.repeat });
    engine.setVolume(v, opts.muted);
    saveVolume();
    if (!queue.length || index < 0 || index >= queue.length) {
      starts++;
      rebuild++;
      topUpController.cancelRetry();
      trackLoadedInEngine = false;
      resetSessionSignals(null);
      set({ queue: [], index: -1, original: null, pending: [], source: { kind: "static" }, autoFrom: -1, status: "idle", error: null, duration: 0 });
      usePosition.setState({ position: 0 });
      engine.stop();
      return;
    }
    rebuild++;
    topUpController.cancelRetry();
    engine.clearPrefetch();
    resetSessionSignals(queue[index] ?? null);
    set({ queue: [...queue], original: null, pending: [], source: { kind: "static" }, autoFrom: -1 });
    start(index, { autoplay: opts.playing, startAt: Math.max(0, opts.position) });
  },
  playNext(track: Track) {
    if (remote) return remote.playNext(track);
    const { queue, index, autoFrom } = get();
    if (index < 0) return localPlayer.playFrom([track], 0, { kind: "static" });
    const item = { ...track };
    manual.add(item);
    const q = [...queue];
    // after the current track and any tracks already added by hand
    let at = index + 1;
    while (at < q.length && manual.has(q[at]!)) at++;
    q.splice(at, 0, item);
    if (at === index + 1) engine.clearPrefetch();
    let nextAutoFrom = autoFrom;
    // Preserve `autoFrom` when already inside the autopilot zone so played station counters stay intact.
    if (autoFrom >= 0 && autoFrom <= index) nextAutoFrom = autoFrom;
    else if (autoFrom >= at) nextAutoFrom = autoFrom + 1;
    set({ queue: q, autoFrom: clampAutoFrom(nextAutoFrom, q.length) });
  },
  addToQueue(track: Track) {
    if (remote) return remote.addToQueue(track);
    const { queue, index, autoFrom } = get();
    if (index < 0) return localPlayer.playFrom([track], 0, { kind: "static" });
    const item = { ...track };
    manual.add(item);
    // before the autopilot's upcoming suggestions, if there are any (never before the current track)
    const q = [...queue];
    let at: number;
    let nextAutoFrom: number;
    if (autoFrom >= 0 && autoFrom <= index) {
      at = index + 1;
      while (at < q.length && manual.has(q[at]!)) at++;
      // Keep played station tracks `[autoFrom..index]` anchored when inserting manually after `index`.
      nextAutoFrom = autoFrom;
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
};

/**
 * Shared user-initiated transport dispatcher used by UI bars, global hotkeys,
 * Web Media Session, and Android Media3 remote actions.
 */
export const transport = createTransportDispatcher({
  getContext: () => {
    const p = get();
    const c = useConnect.getState();
    return {
      inRoom: !!remote,
      isRoomHost: true,
      localStatus: p.status,
      localHasTrack: p.index >= 0,
      localDuration: p.duration,
      localPosition: currentPlaybackPosition(),
      connectState: c.state,
      receivedAt: c.receivedAt,
    };
  },
  room: {
    toggle: () => remote?.toggle(),
    play: () => remote?.play(),
    pause: () => remote?.pause(),
    next: () => remote?.next(),
    prev: () => remote?.prev(),
    seek: (seconds) => remote?.seek(seconds),
  },
  local: localPlayer,
  sendConnectCommand: (cmd, targetDevice) => {
    void connectActions.command(cmd, targetDevice).catch(() => useUi.getState().showToast(tr.connectFailed));
  },
});

export const player = {
  /** Play `tracks` from `index`; `source` lets the queue keep loading (or shuffle) the whole list it came from. */
  playFrom(tracks: Track[], index: number, source: QueueSource, opts?: { autoFrom?: number }) {
    const target = tracks[index];
    if (!target) return;
    if (remote) {
      cancelPendingSkip();
      playIntent++;
      return remote.playFrom(tracks, index, source);
    }
    if (connectActions.isRemoteControlling() && sendRemotePlayTrack(tracks, index)) {
      cancelPendingSkip();
      starts++;
      playIntent++;
      return;
    }
    localPlayer.playFrom(tracks, index, source, opts);
  },
  /** The Shuffle button of a list: shuffle on, a random first track from the whole list when it's known. */
  async shuffleFrom(tracks: Track[], source: QueueSource) {
    // in a room: the whole list in a random order
    if (remote) {
      cancelPendingSkip();
      playIntent++;
      return remote.playFrom(tracks, 0, source, true);
    }
    if (connectActions.isRemoteControlling()) {
      const pool = tracks.filter((t) => playable(t) && !isLocalTrack(t.id));
      if (!pool.length) return;
      cancelPendingSkip();
      starts++;
      playIntent++;
      const shuffledPool = balancedShuffle(pool, {
        keyOf: artistKey,
        idOf: (t) => t.id,
        recentIds: new Set(recentPlayedIds),
      }).slice(0, 50);
      const first = shuffledPool[0]!;
      const targetDevice = useConnect.getState().state.activeDevice ?? undefined;
      void connectActions.command({ op: "shuffle", shuffle: true }, targetDevice).catch(() => useUi.getState().showToast(tr.connectFailed));
      void connectActions
        .command({ op: "playTrack", track: first, queue: shuffledPool, index: 0 }, targetDevice)
        .catch(() => useUi.getState().showToast(tr.connectFailed));
      return;
    }
    const gen = ++rebuild;
    cancelPendingSkip();
    starts++;
    playIntent++;
    topUpController.cancelRetry();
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
    localPlayer.playFrom(index >= 0 ? tracks : [chosen, ...tracks], index >= 0 ? index : 0, source);
  },
  jumpTo(index: number) {
    if (remote) return;
    if (connectActions.isRemoteControlling()) {
      cancelPendingSkip();
      starts++;
      playIntent++;
      const pb = useConnect.getState().state.playback;
      const rq = pb?.queue ?? [];
      const rt = rq[index];
      if (rt && !isLocalTrack(rt.id)) {
        const targetDevice = useConnect.getState().state.activeDevice ?? undefined;
        void connectActions.command({ op: "playTrack", track: rt, queue: rq, index }, targetDevice).catch(() => useUi.getState().showToast(tr.connectFailed));
      } else {
        sendRemotePlayTrack(get().queue, index);
      }
      return;
    }
    localPlayer.jumpTo(index);
  },
  toggle() {
    transport.toggle();
  },
  play() {
    transport.play();
  },
  pause() {
    transport.pause();
  },
  next() {
    transport.next();
  },
  /** Back to the start if more than 3 s in, otherwise the previous playable track. */
  prev() {
    transport.prev();
  },
  seek(seconds: number) {
    transport.seek(seconds);
  },
  seekBy(delta: number) {
    transport.seekBy(delta);
  },
  setVolume(volume: number) {
    localPlayer.setVolume(volume);
  },
  toggleMute() {
    localPlayer.toggleMute();
  },
  setMuted(muted: boolean) {
    localPlayer.setMuted(muted);
  },
  toggleShuffle() {
    transport.toggleShuffle();
  },
  cycleRepeat() {
    transport.cycleRepeat();
  },
  setRepeat(repeat: RepeatMode) {
    localPlayer.setRepeat(repeat);
  },
  /** Replaces the queue and playback options from a Connect transfer without re-shuffling the incoming order. */
  applyTransfer(queue: Track[], index: number, opts: { position: number; playing: boolean; volume: number; muted: boolean; shuffle: boolean; repeat: RepeatMode }) {
    localPlayer.applyTransfer(queue, index, opts);
  },
  playNext(track: Track) {
    if (remote) return remote.playNext(track);
    if (connectActions.isRemoteControlling()) {
      if (!isLocalTrack(track.id)) {
        const targetDevice = useConnect.getState().state.activeDevice ?? undefined;
        void connectActions.command({ op: "queueAdd", track, next: true }, targetDevice).catch(() => useUi.getState().showToast(tr.connectFailed));
      }
      return;
    }
    localPlayer.playNext(track);
  },
  addToQueue(track: Track) {
    if (remote) return remote.addToQueue(track);
    if (connectActions.isRemoteControlling()) {
      if (!isLocalTrack(track.id)) {
        const targetDevice = useConnect.getState().state.activeDevice ?? undefined;
        void connectActions.command({ op: "queueAdd", track, next: false }, targetDevice).catch(() => useUi.getState().showToast(tr.connectFailed));
      }
      return;
    }
    localPlayer.addToQueue(track);
  },
  removeAt(i: number) {
    if (remote) return;
    const { queue, index, autoFrom, repeat, source, pending } = get();
    const res = removeQueueTrackAt({ queue, index, autoFrom, repeat, removeIndex: i, playable });
    if (!res) return;
    if (res.nextTrackChanged) engine.clearPrefetch();
    // Cancel any in-flight top-up so stale pacing cannot overwrite the recomputed queue state.
    rebuild++;
    topUpController.cancelRetry();
    set({ queue: res.queue, index: res.index, autoFrom: res.autoFrom });
    syncStationPacingFromQueue();
    const hasCursor = source.kind !== "static" && source.kind !== "station" && !!source.cursor;
    const lookahead =
      res.autoFrom >= 0 || source.kind === "station" || (pending.length === 0 && !hasCursor) ? AHEAD_AUTO : AHEAD;
    if (res.index >= 0 && res.queue.length - res.index <= lookahead) {
      void topUp();
    }
  },
  /**
   * Explicitly dislike a single autopilot recommendation: removes ONLY that track, hides it for
   * 14 days, applies a decaying 5-pick soft artist penalty without altering seed/genre/tag weights
   * or neighboring tracks, and returns an idempotent undo callback.
   */
  dislikeAutopilotTrack(queueIndex: number): (() => void) | null {
    if (remote) return null;
    const { queue, index, autoFrom, repeat } = get();
    const plan = planDislikeQueueTrack({ queue, index, autoFrom, repeat, dislikeIndex: queueIndex, playable });
    if (!plan) return null;

    const mySession = sessionToken;
    const target = plan.target;
    const prevRejectedEntry = useSettings.getState().autopilotRejected.find((e) => e.id === target.id) ?? null;
    const alreadyDisliked = dislikedTrackIds.has(target.id);
    const artistKeyVal = primaryArtistKey(target);
    const prevSoftRemaining = artistKeyVal ? (softPenalizedArtists.get(artistKeyVal) ?? 0) : 0;
    let appliedSoftPenaltySeq = 0;

    recordRejectedTrack(target, 0);
    if (!alreadyDisliked) {
      dislikedTrackIds.add(target.id);
      if (artistKeyVal) {
        applySoftArtistPenalty(softPenalizedArtists, artistKeyVal, SOFT_ARTIST_PENALTY_DURATION);
        appliedSoftPenaltySeq = ++nextSoftDislikeSeq;
        let artistSeqs = softDislikeSeqs.get(artistKeyVal);
        if (!artistSeqs) {
          artistSeqs = new Map<number, number>();
          softDislikeSeqs.set(artistKeyVal, artistSeqs);
        }
        artistSeqs.set(target.id, appliedSoftPenaltySeq);
      }
    }
    recordAutopilotOutcome(target.id, "disliked");
    consecutiveAutopilotFastSkips = 0;

    if (plan.wasPlaying) {
      cancelPendingSkip();
      starts++;
      playIntent++;
      rebuild++;
      topUpController.cancelRetry();
      engine.clearPrefetch();
      set({ queue: plan.queue, index: plan.index, autoFrom: plan.autoFrom });
      syncStationPacingFromQueue();
      if (plan.nextPlayableAfterRemove >= 0) {
        start(plan.nextPlayableAfterRemove);
      } else {
        void advance(false);
      }
    } else {
      if (plan.nextTrackChanged) engine.clearPrefetch();
      rebuild++;
      topUpController.cancelRetry();
      set({ queue: plan.queue, index: plan.index, autoFrom: plan.autoFrom });
      syncStationPacingFromQueue();
      void topUp();
    }

    let undone = false;
    return () => {
      if (undone || remote || mySession !== sessionToken) return;
      undone = true;
      const curRejected = useSettings.getState().autopilotRejected;
      const withoutTarget = curRejected.filter((e) => e.id !== target.id);
      const restoredRejected = prevRejectedEntry
        ? [prevRejectedEntry, ...withoutTarget].slice(0, REJECTED_MAX)
        : withoutTarget;
      useSettings.getState().save({ autopilotRejected: restoredRejected });
      if (!alreadyDisliked) {
        dislikedTrackIds.delete(target.id);
        if (artistKeyVal) {
          const artistSeqs = softDislikeSeqs.get(artistKeyVal);
          artistSeqs?.delete(target.id);
          let hasNewerDislike = false;
          if (artistSeqs) {
            for (const seq of artistSeqs.values()) {
              if (seq > appliedSoftPenaltySeq) {
                hasNewerDislike = true;
                break;
              }
            }
            if (artistSeqs.size === 0) softDislikeSeqs.delete(artistKeyVal);
          }
          // Preserve newer dislikes added after this click, and clamp restored penalties so Undo
          // never inflates an already-decayed penalty back up.
          if (!hasNewerDislike) {
            const restoredRemaining =
              prevSoftRemaining > 0 && artistSeqs && artistSeqs.size > 0
                ? Math.min(prevSoftRemaining, softPenalizedArtists.get(artistKeyVal) ?? 0)
                : 0;
            revertSoftArtistPenalty(softPenalizedArtists, artistKeyVal, restoredRemaining);
          }
        }
      }
      const curState = get();
      const restored = applyUndoDislikeToQueue({
        queue: curState.queue,
        index: curState.index,
        autoFrom: curState.autoFrom,
        repeat: curState.repeat,
        target,
        wasAuto: plan.wasAuto,
        prevNeighbor: plan.prevNeighbor,
        nextNeighbor: plan.nextNeighbor,
        originalIndex: plan.originalIndex,
        playable,
      });
      if (restored.nextTrackChanged) engine.clearPrefetch();
      rebuild++;
      topUpController.cancelRetry();
      set({ queue: restored.queue, index: restored.index, autoFrom: restored.autoFrom });
      syncStationPacingFromQueue();
    };
  },
  /** Awaits the in-flight station top-up started by `playFrom`, or runs one if idle. */
  async fillStation(): Promise<TopUpOutcome> {
    if (remote || connectActions.isRemoteControlling()) {
      return { kind: "stopped", reason: "remote" };
    }
    const active = await topUpController.waitForIdle();
    return active ?? topUp(true);
  },
  /** Discards upcoming autopilot tracks for this session and fetches a fresh batch with the current mode and signals. */
  async refreshAutopilot(): Promise<void> {
    if (remote || (!useSettings.getState().prefs.autopilot && get().source.kind !== "station") || get().index < 0) return;
    clearUpcomingAutopilotTail();
    await topUp(true, { refresh: true });
  },
  /** Drag in the queue panel: move upcoming item `from` to `to` (queue indexes). */
  move(from: number, to: number) {
    const { queue, index, autoFrom, repeat, source } = get();
    if (remote || from === to || from === index || to <= index || from < 0 || from >= queue.length || to >= queue.length) return;
    const upcomingIdx = nextIndex(index, repeat === "all");
    const q = [...queue];
    const [item] = q.splice(from, 1);
    q.splice(to, 0, item!);
    let nextAutoFrom = autoFrom;
    if (autoFrom >= 0) {
      if (from < autoFrom && to >= autoFrom) nextAutoFrom = autoFrom - 1;
      else if (from >= autoFrom && to < autoFrom) nextAutoFrom = autoFrom + 1;
    }
    if (source.kind === "station" || autoFrom >= 0) {
      rebuild++;
      topUpController.cancelRetry();
    }
    if (from === index + 1 || to === index + 1 || from === upcomingIdx || to === upcomingIdx) engine.clearPrefetch();
    set({ queue: q, autoFrom: clampAutoFrom(nextAutoFrom, q.length) });
    syncStationPacingFromQueue();
  },
  clearUpcoming() {
    if (remote) return;
    cancelPendingSkip();
    rebuild++;
    cancelRetryAndSettle();
    engine.clearPrefetch();
    const { queue, index } = get();
    set({ queue: queue.slice(0, index + 1), pending: [], source: { kind: "static" }, autoFrom: -1 });
  },
  restoreUpcoming(upcoming: Track[], pending: number[], source: QueueSource, autoFrom: number) {
    if (remote || (!upcoming.length && !pending.length)) return;
    const { queue, index } = get();
    if (index < 0) return;
    rebuild++;
    topUpController.cancelRetry();
    engine.clearPrefetch();
    const nextQueue = [...queue.slice(0, index + 1), ...upcoming];
    set({ queue: nextQueue, pending: [...pending], source, autoFrom: clampAutoFrom(autoFrom, nextQueue.length) });
    void topUp();
  },
  retry() {
    const { index, error, audioUnavailable } = get();
    if (index < 0 && !audioUnavailable && error !== "audio_device") return;
    const pos = usePosition.getState().position;
    if (error === "audio_device" || audioUnavailable) {
      void (async () => {
        const diag = await engine.getAudioDiagnostics();
        if (diag && !diag.available) {
          await engine.setOutput("", { force: true }).catch(() => undefined);
        } else if (error === "audio_device") {
          const prefDevice = useSettings.getState().prefs.outputDevice;
          if (prefDevice) {
            await engine.setOutput(prefDevice, { force: true }).catch(() => engine.setOutput("", { force: true }).catch(() => undefined));
          } else {
            await engine.setOutput("", { force: true }).catch(() => undefined);
          }
        }
        const after = await engine.getAudioDiagnostics();
        const stillUnavailable = !!after && !after.available;
        set({ audioUnavailable: stillUnavailable });
        if (index >= 0 && get().index === index) {
          start(index, { startAt: pos });
        } else if (!stillUnavailable && get().error === "audio_device") {
          set({ status: "idle", error: null });
        }
      })();
      return;
    }
    start(index, { startAt: pos });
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
      cancelPendingSkip();
      starts++;
      playIntent++;
      const s = get();
      beforeRoom = { queue: s.queue, index: s.index, source: s.source, original: s.original, pending: s.pending, autoFrom: s.autoFrom, shuffle: s.shuffle, repeat: s.repeat, position: engine.currentTime() };
    }
    remote = r;
    topUpController.cancelRetry();
  },
  /** Out of the room: back to what played before (paused where it was). */
  leave() {
    if (!remote) return;
    cancelPendingSkip();
    starts++;
    playIntent++;
    remote = null;
    engine.setRate(1);
    const b = beforeRoom;
    beforeRoom = null;
    rebuild++;
    topUpController.cancelRetry();
    engine.pause();
    if (!b || b.index < 0) {
      resetSessionSignals(null);
      set({ queue: [], index: -1, original: null, pending: [], source: { kind: "static" }, autoFrom: -1, status: "idle" });
      engine.stop();
      return;
    }
    resetSessionSignals(b.queue[b.index] ?? null, b.queue, b.index, b.source);
    set({ queue: b.queue, index: b.index, source: b.source, original: b.original, pending: b.pending, autoFrom: b.autoFrom, shuffle: b.shuffle, repeat: b.repeat });
    start(b.index, { autoplay: false, startAt: b.position });
  },
  /** The room's track, from `at` seconds, playing or waiting. */
  load(track: Track, at: number, playing: boolean) {
    rebuild++;
    topUpController.cancelRetry();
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

/** At start: the remembered volume and startup native audio health check. */
export function initVolume() {
  const { volume, muted } = useSettings.getState();
  set({ volume: Math.max(0, Math.min(1, volume)), muted });
  engine.setVolume(get().volume, get().muted);
  if (isTauri() && !isAndroid()) {
    void engine.getAudioDiagnostics().then((diag) => {
      if (diag && !diag.available) set({ audioUnavailable: true });
    });
  }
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
    const matchIdx = cur?.id === id ? index : queue.findIndex((t) => t.id === id);
    const match = matchIdx >= 0 ? queue[matchIdx] : undefined;
    if (!match) continue;
    const { autoFrom, source } = get();
    if (autoFrom >= 0 && matchIdx >= autoFrom) {
      recordAutopilotOutcome(match.id, "liked");
      consecutiveAutopilotFastSkips = 0;
      const prov = trackProvenance.get(match.id);
      if (prov && prov.seedIds.length > 0) {
        applySeedMultiplier(prov.seedIds, 1.15);
      }
    }
    const existingIdx = likedSessionTracks.findIndex((t) => t.id === match.id);
    if (existingIdx >= 0) likedSessionTracks.splice(existingIdx, 1);
    likedSessionTracks.push(match);
    if (likedSessionTracks.length > LIKED_SESSION_MAX) likedSessionTracks.shift();
    if ((source.kind === "station" && isStationPrimaryOrAnchor(match)) || (source.kind !== "station" && (autoFrom < 0 || matchIdx < autoFrom))) {
      addToSessionProfile(match);
    }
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
    } else if (!remote && get().source.kind !== "station") {
      rebuild++;
      cancelRetryAndSettle();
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
if (import.meta.env?.DEV) {
  Object.assign(window, {
    __player: usePlayer,
    __actions: player,
    __autopilot: {
      getScoring: getAutopilotScoringVersion,
      setScoring: setAutopilotScoringVersion,
      report: summarizeAutopilotTelemetry,
      entries: getAutopilotTelemetryEntries,
    },
  });
}
