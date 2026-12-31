import type { RepeatMode } from "@shared/ipc";
import type { AutopilotMode, Page, Playability, QueueSource, Track } from "@shared/types";
import type { AutopilotPickSource, AutopilotScoreBreakdown, AutopilotScoringVersion } from "./autopilot-telemetry";

/** Queue source shape supported by the top-up controller. */
export type TopUpSource = QueueSource;

/** Structured result of a `topUp()` pass so `advance()` can distinguish stops from retryable failures. */
export type TopUpOutcome =
  | { kind: "filled" }
  | { kind: "stopped"; reason: "remote" | "repeatAllInOrder" | "autopilotOff" | "noSeeds" | "rebuilt" | "offlineEmpty" }
  | {
      kind: "failed";
      reason: "error" | "relatedFailed" | "relatedEmpty" | "allFiltered" | "guardExhausted";
      error?: unknown;
    };

/** Minimal queue state read by the top-up controller. */
export interface TopUpState {
  queue: Track[];
  index: number;
  source: TopUpSource;
  shuffle: boolean;
  pending: number[];
  autoFrom: number;
  repeat: RepeatMode;
}

/** Persistent station-level state locked across initial fill, 4-track refills, and refreshes. */
export interface StationSessionSignals {
  seed: Track | null;
  artistKey: string | null;
  userId: number | null;
  artistName: string | null;
  catalogTracks: Track[];
  catalogCursor: string | null;
  catalogSearchCursor: string | null;
  catalogLoaded: boolean;
  catalogExhausted: boolean;
  catalogMode: "userTracks" | "search";
  seenCatalogCursors?: string[];
  autoCount: number;
  primaryCount: number;
  lastPickedWasGuest: boolean;
  lastGuestGlobalSlot?: number | null;
}

/** Snapshot of autopilot session signals provided when ranking related candidates. */
export interface AutopilotSignals {
  anchorTrack: Track | null;
  tracksPlayedSinceStart: number;
  sessionProfile?: Track[];
  completedTracks: Track[];
  autopilotCompletedTracks?: Track[];
  likedSessionTracks: Track[];
  recentPlayedIds: number[];
  history: Track[];
  likedIds: Set<number>;
  skippedArtists: Map<string, number>;
  softPenalizedArtists?: Map<string, number>;
  boostedArtists: Map<string, number>;
  rejectedIds: Set<number>;
  seedMultipliers?: Map<number, number>;
  penalizedGenreFamilies?: Map<string, number>;
  penalizedTags?: Map<string, number>;
  autopilotEnabled: boolean;
  autopilotMode: AutopilotMode;
  station?: StationSessionSignals;
}

/** Structural subset of `rankAutopilotCandidates` options injected from `@/lib/autopilot`. */
export interface RankCandidatesOptions {
  recentIds: Set<number>;
  recentTitleKeys: Set<string>;
  tailArtists: string[];
  skippedArtists: Map<string, number>;
  softPenalizedArtists?: Map<string, number>;
  boostedArtists?: Map<string, number>;
  penalizedGenreFamilies?: Map<string, number>;
  penalizedTags?: Map<string, number>;
  keyOf?: (track: Track) => string;
  seedIds?: number[];
  seedWeights?: number[];
  seedTracks?: Track[];
  likedIds?: Set<number>;
  familiarArtists?: Set<string>;
  rejectedIds?: Set<number>;
  mode?: AutopilotMode;
  scoringVersion?: AutopilotScoringVersion;
  temperature?: number;
  isFirstBatch?: boolean;
  anchorDurationMs?: number;
  anchorAltered?: boolean;
  preferFullPlayable?: boolean;
  maxPerArtist?: number;
  cooldownWindow?: number;
  limit?: number;
  stationArtistKey?: string | null;
  stationUserId?: number | null;
  stationAutoCount?: number;
  stationPrimaryCount?: number;
  lastPickedWasGuest?: boolean;
  lastGuestGlobalSlot?: number | null;
}

/** Detailed pick metadata passed to telemetry when Autopilot selects candidates. */
export interface AutopilotPickTelemetry {
  track: Track;
  scoringVersion: AutopilotScoringVersion;
  seedIds: number[];
  genreFamily: string | null;
  breakdown: AutopilotScoreBreakdown;
  source?: AutopilotPickSource;
  stationDeviationReason?: string | null;
}

/** Detailed output shape returned by `rankAutopilotCandidatesDetailed`. */
export interface RankedAutopilotCandidate {
  track: Track;
  seedIds: number[];
  genreFamily: string | null;
  breakdown: AutopilotScoreBreakdown;
  stationDeviationReason?: string | null;
}

/** Dependencies injected by `player.ts` (or unit tests) to keep this module pure and runtime-agnostic. */
export interface TopUpDeps {
  ahead: number;
  aheadAuto?: number;
  fill: number;
  anchorStaleAfter: number;
  retryDelaysMs?: number[];
  isDev?: boolean;
  isRemote: () => boolean;
  isStoppedAtEnd: () => boolean;
  hasHolds: () => boolean;
  getRebuildGen: () => number;
  getStartsGen: () => number;
  getState: () => TopUpState;
  setState: (patch: Partial<TopUpState>) => void;
  getSignals: () => AutopilotSignals;
  updateStation?: (patch: Partial<StationSessionSignals>) => void;
  playable: (t: Track | undefined) => boolean;
  isLocalTrack: (id: number) => boolean;
  fetchTracks: (ids: number[]) => Promise<Track[]>;
  fetchPage: (source: TopUpSource) => Promise<Page<Track> | null>;
  fetchSourceIds: (source: TopUpSource) => Promise<number[]>;
  fetchRelated: (trackId: number) => Promise<Track[]>;
  fetchTrackStation?: (trackId: number) => Promise<Track[]>;
  fetchUserTracks: (userId: number, cursor: string | null) => Promise<Page<Track>>;
  fetchSearchTracks?: (query: string, cursor: string | null) => Promise<Page<Track>>;
  fetchLikes: (cursor: string | null) => Promise<Page<Track>>;
  fetchOfflineTracks?: () => Promise<Track[]>;
  resolveLocalSeed: (track: Track) => Promise<Track | null>;
  shuffled: <T>(list: T[]) => T[];
  spaceBatch: <T>(batch: T[], tailKeys: string[], keyOf: (item: T) => string) => T[];
  artistKey: (track: Track) => string;
  primaryArtistKey: (track: Track) => string;
  isArtistMatch?: (track: Track, stationArtistKey: string | null | undefined, confirmedUserId?: number | null) => boolean;
  normalizeTrackKey: (artist: string, title: string) => string;
  isAlteredVersion: (title: string) => boolean;
  pickWeightedAutopilotSeeds: (opts: {
    anchorId: number | null;
    anchorStale?: boolean;
    tracksPlayedSinceStart?: number;
    isStation?: boolean;
    profileIds?: number[];
    likedSessionIds?: number[];
    completedIds: number[];
    autopilotCompletedIds?: number[];
    fallbackId: number | null;
    seedMultipliers?: Map<number, number>;
    maxSeeds?: number;
  }) => { id: number; weight: number }[];
  rankAutopilotCandidates: (seedLists: Track[][], opts: RankCandidatesOptions) => Track[];
  rankAutopilotCandidatesDetailed?: (seedLists: Track[][], opts: RankCandidatesOptions) => RankedAutopilotCandidate[];
  rankFallbackCandidatesDetailed?: (tracks: Track[], opts: RankCandidatesOptions) => RankedAutopilotCandidate[];
  decaySoftArtistPenalties?: (map: Map<string, number>, pickedCount?: number) => Map<string, number>;
  getAutopilotScoringVersion?: () => AutopilotScoringVersion;
  onAutopilotPicked?: (picks: AutopilotPickTelemetry[]) => void;
  nextIndex: (from: number, wrap: boolean) => number;
  onStart: (index: number) => void;
  onRetryLoading: () => void;
  onStopPaused: () => void;
  scheduleTimer: (fn: () => void, ms: number) => number;
  clearTimer: (id: number) => void;
  warn?: (...args: unknown[]) => void;
  debug?: (...args: unknown[]) => void;
}

export interface TopUpController {
  topUp: (force?: boolean, opts?: { refresh?: boolean }) => Promise<TopUpOutcome>;
  advance: (auto: boolean) => Promise<void>;
  cancelRetry: () => void;
  waitForIdle: () => Promise<TopUpOutcome | null>;
  getLastOutcome: () => TopUpOutcome | null;
  hasActiveRetry: () => boolean;
}

export interface RemoveQueueTrackInput {
  queue: readonly Track[];
  index: number;
  autoFrom: number;
  repeat: RepeatMode;
  removeIndex: number;
  playable: (t: Track | undefined) => boolean;
}

export interface RemoveQueueTrackResult {
  queue: Track[];
  index: number;
  autoFrom: number;
  nextTrackChanged: boolean;
}

export interface DislikeQueueTrackInput {
  queue: readonly Track[];
  index: number;
  autoFrom: number;
  repeat: RepeatMode;
  dislikeIndex: number;
  playable: (t: Track | undefined) => boolean;
}

export interface DislikeQueueTrackPlan {
  target: Track;
  wasPlaying: boolean;
  wasAuto: boolean;
  prevNeighbor: Track | null;
  nextNeighbor: Track | null;
  originalIndex: number;
  queue: Track[];
  index: number;
  autoFrom: number;
  nextPlayableAfterRemove: number;
  nextTrackChanged: boolean;
}

export interface UndoDislikeQueueInput {
  queue: readonly Track[];
  index: number;
  autoFrom: number;
  repeat: RepeatMode;
  target: Track;
  wasAuto: boolean;
  prevNeighbor: Track | null;
  nextNeighbor: Track | null;
  originalIndex: number;
  playable: (t: Track | undefined) => boolean;
}

export interface UndoDislikeQueueResult {
  queue: Track[];
  index: number;
  autoFrom: number;
  nextTrackChanged: boolean;
}

/** Keeps `autoFrom` pointing at a valid queue index, or -1 when there are no autopilot tracks left. */
export const clampAutoFrom = (autoFrom: number, len: number): number =>
  autoFrom >= 0 && autoFrom < len ? autoFrom : -1;

/** Next playable index after `from` inside `queue` (wrapping when allowed), or -1. */
export function nextPlayableIndexIn(
  queue: readonly Track[],
  from: number,
  wrap: boolean,
  playable: (t: Track | undefined) => boolean,
): number {
  for (let i = from + 1; i < queue.length; i++) if (playable(queue[i])) return i;
  if (wrap) for (let i = 0; i <= from && i < queue.length; i++) if (playable(queue[i])) return i;
  return -1;
}

/**
 * Pure queue-removal transition for the queue cross ("Remove") action: deletes only the chosen
 * track, adjusts `index` and `autoFrom`, and reports whether the actual next playable track changed.
 */
export function removeQueueTrackAt(input: RemoveQueueTrackInput): RemoveQueueTrackResult | null {
  const { queue, index, autoFrom, repeat, removeIndex, playable } = input;
  if (removeIndex === index || removeIndex < 0 || removeIndex >= queue.length) return null;
  const wrap = repeat === "all";
  const prevNextIdx = nextPlayableIndexIn(queue, index, wrap, playable);
  const prevNextTrack = prevNextIdx >= 0 ? queue[prevNextIdx] : undefined;
  const nextQueue = queue.filter((_, k) => k !== removeIndex);
  const nextIndex = removeIndex < index ? index - 1 : index;
  const nextAutoFrom = clampAutoFrom(autoFrom > removeIndex ? autoFrom - 1 : autoFrom, nextQueue.length);
  const afterNextIdx = nextPlayableIndexIn(nextQueue, nextIndex, wrap, playable);
  const afterNextTrack = afterNextIdx >= 0 ? nextQueue[afterNextIdx] : undefined;
  return {
    queue: nextQueue,
    index: nextIndex,
    autoFrom: nextAutoFrom,
    nextTrackChanged: prevNextTrack !== afterNextTrack,
  };
}

/**
 * Computes the queue transition for "Less like this": removes ONLY the selected track while
 * preserving all remaining neighbors, manual insertions, and relative positions, and records
 * neighbor anchors so Undo can restore the track in place.
 */
export function planDislikeQueueTrack(input: DislikeQueueTrackInput): DislikeQueueTrackPlan | null {
  const { queue, index, autoFrom, repeat, dislikeIndex, playable } = input;
  if (dislikeIndex < 0 || dislikeIndex >= queue.length) return null;
  const target = queue[dislikeIndex];
  if (!target) return null;
  const wrap = repeat === "all";
  const wasPlaying = dislikeIndex === index;
  const wasAuto = autoFrom >= 0 && dislikeIndex >= autoFrom;
  const prevNeighbor = dislikeIndex > 0 ? (queue[dislikeIndex - 1] ?? null) : null;
  const nextNeighbor = dislikeIndex + 1 < queue.length ? (queue[dislikeIndex + 1] ?? null) : null;
  const prevNextIdx = nextPlayableIndexIn(queue, index, wrap, playable);
  const prevNextTrack = prevNextIdx >= 0 ? queue[prevNextIdx] : undefined;
  const nextQueue = queue.filter((_, k) => k !== dislikeIndex);
  const nextAutoFrom = clampAutoFrom(autoFrom > dislikeIndex ? autoFrom - 1 : autoFrom, nextQueue.length);

  if (wasPlaying) {
    const cursorBeforeNext = Math.max(-1, Math.min(dislikeIndex - 1, nextQueue.length - 1));
    const nextPlayableAfterRemove = nextPlayableIndexIn(nextQueue, cursorBeforeNext, wrap, playable);
    return {
      target,
      wasPlaying: true,
      wasAuto,
      prevNeighbor,
      nextNeighbor,
      originalIndex: dislikeIndex,
      queue: nextQueue,
      index: cursorBeforeNext,
      autoFrom: nextAutoFrom,
      nextPlayableAfterRemove,
      nextTrackChanged: true,
    };
  }

  const nextIndexVal = dislikeIndex < index ? index - 1 : index;
  const afterNextIdx = nextPlayableIndexIn(nextQueue, nextIndexVal, wrap, playable);
  const afterNextTrack = afterNextIdx >= 0 ? nextQueue[afterNextIdx] : undefined;
  return {
    target,
    wasPlaying: false,
    wasAuto,
    prevNeighbor,
    nextNeighbor,
    originalIndex: dislikeIndex,
    queue: nextQueue,
    index: nextIndexVal,
    autoFrom: nextAutoFrom,
    nextPlayableAfterRemove: afterNextIdx,
    nextTrackChanged: prevNextTrack !== afterNextTrack,
  };
}

/**
 * Re-inserts a previously disliked track at its original relative position using captured
 * neighbor references, recalculating `index`, `autoFrom`, and whether the next playable track changed.
 */
export function applyUndoDislikeToQueue(input: UndoDislikeQueueInput): UndoDislikeQueueResult {
  const { queue, index, autoFrom, repeat, target, wasAuto, prevNeighbor, nextNeighbor, originalIndex, playable } = input;
  if (queue.includes(target)) {
    return { queue: [...queue], index, autoFrom, nextTrackChanged: false };
  }
  const wrap = repeat === "all";
  const prevNextIdx = nextPlayableIndexIn(queue, index, wrap, playable);
  const prevNextTrack = prevNextIdx >= 0 ? queue[prevNextIdx] : undefined;

  let insertAt = -1;
  if (prevNeighbor) {
    const pIdx = queue.indexOf(prevNeighbor);
    if (pIdx >= 0) insertAt = pIdx + 1;
  }
  if (insertAt < 0 && nextNeighbor) {
    const nIdx = queue.indexOf(nextNeighbor);
    if (nIdx >= 0) insertAt = nIdx;
  }
  if (insertAt < 0) {
    const minPos = index >= 0 ? index + 1 : 0;
    insertAt = Math.max(minPos, Math.min(originalIndex, queue.length));
  }

  const nextQueue = [...queue];
  nextQueue.splice(insertAt, 0, target);
  const nextIndexVal = index >= 0 && insertAt <= index ? index + 1 : index;

  let nextAutoFrom = autoFrom;
  if (wasAuto) {
    if (autoFrom < 0 || insertAt <= autoFrom) nextAutoFrom = insertAt;
  } else if (autoFrom >= 0 && insertAt <= autoFrom) {
    nextAutoFrom = autoFrom + 1;
  }

  const afterNextIdx = nextPlayableIndexIn(nextQueue, nextIndexVal, wrap, playable);
  const afterNextTrack = afterNextIdx >= 0 ? nextQueue[afterNextIdx] : undefined;
  return {
    queue: nextQueue,
    index: nextIndexVal,
    autoFrom: clampAutoFrom(nextAutoFrom, nextQueue.length),
    nextTrackChanged: prevNextTrack !== afterNextTrack,
  };
}

/**
 * Recomputes continuous station pacing counters (`autoCount`, `primaryCount`, `lastPickedWasGuest`,
 * `lastGuestGlobalSlot`) from retained automatic tracks (`queue.slice(autoFrom, cut)` excluding manual insertions).
 */
export function recomputeStationPacingFromQueue(
  queue: readonly Track[],
  autoFrom: number,
  cut: number,
  stationArtistKey: string | null,
  stationUserId: number | null,
  isManual: (track: Track) => boolean,
  matchArtist: (track: Track, artistKey: string | null | undefined, confirmedUserId?: number | null) => boolean,
): { autoCount: number; primaryCount: number; lastPickedWasGuest: boolean; lastGuestGlobalSlot: number | null } {
  if (autoFrom < 0 || autoFrom >= cut || !stationArtistKey) {
    return { autoCount: 0, primaryCount: 0, lastPickedWasGuest: false, lastGuestGlobalSlot: null };
  }
  let autoCount = 0;
  let primaryCount = 0;
  let lastPickedWasGuest = false;
  let lastGuestGlobalSlot: number | null = null;
  for (let i = autoFrom; i < cut && i < queue.length; i++) {
    const track = queue[i];
    if (!track || isManual(track)) continue;
    const slot = autoCount;
    autoCount++;
    const isPrimary = matchArtist(track, stationArtistKey, stationUserId);
    if (isPrimary) primaryCount++;
    else lastGuestGlobalSlot = slot;
    lastPickedWasGuest = !isPrimary;
  }
  return { autoCount, primaryCount, lastPickedWasGuest, lastGuestGlobalSlot };
}

const DEFAULT_RETRY_DELAYS_MS = [1500, 4000, 8000];
const STATION_CATALOG_REFILL_THRESHOLD = 6;
const STATION_CATALOG_MAX_PAGES_PER_TOPUP = 4;

const PLAYABILITY_RANK: Record<Playability, number> = {
  ok: 3,
  drm: 2,
  preview: 1,
  blocked: 0,
};

const zeroBreakdown = (): AutopilotScoreBreakdown => ({
  rrf: 0,
  coOccurrence: 0,
  playability: 0,
  genreTag: 0,
  duration: 0,
  engagement: 0,
  modeBonus: 0,
  scriptPenalty: 0,
  popularityPenalty: 0,
  skipPenalty: 0,
  softArtistPenalty: 0,
  artistBoost: 0,
  total: 0,
});

function decaySoftPenaltiesFallback(map: Map<string, number>, pickedCount: number): void {
  if (!Number.isFinite(pickedCount) || pickedCount <= 0 || map.size === 0) return;
  const step = Math.floor(pickedCount);
  if (step <= 0) return;
  for (const [key, remaining] of [...map.entries()]) {
    if (!Number.isFinite(remaining) || remaining <= step) map.delete(key);
    else map.set(key, remaining - step);
  }
}

/**
 * Coordinates queue lookahead refilling (`topUp`) and track advancement (`advance`) with
 * explicit diagnostic outcomes, warning logs, and cancellable backoff retries.
 */
export function createTopUpController(deps: TopUpDeps): TopUpController {
  let activeTopUp: Promise<TopUpOutcome> | null = null;
  let activeTopUpGen = -1;
  let lastTopUpOutcome: TopUpOutcome | null = null;
  let retryTimer: number | null = null;
  let retryNonce = 0;
  const retryDelays = deps.retryDelaysMs ?? DEFAULT_RETRY_DELAYS_MS;
  const aheadAuto = deps.aheadAuto ?? deps.ahead;
  const warn = deps.warn ?? ((...args: unknown[]) => console.warn(...args));
  const debug = deps.debug ?? ((...args: unknown[]) => console.debug(...args));

  const matchArtist = (
    track: Track,
    stationArtistKey: string | null | undefined,
    confirmedUserId?: number | null,
  ): boolean => {
    if (deps.isArtistMatch) return deps.isArtistMatch(track, stationArtistKey, confirmedUserId);
    if (!stationArtistKey) return false;
    const norm = stationArtistKey.trim().toLowerCase();
    if (!norm) return false;
    if (deps.primaryArtistKey(track) === norm) return true;
    return typeof confirmedUserId === "number" && confirmedUserId > 0 && track.user?.id === confirmedUserId;
  };

  const cancelRetry = () => {
    retryNonce++;
    if (retryTimer !== null) {
      deps.clearTimer(retryTimer);
      retryTimer = null;
    }
  };

  const nonstopAllowed = () => {
    const s = deps.getState();
    const sig = deps.getSignals();
    return (
      (sig.autopilotEnabled || s.source.kind === "station") &&
      s.repeat !== "all" &&
      s.repeat !== "one" &&
      !deps.isRemote() &&
      !deps.hasHolds() &&
      !deps.isStoppedAtEnd()
    );
  };

  const append = (tracks: Track[]) => {
    const fresh = tracks.filter(deps.playable);
    if (fresh.length) deps.setState({ queue: [...deps.getState().queue, ...fresh] });
    return fresh.length;
  };

  const effectiveAhead = () => {
    const s = deps.getState();
    const hasCursor = s.source.kind !== "static" && s.source.kind !== "station" && !!s.source.cursor;
    const inOrNearAutopilot =
      s.autoFrom >= 0 ||
      s.source.kind === "station" ||
      (s.pending.length === 0 && !hasCursor && nonstopAllowed());
    return inOrNearAutopilot ? aheadAuto : deps.ahead;
  };

  const mergeCatalogTracks = (existing: Track[], incoming: Track[]): Track[] => {
    const byId = new Map<number, Track>();
    const byTitleKey = new Map<string, Track>();
    const out: Track[] = [];

    const consider = (track: Track) => {
      if (!deps.playable(track) || deps.isLocalTrack(track.id)) return;
      const byExistingId = byId.get(track.id);
      if (byExistingId) {
        if (PLAYABILITY_RANK[track.playability] > PLAYABILITY_RANK[byExistingId.playability]) {
          const idx = out.indexOf(byExistingId);
          if (idx >= 0) out[idx] = track;
          byId.set(track.id, track);
          const tk = deps.normalizeTrackKey(track.artist, track.title);
          if (tk) byTitleKey.set(tk, track);
        }
        return;
      }
      const titleKey = deps.normalizeTrackKey(track.artist, track.title);
      const byExistingTitle = titleKey ? byTitleKey.get(titleKey) : undefined;
      if (byExistingTitle) {
        if (PLAYABILITY_RANK[track.playability] > PLAYABILITY_RANK[byExistingTitle.playability]) {
          const idx = out.indexOf(byExistingTitle);
          if (idx >= 0) out[idx] = track;
          byId.delete(byExistingTitle.id);
          byId.set(track.id, track);
          byTitleKey.set(titleKey, track);
        }
        return;
      }
      byId.set(track.id, track);
      if (titleKey) byTitleKey.set(titleKey, track);
      out.push(track);
    };

    for (const t of existing) consider(t);
    for (const t of incoming) consider(t);
    return out;
  };

  const isLabelMismatch = (items: Track[], stationArtistKey: string): boolean => {
    if (items.length === 0) return false;
    let matched = 0;
    for (const item of items) {
      if (matchArtist(item, stationArtistKey, null)) matched++;
    }
    if (matched === 0) return true;
    return items.length >= 3 && matched / items.length < 0.25;
  };

  async function topUp(force = false, opts?: { refresh?: boolean }): Promise<TopUpOutcome> {
    if (deps.isRemote()) {
      const outcome: TopUpOutcome = { kind: "stopped", reason: "remote" };
      lastTopUpOutcome = outcome;
      return outcome;
    }
    let lastAwaited: TopUpOutcome | null = null;
    while (activeTopUp && activeTopUpGen === deps.getRebuildGen()) {
      lastAwaited = await activeTopUp;
      if (deps.isRemote()) {
        const outcome: TopUpOutcome = { kind: "stopped", reason: "remote" };
        lastTopUpOutcome = outcome;
        return outcome;
      }
    }
    if (!force && deps.getState().queue.length - deps.getState().index > effectiveAhead()) {
      const outcome: TopUpOutcome = lastAwaited ?? { kind: "filled" };
      lastTopUpOutcome = outcome;
      return outcome;
    }
    const gen = deps.getRebuildGen();
    const run = (async (): Promise<TopUpOutcome> => {
      let stage = "init";
      let refreshStationPending = Boolean(opts?.refresh);
      try {
        let idle = 0;
        let appendedAny = false;
        for (let guard = 0; guard < 20 && deps.getState().queue.length - deps.getState().index <= effectiveAhead(); guard++) {
          const s = deps.getState();
          const prevPendingLen = s.pending.length;
          const prevCursor = s.source.kind !== "static" && s.source.kind !== "station" ? s.source.cursor : null;
          if (s.pending.length) {
            stage = "pending";
            const take = s.pending.slice(0, deps.fill);
            const tracks = await deps.fetchTracks(take);
            if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
            const now = deps.getState();
            const nextPendingLen = Math.max(0, now.pending.length - take.length);
            deps.setState({ pending: now.pending.slice(take.length) });
            const ordered = now.shuffle ? deps.spaceBatch(tracks, now.queue.slice(-4).map(deps.artistKey), deps.artistKey) : tracks;
            const added = append(ordered);
            if (added > 0) appendedAny = true;
            if (added === 0 && nextPendingLen >= prevPendingLen) {
              idle++;
              if (idle >= 6) break;
            } else {
              idle = 0;
            }
            continue;
          }
          if (s.source.kind !== "static" && s.source.kind !== "station" && s.source.cursor) {
            stage = "page";
            const page = await deps.fetchPage(s.source);
            if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
            if (!page) return { kind: "failed", reason: "error" };
            const have = new Set(deps.getState().queue.map((t) => t.id));
            deps.setState({ source: { ...s.source, cursor: page.next } });
            const added = append(page.items.filter((t) => !have.has(t.id)));
            if (added > 0) appendedAny = true;
            if (added === 0 && page.next === prevCursor) {
              idle++;
              if (idle >= 6) break;
            } else {
              idle = 0;
            }
            continue;
          }
          if (s.repeat === "all" && !(s.source.kind === "station" && s.autoFrom < 0)) {
            if (s.shuffle && s.source.kind !== "static" && s.source.kind !== "station") {
              stage = "repeatAll";
              const ids = await deps.fetchSourceIds(s.source);
              if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
              const current = s.queue[s.index]?.id;
              const nextPending = deps.shuffled(ids.filter((id) => id !== current));
              deps.setState({ pending: nextPending });
              if (!nextPending.length) {
                idle++;
                if (idle >= 6) break;
              } else {
                idle = 0;
              }
              continue;
            }
            return { kind: "stopped", reason: "repeatAllInOrder" };
          }
          const sig = deps.getSignals();
          const isStation = s.source.kind === "station";
          if (!sig.autopilotEnabled && !isStation) {
            return { kind: "stopped", reason: "autopilotOff" };
          }
          const cur = s.queue[s.index] ?? null;

          const rawStation = sig.station;
          const stationSeedTrack = isStation ? (rawStation?.seed ?? sig.anchorTrack ?? cur) : null;
          const stationArtistKeyVal = isStation
            ? (rawStation?.artistKey ??
                (stationSeedTrack ? deps.primaryArtistKey(stationSeedTrack) || null : null))
            : null;
          const stationState: StationSessionSignals | null =
            isStation && stationArtistKeyVal
              ? {
                  seed: stationSeedTrack,
                  artistKey: stationArtistKeyVal,
                  userId: rawStation?.userId ?? null,
                  artistName:
                    rawStation?.artistName ??
                    (stationSeedTrack?.artist.trim() || stationSeedTrack?.user.username.trim() || null),
                  catalogTracks: rawStation ? [...rawStation.catalogTracks] : [],
                  catalogCursor: rawStation?.catalogCursor ?? null,
                  catalogSearchCursor: rawStation?.catalogSearchCursor ?? null,
                  catalogLoaded: rawStation?.catalogLoaded ?? false,
                  catalogExhausted: rawStation?.catalogExhausted ?? false,
                  catalogMode: rawStation?.catalogMode ?? (rawStation?.userId ? "userTracks" : "search"),
                  seenCatalogCursors: rawStation?.seenCatalogCursors ? [...rawStation.seenCatalogCursors] : [],
                  autoCount: rawStation?.autoCount ?? 0,
                  primaryCount: rawStation?.primaryCount ?? 0,
                  lastPickedWasGuest: rawStation?.lastPickedWasGuest ?? false,
                  lastGuestGlobalSlot:
                    rawStation?.lastGuestGlobalSlot !== undefined
                      ? rawStation.lastGuestGlobalSlot
                      : rawStation?.lastPickedWasGuest && (rawStation?.autoCount ?? 0) > 0
                        ? (rawStation?.autoCount ?? 0) - 1
                        : null,
                }
              : null;

          const commitStation = (patch: Partial<StationSessionSignals>) => {
            if (!stationState) return;
            Object.assign(stationState, patch);
            deps.updateStation?.(patch);
          };

          const effectiveAnchor = stationState?.seed ?? sig.anchorTrack;
          const hasScSignal =
            (!!effectiveAnchor && !deps.isLocalTrack(effectiveAnchor.id)) ||
            (sig.sessionProfile ?? []).some((t) => !deps.isLocalTrack(t.id)) ||
            sig.likedSessionTracks.some((t) => !deps.isLocalTrack(t.id)) ||
            sig.completedTracks.some((t) => !deps.isLocalTrack(t.id)) ||
            (sig.autopilotCompletedTracks ?? []).some((t) => !deps.isLocalTrack(t.id));
          let fallbackSeedTrack: Track | null = cur && !deps.isLocalTrack(cur.id) ? cur : null;
          if (!fallbackSeedTrack && cur && deps.isLocalTrack(cur.id) && !hasScSignal) {
            stage = "resolveLocalSeed";
            fallbackSeedTrack = await deps.resolveLocalSeed(cur);
            if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
          }
          const seeds = deps.pickWeightedAutopilotSeeds({
            anchorId: effectiveAnchor && !deps.isLocalTrack(effectiveAnchor.id) ? effectiveAnchor.id : null,
            anchorStale: sig.tracksPlayedSinceStart >= deps.anchorStaleAfter,
            tracksPlayedSinceStart: sig.tracksPlayedSinceStart,
            isStation,
            profileIds: (sig.sessionProfile ?? []).map((t) => t.id).filter((id) => !deps.isLocalTrack(id)),
            likedSessionIds: sig.likedSessionTracks.map((t) => t.id).filter((id) => !deps.isLocalTrack(id)),
            completedIds: sig.completedTracks.map((t) => t.id).filter((id) => !deps.isLocalTrack(id)),
            autopilotCompletedIds: (sig.autopilotCompletedTracks ?? []).map((t) => t.id).filter((id) => !deps.isLocalTrack(id)),
            fallbackId: fallbackSeedTrack && !deps.isLocalTrack(fallbackSeedTrack.id) ? fallbackSeedTrack.id : null,
            seedMultipliers: sig.seedMultipliers,
            maxSeeds: 5,
          });
          if (!seeds.length && !(stationState && stationState.artistName && deps.fetchSearchTracks)) {
            return { kind: "stopped", reason: "noSeeds" };
          }
          const trackById = new Map<number, Track>();
          if (effectiveAnchor && !deps.isLocalTrack(effectiveAnchor.id)) trackById.set(effectiveAnchor.id, effectiveAnchor);
          for (const t of sig.sessionProfile ?? []) if (!deps.isLocalTrack(t.id)) trackById.set(t.id, t);
          for (const t of sig.likedSessionTracks) if (!deps.isLocalTrack(t.id)) trackById.set(t.id, t);
          for (const t of sig.completedTracks) if (!deps.isLocalTrack(t.id)) trackById.set(t.id, t);
          for (const t of sig.autopilotCompletedTracks ?? []) if (!deps.isLocalTrack(t.id)) trackById.set(t.id, t);
          if (fallbackSeedTrack && !deps.isLocalTrack(fallbackSeedTrack.id)) trackById.set(fallbackSeedTrack.id, fallbackSeedTrack);

          const stationSeeds: { id: number; weight: number }[] = [];
          if (deps.fetchTrackStation) {
            const validSeeds = seeds.filter((seed) => trackById.has(seed.id));
            let primary: { id: number; weight: number } | undefined;
            if (isStation) {
              primary = validSeeds[0];
            } else {
              for (const seed of validSeeds) {
                if (!primary || seed.weight > primary.weight) primary = seed;
              }
            }
            if (primary) {
              stationSeeds.push(primary);
              if (refreshStationPending) {
                let secondary: { id: number; weight: number } | undefined;
                for (const seed of validSeeds) {
                  if (seed.id === primary.id) continue;
                  if (!secondary || seed.weight > secondary.weight) secondary = seed;
                }
                if (secondary) stationSeeds.push(secondary);
              }
            }
          }
          refreshStationPending = false;

          let catalogFetchMode: "userTracks" | "search" | null = null;
          let initialCatalogPromise: Promise<Page<Track>> | null = null;
          if (stationState && !stationState.catalogLoaded && !stationState.catalogExhausted) {
            if (stationState.catalogMode === "userTracks" && stationState.userId !== null) {
              catalogFetchMode = "userTracks";
              initialCatalogPromise = deps.fetchUserTracks(stationState.userId, null);
            } else if (stationState.catalogMode === "search" && deps.fetchSearchTracks && stationState.artistName) {
              catalogFetchMode = "search";
              initialCatalogPromise = deps.fetchSearchTracks(stationState.artistName, null);
            } else {
              commitStation({ catalogLoaded: true, catalogExhausted: true });
            }
          }

          stage = "related";
          const fetchStation = deps.fetchTrackStation;
          const [settled, stationSettled, catalogSettled] = await Promise.all([
            Promise.allSettled(seeds.map((seed) => deps.fetchRelated(seed.id))),
            fetchStation && stationSeeds.length > 0
              ? Promise.allSettled(stationSeeds.map((seed) => fetchStation(seed.id)))
              : Promise.resolve([] as PromiseSettledResult<Track[]>[]),
            initialCatalogPromise
              ? Promise.allSettled([initialCatalogPromise])
              : Promise.resolve([] as PromiseSettledResult<Page<Track>>[]),
          ]);
          if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };

          let stationCatalogFailed = false;
          const ingestCatalogPage = (
            page: Page<Track>,
            mode: "userTracks" | "search",
            prevPageCursor: string | null,
          ): { switchedToSearch: boolean } => {
            if (!stationState || !stationState.artistKey) return { switchedToSearch: false };
            // Only treat low match ratio as a label-account mismatch on page 1 so sparse later pages
            // never discard already-confirmed primary tracks or wipe a verified artist userId.
            if (
              mode === "userTracks" &&
              prevPageCursor === null &&
              stationState.catalogTracks.length === 0 &&
              isLabelMismatch(page.items, stationState.artistKey)
            ) {
              commitStation({
                catalogMode: "search",
                userId: null,
                catalogTracks: [],
                catalogCursor: null,
                catalogSearchCursor: null,
                seenCatalogCursors: [],
                catalogLoaded: true,
                catalogExhausted: !deps.fetchSearchTracks || !stationState.artistName,
              });
              return { switchedToSearch: true };
            }
            const confirmed = page.items.filter((t) =>
              matchArtist(t, stationState.artistKey, mode === "userTracks" ? stationState.userId : null),
            );
            const merged = mergeCatalogTracks(stationState.catalogTracks, confirmed);
            const seenCursors = stationState.seenCatalogCursors ?? [];
            const nextCursor = page.next ?? null;
            const stuck =
              nextCursor !== null &&
              (nextCursor === prevPageCursor ||
                seenCursors.includes(nextCursor) ||
                seenCursors.length >= 64);
            const nextSeenCursors =
              nextCursor !== null && !stuck ? [...seenCursors, nextCursor] : seenCursors;
            if (mode === "userTracks") {
              commitStation({
                catalogTracks: merged,
                catalogCursor: stuck ? null : nextCursor,
                seenCatalogCursors: nextSeenCursors,
                catalogLoaded: true,
                catalogExhausted: !nextCursor || stuck,
              });
            } else {
              commitStation({
                catalogTracks: merged,
                catalogSearchCursor: stuck ? null : nextCursor,
                seenCatalogCursors: nextSeenCursors,
                catalogLoaded: true,
                catalogExhausted: !nextCursor || stuck,
              });
            }
            return { switchedToSearch: false };
          };

          if (catalogSettled.length > 0 && catalogFetchMode && stationState) {
            const catRes = catalogSettled[0]!;
            if (catRes.status === "fulfilled") {
              const { switchedToSearch } = ingestCatalogPage(catRes.value, catalogFetchMode, null);
              if (switchedToSearch && deps.fetchSearchTracks && stationState.artistName) {
                try {
                  const searchPage = await deps.fetchSearchTracks(stationState.artistName, null);
                  if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
                  ingestCatalogPage(searchPage, "search", null);
                } catch (err) {
                  warn("[topUp]", "station:searchFallback", err);
                  stationCatalogFailed = true;
                  commitStation({ catalogLoaded: true, catalogExhausted: true });
                }
              }
            } else {
              stationCatalogFailed = true;
            }
          }

          const seedLists: Track[][] = [];
          const seedWeights: number[] = [];
          const seedTracks: Track[] = [];
          const sourceByTrackId = new Map<number, AutopilotPickSource>();
          const markSource = (tracks: readonly Track[], src: AutopilotPickSource) => {
            for (const t of tracks) {
              if (!sourceByTrackId.has(t.id)) sourceByTrackId.set(t.id, src);
            }
          };

          let fulfilledCount = 0;
          let failedCount = 0;
          let emptyCount = 0;
          let poolBefore = 0;
          const relatedLists: { list: Track[]; weight: number; seedTrack: Track }[] = [];
          const trackStationLists: { list: Track[]; weight: number; seedTrack: Track }[] = [];

          for (let i = 0; i < settled.length; i++) {
            const res = settled[i]!;
            if (res.status !== "fulfilled") {
              failedCount++;
              continue;
            }
            fulfilledCount++;
            const list = res.value.filter(deps.playable);
            poolBefore += list.length;
            const seedTrack = trackById.get(seeds[i]!.id);
            if (!list.length || !seedTrack) {
              emptyCount++;
              continue;
            }
            relatedLists.push({ list, weight: seeds[i]!.weight, seedTrack });
          }
          for (let i = 0; i < stationSettled.length; i++) {
            const res = stationSettled[i];
            const stationSeed = stationSeeds[i];
            if (!res) continue;
            if (res.status !== "fulfilled") {
              failedCount++;
              continue;
            }
            fulfilledCount++;
            if (!stationSeed) continue;
            const list = res.value.filter(deps.playable);
            poolBefore += list.length;
            const seedTrack = trackById.get(stationSeed.id);
            if (!list.length || !seedTrack) continue;
            const stationWeight = Math.min(2.0, Math.max(0.2, stationSeed.weight * 1.15));
            trackStationLists.push({ list, weight: stationWeight, seedTrack });
          }

          const recentHistory = sig.history.slice(0, 200);
          const qNow = deps.getState().queue;
          const tail = qNow.slice(-200);
          const recentIds = new Set<number>([...tail.map((t) => t.id), ...sig.recentPlayedIds, ...recentHistory.map((t) => t.id)]);
          const recentTitleKeys = new Set<string>(
            [...tail, ...recentHistory].map((t) => deps.normalizeTrackKey(t.artist, t.title)).filter(Boolean),
          );

          const filterUnusedCatalog = (tracks: readonly Track[]): Track[] =>
            tracks.filter((t) => {
              if (!deps.playable(t) || recentIds.has(t.id) || sig.rejectedIds.has(t.id)) return false;
              const tk = deps.normalizeTrackKey(t.artist, t.title);
              return !tk || !recentTitleKeys.has(tk);
            });

          let unusedCatalog: Track[] = stationState ? filterUnusedCatalog(stationState.catalogTracks) : [];
          if (stationState && stationState.catalogLoaded && !stationState.catalogExhausted) {
            let pagesFetched = 0;
            while (
              unusedCatalog.length < STATION_CATALOG_REFILL_THRESHOLD &&
              !stationState.catalogExhausted &&
              pagesFetched < STATION_CATALOG_MAX_PAGES_PER_TOPUP
            ) {
              pagesFetched++;
              if (stationState.catalogMode === "userTracks" && stationState.userId !== null && stationState.catalogCursor) {
                const prevCursorToken = stationState.catalogCursor;
                try {
                  const nextPage = await deps.fetchUserTracks(stationState.userId, prevCursorToken);
                  if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
                  const { switchedToSearch } = ingestCatalogPage(nextPage, "userTracks", prevCursorToken);
                  if (switchedToSearch && deps.fetchSearchTracks && stationState.artistName) {
                    const searchPage = await deps.fetchSearchTracks(stationState.artistName, null);
                    if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
                    ingestCatalogPage(searchPage, "search", null);
                  }
                } catch (err) {
                  warn("[topUp]", "station:userTracksPage", err);
                  stationCatalogFailed = true;
                  break;
                }
              } else if (
                stationState.catalogMode === "search" &&
                deps.fetchSearchTracks &&
                stationState.artistName &&
                stationState.catalogSearchCursor
              ) {
                const prevCursorToken = stationState.catalogSearchCursor;
                try {
                  const nextPage = await deps.fetchSearchTracks(stationState.artistName, prevCursorToken);
                  if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
                  ingestCatalogPage(nextPage, "search", prevCursorToken);
                } catch (err) {
                  warn("[topUp]", "station:searchPage", err);
                  stationCatalogFailed = true;
                  break;
                }
              } else {
                commitStation({ catalogExhausted: true });
                break;
              }
              unusedCatalog = filterUnusedCatalog(stationState.catalogTracks);
            }
          }

          if (stationState && unusedCatalog.length > 0) {
            const catSrc: AutopilotPickSource = stationState.catalogMode === "search" ? "search" : "catalog";
            markSource(unusedCatalog, catSrc);
            const catalogSeedTrack = stationState.seed ?? effectiveAnchor ?? unusedCatalog[0]!;
            seedLists.push(unusedCatalog);
            seedWeights.push(1.8);
            seedTracks.push(catalogSeedTrack);
            poolBefore += unusedCatalog.length;
          }

          for (const item of trackStationLists) {
            markSource(item.list, "trackStation");
            seedLists.push(item.list);
            seedWeights.push(item.weight);
            seedTracks.push(item.seedTrack);
          }
          for (const item of relatedLists) {
            markSource(item.list, "related");
            seedLists.push(item.list);
            seedWeights.push(item.weight);
            seedTracks.push(item.seedTrack);
          }

          const stationIsFirstBatch = stationState ? stationState.autoCount === 0 && s.autoFrom < 0 : s.autoFrom < 0;
          const stationLimit = stationState ? (stationIsFirstBatch ? 12 : 4) : 4;

          let rankRecentIds = recentIds;
          let rankRecentTitleKeys = recentTitleKeys;
          if (stationState && stationState.artistKey) {
            const unplayedPrimarySeen = new Set<number>();
            for (const list of seedLists) {
              for (const t of list) {
                if (recentIds.has(t.id) || sig.rejectedIds.has(t.id)) continue;
                const tk = deps.normalizeTrackKey(t.artist, t.title);
                if (tk && recentTitleKeys.has(tk)) continue;
                if (matchArtist(t, stationState.artistKey, stationState.userId)) {
                  unplayedPrimarySeen.add(t.id);
                }
              }
            }
            if (unplayedPrimarySeen.size < stationLimit) {
              const queueIds = new Set(qNow.map((t) => t.id));
              const queueTitleKeys = new Set(qNow.map((t) => deps.normalizeTrackKey(t.artist, t.title)).filter(Boolean));
              const immediateIds = new Set<number>([
                ...sig.recentPlayedIds.slice(-2),
                ...qNow.slice(-2).map((t) => t.id),
              ]);
              const immediateTitleKeys = new Set<string>(
                qNow.slice(-2).map((t) => deps.normalizeTrackKey(t.artist, t.title)).filter(Boolean),
              );
              const knownPrimary = new Map<number, Track>();
              const knownPrimaryKeys = new Set<string>();
              for (const candidate of [...stationState.catalogTracks, ...sig.history, ...qNow]) {
                if (!deps.playable(candidate) || sig.rejectedIds.has(candidate.id)) continue;
                if (!matchArtist(candidate, stationState.artistKey, stationState.userId)) continue;
                const tk = deps.normalizeTrackKey(candidate.artist, candidate.title);
                if (!knownPrimary.has(candidate.id) && (!tk || !knownPrimaryKeys.has(tk))) {
                  knownPrimary.set(candidate.id, candidate);
                  if (tk) knownPrimaryKeys.add(tk);
                }
              }
              if (knownPrimary.size >= 3) {
                const replayPrimary: Track[] = [];
                const replayIds = new Set<number>();
                const replayTitleKeys = new Set<string>();
                for (const candidate of [...stationState.catalogTracks, ...sig.history]) {
                  if (!deps.playable(candidate) || sig.rejectedIds.has(candidate.id)) continue;
                  if (!matchArtist(candidate, stationState.artistKey, stationState.userId)) continue;
                  if (queueIds.has(candidate.id) || immediateIds.has(candidate.id) || unplayedPrimarySeen.has(candidate.id)) {
                    continue;
                  }
                  const tk = deps.normalizeTrackKey(candidate.artist, candidate.title);
                  if (tk && (queueTitleKeys.has(tk) || immediateTitleKeys.has(tk))) continue;
                  if (replayIds.has(candidate.id) || (tk && replayTitleKeys.has(tk))) continue;
                  replayIds.add(candidate.id);
                  if (tk) replayTitleKeys.add(tk);
                  replayPrimary.push(candidate);
                }
                if (replayPrimary.length > 0) {
                  markSource(replayPrimary, stationState.catalogMode === "search" ? "search" : "catalog");
                  seedLists.push(replayPrimary);
                  seedWeights.push(0.55);
                  seedTracks.push(stationState.seed ?? effectiveAnchor ?? replayPrimary[0]!);
                  rankRecentIds = new Set([...recentIds].filter((id) => !replayIds.has(id)));
                  rankRecentTitleKeys = new Set([...recentTitleKeys].filter((tk) => !replayTitleKeys.has(tk)));
                }
              }
            }
          }

          const tailArtists = qNow.slice(-4).map(deps.primaryArtistKey);
          const familiarArtists = new Set(recentHistory.map(deps.primaryArtistKey).filter(Boolean));
          const scoringVersion: AutopilotScoringVersion = deps.getAutopilotScoringVersion?.() ?? "v3";
          const anchorForRules = effectiveAnchor ?? cur;
          const baseRankOpts: RankCandidatesOptions = {
            recentIds: rankRecentIds,
            recentTitleKeys: rankRecentTitleKeys,
            tailArtists,
            skippedArtists: sig.skippedArtists,
            softPenalizedArtists: sig.softPenalizedArtists,
            boostedArtists: sig.boostedArtists,
            penalizedGenreFamilies: sig.penalizedGenreFamilies,
            penalizedTags: sig.penalizedTags,
            keyOf: deps.primaryArtistKey,
            seedIds: seedTracks.map((t) => t.id),
            seedWeights,
            seedTracks,
            likedIds: sig.likedIds,
            familiarArtists,
            rejectedIds: sig.rejectedIds,
            mode: sig.autopilotMode,
            scoringVersion,
            isFirstBatch: stationIsFirstBatch,
            anchorDurationMs: anchorForRules?.durationMs,
            anchorAltered: anchorForRules ? deps.isAlteredVersion(anchorForRules.title) : false,
            preferFullPlayable: true,
            maxPerArtist: 1,
            limit: stationLimit,
            ...(stationState
              ? {
                  stationArtistKey: stationState.artistKey,
                  stationUserId: stationState.userId,
                  stationAutoCount: stationState.autoCount,
                  stationPrimaryCount: stationState.primaryCount,
                  lastPickedWasGuest: stationState.lastPickedWasGuest,
                  lastGuestGlobalSlot: stationState.lastGuestGlobalSlot ?? null,
                }
              : {}),
          };

          const runRank = (lists: Track[][], rankOpts: RankCandidatesOptions): RankedAutopilotCandidate[] => {
            if (deps.rankAutopilotCandidatesDetailed) {
              return deps.rankAutopilotCandidatesDetailed(lists, rankOpts);
            }
            const fallbackSeedIds = (rankOpts.seedIds ?? rankOpts.seedTracks?.map((t) => t.id) ?? []).filter((id) => id > 0);
            return deps.rankAutopilotCandidates(lists, rankOpts).map((track) => ({
              track,
              seedIds: fallbackSeedIds,
              genreFamily: null,
              breakdown: zeroBreakdown(),
            }));
          };

          const runFallbackRank = (items: Track[], rankOpts: RankCandidatesOptions): RankedAutopilotCandidate[] => {
            const playableItems = items.filter(deps.playable);
            if (!playableItems.length) return [];
            if (deps.rankFallbackCandidatesDetailed) {
              return deps.rankFallbackCandidatesDetailed(playableItems, rankOpts);
            }
            return runRank([playableItems], { ...rankOpts, seedWeights: [0] });
          };

          let detailedPicks: RankedAutopilotCandidate[] = [];
          let fallbackStage = "primary";

          // When every remote lookup fails (offline), prefer guaranteed-playable downloaded tracks
          // on disk instead of injecting un-downloaded online likes or spinning on doomed retries.
          const remoteOffline =
            fulfilledCount === 0 && (failedCount > 0 || stationCatalogFailed) && seedLists.length === 0;
          if (remoteOffline && deps.fetchOfflineTracks) {
            const offlinePool = (await deps.fetchOfflineTracks().catch(() => [] as Track[])).filter(deps.playable);
            if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
            if (offlinePool.length > 0) {
              stage = "fallbackOffline";
              fallbackStage = "offline";
              const offlineSeedTracks = seeds
                .map((seed) => trackById.get(seed.id))
                .filter((t): t is Track => !!t);
              const shuffledOffline = deps.shuffled(offlinePool);
              const offlineOpts: RankCandidatesOptions = {
                ...baseRankOpts,
                seedIds: offlineSeedTracks.map((t) => t.id),
                seedTracks: offlineSeedTracks,
                // Zero RRF rank weight so arbitrary storage order never biases offline vibe ranking.
                seedWeights: [0],
                limit: stationLimit,
              };
              detailedPicks = runRank([shuffledOffline], offlineOpts);
              if (!detailedPicks.length) {
                const queueOnlyIds = new Set<number>([...tail.map((t) => t.id), ...sig.recentPlayedIds]);
                const queueOnlyTitleKeys = new Set<string>(
                  tail.map((t) => deps.normalizeTrackKey(t.artist, t.title)).filter(Boolean),
                );
                detailedPicks = runRank([shuffledOffline], {
                  ...offlineOpts,
                  recentIds: queueOnlyIds,
                  recentTitleKeys: queueOnlyTitleKeys,
                  likedIds: sig.autopilotMode === "discovery" ? undefined : sig.likedIds,
                  anchorAltered: true,
                });
              }
              if (!detailedPicks.length) {
                return appendedAny ? { kind: "filled" } : { kind: "stopped", reason: "offlineEmpty" };
              }
            }
          }

          if (!detailedPicks.length && seedLists.length > 0) {
            stage = "rank";
            detailedPicks = runRank(seedLists, baseRankOpts);

            // Stage 1: relax recent history, discovery likes filter, and altered-version filter.
            // `rejectedIds` is NEVER relaxed.
            if (!detailedPicks.length) {
              stage = "fallback1";
              fallbackStage = "stage1";
              const relaxedRecentIds = new Set<number>([
                ...tail.map((t) => t.id),
                ...sig.recentPlayedIds,
                ...sig.history.slice(0, 30).map((t) => t.id),
              ]);
              const relaxedNoHistoryIds = new Set<number>([...tail.map((t) => t.id), ...sig.recentPlayedIds]);
              const relaxedHistoryTitleKeys = new Set<string>(
                tail.map((t) => deps.normalizeTrackKey(t.artist, t.title)).filter(Boolean),
              );
              const discoveryLikedOverride = sig.autopilotMode === "discovery" ? undefined : sig.likedIds;
              detailedPicks = runRank(seedLists, {
                ...baseRankOpts,
                recentIds: relaxedRecentIds,
                likedIds: discoveryLikedOverride,
              });
              if (!detailedPicks.length) {
                detailedPicks = runRank(seedLists, {
                  ...baseRankOpts,
                  recentIds: relaxedNoHistoryIds,
                  recentTitleKeys: relaxedHistoryTitleKeys,
                  likedIds: discoveryLikedOverride,
                });
              }
              if (!detailedPicks.length) {
                detailedPicks = runRank(seedLists, {
                  ...baseRankOpts,
                  recentIds: relaxedNoHistoryIds,
                  recentTitleKeys: relaxedHistoryTitleKeys,
                  likedIds: discoveryLikedOverride,
                  anchorAltered: true,
                });
              }
            }
          }

          // Stage 2: expand seeds (2nd hop) using recent autopilot tracks or older completed tracks.
          if (!detailedPicks.length) {
            const primaryIds = new Set(seeds.map((seed) => seed.id));
            const secondary: Track[] = [];
            const seenSec = new Set<number>();
            const autoSlice = deps.getState().autoFrom >= 0 ? qNow.slice(deps.getState().autoFrom) : [];
            for (const candidate of [
              ...autoSlice.slice().reverse(),
              ...sig.completedTracks.slice().reverse(),
              ...(sig.autopilotCompletedTracks ?? []).slice().reverse(),
            ]) {
              if (deps.isLocalTrack(candidate.id) || candidate.id <= 0) continue;
              if (primaryIds.has(candidate.id) || seenSec.has(candidate.id)) continue;
              seenSec.add(candidate.id);
              secondary.push(candidate);
              if (secondary.length >= 2) break;
            }
            if (secondary.length > 0) {
              stage = "fallback2";
              fallbackStage = "stage2";
              const secSettled = await Promise.allSettled(secondary.map((sec) => deps.fetchRelated(sec.id)));
              if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
              const secLists: Track[][] = [];
              const secWeights: number[] = [];
              const secTracks: Track[] = [];
              for (let i = 0; i < secSettled.length; i++) {
                const res = secSettled[i]!;
                if (res.status !== "fulfilled") continue;
                const list = res.value.filter(deps.playable);
                if (!list.length) continue;
                markSource(list, "related");
                secLists.push(list);
                secWeights.push(0.85);
                secTracks.push(secondary[i]!);
              }
              if (secLists.length > 0) {
                const relaxedSecRecentIds = new Set<number>([...tail.map((t) => t.id), ...sig.recentPlayedIds]);
                const relaxedSecTitleKeys = new Set<string>(
                  tail.map((t) => deps.normalizeTrackKey(t.artist, t.title)).filter(Boolean),
                );
                detailedPicks = runRank(secLists, {
                  ...baseRankOpts,
                  recentIds: relaxedSecRecentIds,
                  recentTitleKeys: relaxedSecTitleKeys,
                  seedIds: secTracks.map((t) => t.id),
                  seedWeights: secWeights,
                  seedTracks: secTracks,
                  likedIds: sig.autopilotMode === "discovery" ? undefined : sig.likedIds,
                  anchorAltered: true,
                });
              }
            }
          }

          // Stage 3: emergency reserve (seed artist tracks when not a label account, then ranked user likes).
          if (!detailedPicks.length) {
            stage = "fallback3";
            fallbackStage = "stage3";
            const reserveSeed =
              seedTracks.find((t) => t.user.id > 0) ??
              (anchorForRules && !deps.isLocalTrack(anchorForRules.id) && anchorForRules.user.id > 0 ? anchorForRules : null);
            const allowReserveUserTracks = !stationState || stationState.userId !== null;
            if (reserveSeed && allowReserveUserTracks) {
              try {
                const artistPage = await deps.fetchUserTracks(reserveSeed.user.id, null);
                if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
                const reserveCandidates = stationState?.artistKey
                  ? artistPage.items.filter((t) => matchArtist(t, stationState.artistKey, stationState.userId))
                  : artistPage.items;
                markSource(reserveCandidates, "catalog");
                detailedPicks = runFallbackRank(reserveCandidates, {
                  ...baseRankOpts,
                  seedIds: [reserveSeed.id],
                  seedTracks: [reserveSeed],
                  seedWeights: [0],
                  likedIds: undefined,
                });
              } catch (err) {
                warn("[topUp]", "fallback3:userTracks", err);
              }
            }
            if (!detailedPicks.length) {
              try {
                const likesPage = await deps.fetchLikes(null);
                if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
                detailedPicks = runFallbackRank(deps.shuffled(likesPage.items), {
                  ...baseRankOpts,
                  seedIds: seedTracks.map((t) => t.id),
                  seedTracks,
                  seedWeights: [0],
                  likedIds: undefined,
                });
                for (const item of detailedPicks) {
                  if (!sourceByTrackId.has(item.track.id)) sourceByTrackId.set(item.track.id, "likes");
                }
              } catch (err) {
                warn("[topUp]", "fallback3:likes", err);
              }
            }
          }

          // Re-verify generation, live rejections, and live queue IDs right before appending so late/parallel
          // responses never restore a track that was rejected or queued while async lookups were in flight.
          if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
          const liveSignals = deps.getSignals();
          const liveQueueIds = new Set(deps.getState().queue.map((t) => t.id));
          const safeDetailedPicks = detailedPicks.filter(
            (item) => deps.playable(item.track) && !liveSignals.rejectedIds.has(item.track.id) && !liveQueueIds.has(item.track.id),
          );

          const picks = safeDetailedPicks.map((item) => item.track);
          const from = deps.getState().queue.length;
          const added = append(picks);
          if (added > 0) {
            appendedAny = true;
            if (liveSignals.softPenalizedArtists && liveSignals.softPenalizedArtists.size > 0) {
              if (deps.decaySoftArtistPenalties) {
                deps.decaySoftArtistPenalties(liveSignals.softPenalizedArtists, added);
              } else {
                decaySoftPenaltiesFallback(liveSignals.softPenalizedArtists, added);
              }
            }
            if (stationState) {
              let primaryAdded = 0;
              let lastGuest = stationState.lastPickedWasGuest;
              let lastGuestSlot =
                stationState.lastGuestGlobalSlot ??
                (stationState.lastPickedWasGuest && stationState.autoCount > 0 ? stationState.autoCount - 1 : null);
              for (let idx = 0; idx < safeDetailedPicks.length; idx++) {
                const item = safeDetailedPicks[idx]!;
                const slot = stationState.autoCount + idx;
                const isPrim = matchArtist(item.track, stationState.artistKey, stationState.userId);
                if (isPrim) primaryAdded++;
                else lastGuestSlot = slot;
                lastGuest = !isPrim;
              }
              commitStation({
                autoCount: stationState.autoCount + added,
                primaryCount: stationState.primaryCount + primaryAdded,
                lastPickedWasGuest: lastGuest,
                lastGuestGlobalSlot: lastGuestSlot,
              });
            }
            if (fallbackStage !== "stage3" || isStation) {
              deps.onAutopilotPicked?.(
                safeDetailedPicks.map((item) => {
                  const pickSource: AutopilotPickSource | undefined =
                    fallbackStage === "offline" ? "offline" : sourceByTrackId.get(item.track.id);
                  let deviationReason = item.stationDeviationReason;
                  if (isStation) {
                    if (fallbackStage === "offline") {
                      deviationReason = "offline_fallback";
                    } else if (stationCatalogFailed && stationState && stationState.catalogTracks.length === 0 && deviationReason) {
                      deviationReason = "catalog_unavailable";
                    }
                  }
                  return {
                    ...item,
                    scoringVersion,
                    ...(pickSource ? { source: pickSource } : {}),
                    ...(deviationReason !== undefined ? { stationDeviationReason: deviationReason } : {}),
                  };
                }),
              );
            }
          }
          if (deps.isDev) {
            debug("[autopilot]", {
              stage: fallbackStage,
              seeds: seeds.map((seed) => seed.id),
              fulfilled: fulfilledCount,
              failed: failedCount,
              empty: emptyCount,
              poolBefore,
              poolAfter: picks.length,
              chosen: added,
            });
          }
          if (!added) {
            if (appendedAny) return { kind: "filled" };
            if (!seedLists.length && detailedPicks.length === 0) {
              return { kind: "failed", reason: fulfilledCount === 0 && failedCount > 0 ? "relatedFailed" : "relatedEmpty" };
            }
            return { kind: "failed", reason: "allFiltered" };
          }
          if (deps.getState().autoFrom < 0) deps.setState({ autoFrom: from });
          idle = 0;
        }
        const finalState = deps.getState();
        const hasCursor =
          finalState.source.kind !== "static" && finalState.source.kind !== "station" && !!finalState.source.cursor;
        if (
          finalState.queue.length - finalState.index <= effectiveAhead() &&
          (finalState.pending.length > 0 || hasCursor || (!appendedAny && nonstopAllowed()))
        ) {
          return { kind: "failed", reason: "guardExhausted" };
        }
        return { kind: "filled" };
      } catch (err) {
        warn("[topUp]", stage, err);
        return { kind: "failed", reason: "error", error: err };
      }
    })();
    activeTopUp = run;
    activeTopUpGen = gen;
    try {
      const outcome = await run;
      lastTopUpOutcome = outcome;
      return outcome;
    } finally {
      if (activeTopUp === run) {
        activeTopUp = null;
        activeTopUpGen = -1;
      }
    }
  }

  const scheduleRetryAttempt = (auto: boolean, attempt: number) => {
    if (retryTimer !== null) {
      deps.clearTimer(retryTimer);
      retryTimer = null;
    }
    if (attempt >= retryDelays.length || !nonstopAllowed()) {
      deps.onStopPaused();
      return;
    }
    const delay = retryDelays[attempt]!;
    const myNonce = ++retryNonce;
    const expectedRebuild = deps.getRebuildGen();
    const expectedStarts = deps.getStartsGen();
    deps.onRetryLoading();
    retryTimer = deps.scheduleTimer(() => {
      retryTimer = null;
      if (
        myNonce !== retryNonce ||
        deps.getRebuildGen() !== expectedRebuild ||
        deps.getStartsGen() !== expectedStarts
      ) {
        return;
      }
      if (!nonstopAllowed()) {
        if (!deps.isRemote()) deps.onStopPaused();
        return;
      }
      void (async () => {
        const outcome = await topUp(true);
        if (
          myNonce !== retryNonce ||
          deps.getRebuildGen() !== expectedRebuild ||
          deps.getStartsGen() !== expectedStarts
        ) {
          return;
        }
        if (!nonstopAllowed()) {
          if (!deps.isRemote()) deps.onStopPaused();
          return;
        }
        const { index, repeat } = deps.getState();
        const next = deps.nextIndex(index, repeat === "all" || !auto);
        if (next >= 0) {
          deps.onStart(next);
          return;
        }
        if (outcome.kind === "failed" && attempt + 1 < retryDelays.length) {
          scheduleRetryAttempt(auto, attempt + 1);
          return;
        }
        deps.onStopPaused();
      })();
    }, delay);
  };

  async function advance(auto: boolean): Promise<void> {
    cancelRetry();
    const myNonce = ++retryNonce;
    const expectedRebuild = deps.getRebuildGen();
    const expectedStarts = deps.getStartsGen();
    const outcome = await topUp(true);
    if (myNonce !== retryNonce || deps.getStartsGen() !== expectedStarts || deps.isRemote()) {
      return;
    }
    if (deps.getRebuildGen() !== expectedRebuild) {
      const s = deps.getState();
      if (deps.nextIndex(s.index, s.repeat === "all" || !auto) < 0) {
        deps.onStopPaused();
      }
      return;
    }
    const { index, repeat } = deps.getState();
    const next = deps.nextIndex(index, repeat === "all" || !auto);
    if (next >= 0) {
      deps.onStart(next);
      return;
    }
    if (outcome.kind === "failed" && nonstopAllowed()) {
      scheduleRetryAttempt(auto, 0);
      return;
    }
    deps.onStopPaused();
  }

  return {
    topUp,
    advance,
    cancelRetry,
    waitForIdle: async () => {
      if (activeTopUp && activeTopUpGen === deps.getRebuildGen()) {
        return activeTopUp;
      }
      return null;
    },
    getLastOutcome: () => lastTopUpOutcome,
    hasActiveRetry: () => retryTimer !== null,
  };
}
