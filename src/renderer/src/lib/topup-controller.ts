import type { RepeatMode } from "@shared/ipc";
import type { AutopilotMode, Page, QueueSource, Track } from "@shared/types";
import type { AutopilotScoreBreakdown, AutopilotScoringVersion } from "./autopilot-telemetry";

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
  boostedArtists: Map<string, number>;
  rejectedIds: Set<number>;
  seedMultipliers?: Map<number, number>;
  penalizedGenreFamilies?: Map<string, number>;
  penalizedTags?: Map<string, number>;
  autopilotEnabled: boolean;
  autopilotMode: AutopilotMode;
}

/** Structural subset of `rankAutopilotCandidates` options injected from `@/lib/autopilot`. */
export interface RankCandidatesOptions {
  recentIds: Set<number>;
  recentTitleKeys: Set<string>;
  tailArtists: string[];
  skippedArtists: Map<string, number>;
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
}

/** Detailed pick metadata passed to telemetry when Autopilot selects candidates. */
export interface AutopilotPickTelemetry {
  track: Track;
  scoringVersion: AutopilotScoringVersion;
  seedIds: number[];
  genreFamily: string | null;
  breakdown: AutopilotScoreBreakdown;
}

/** Detailed output shape returned by `rankAutopilotCandidatesDetailed`. */
export interface RankedAutopilotCandidate {
  track: Track;
  seedIds: number[];
  genreFamily: string | null;
  breakdown: AutopilotScoreBreakdown;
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
  playable: (t: Track | undefined) => boolean;
  isLocalTrack: (id: number) => boolean;
  fetchTracks: (ids: number[]) => Promise<Track[]>;
  fetchPage: (source: TopUpSource) => Promise<Page<Track> | null>;
  fetchSourceIds: (source: TopUpSource) => Promise<number[]>;
  fetchRelated: (trackId: number) => Promise<Track[]>;
  fetchTrackStation?: (trackId: number) => Promise<Track[]>;
  fetchUserTracks: (userId: number, cursor: string | null) => Promise<Page<Track>>;
  fetchLikes: (cursor: string | null) => Promise<Page<Track>>;
  fetchOfflineTracks?: () => Promise<Track[]>;
  resolveLocalSeed: (track: Track) => Promise<Track | null>;
  shuffled: <T>(list: T[]) => T[];
  spaceBatch: <T>(batch: T[], tailKeys: string[], keyOf: (item: T) => string) => T[];
  artistKey: (track: Track) => string;
  primaryArtistKey: (track: Track) => string;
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
  getLastOutcome: () => TopUpOutcome | null;
  hasActiveRetry: () => boolean;
}

const DEFAULT_RETRY_DELAYS_MS = [1500, 4000, 8000];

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
  artistBoost: 0,
  total: 0,
});

/**
 * Coordinates queue lookahead refilling (`topUp`) and track advancement (`advance`) with
 * explicit diagnostic outcomes, warning logs, and cancellable backoff retries.
 */
export function createTopUpController(deps: TopUpDeps): TopUpController {
  let activeTopUp: Promise<TopUpOutcome> | null = null;
  let lastTopUpOutcome: TopUpOutcome | null = null;
  let retryTimer: number | null = null;
  let retryNonce = 0;
  const retryDelays = deps.retryDelaysMs ?? DEFAULT_RETRY_DELAYS_MS;
  const aheadAuto = deps.aheadAuto ?? deps.ahead;
  const warn = deps.warn ?? ((...args: unknown[]) => console.warn(...args));
  const debug = deps.debug ?? ((...args: unknown[]) => console.debug(...args));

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

  async function topUp(force = false, opts?: { refresh?: boolean }): Promise<TopUpOutcome> {
    if (deps.isRemote()) {
      const outcome: TopUpOutcome = { kind: "stopped", reason: "remote" };
      lastTopUpOutcome = outcome;
      return outcome;
    }
    let lastAwaited: TopUpOutcome | null = null;
    while (activeTopUp) {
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
    const run = (async (): Promise<TopUpOutcome> => {
      const gen = deps.getRebuildGen();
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
          if (s.repeat === "all") {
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
          if (!sig.autopilotEnabled && s.source.kind !== "station") {
            return { kind: "stopped", reason: "autopilotOff" };
          }
          const cur = s.queue[s.index] ?? null;
          const hasScSignal =
            (!!sig.anchorTrack && !deps.isLocalTrack(sig.anchorTrack.id)) ||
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
            anchorId: sig.anchorTrack && !deps.isLocalTrack(sig.anchorTrack.id) ? sig.anchorTrack.id : null,
            anchorStale: sig.tracksPlayedSinceStart >= deps.anchorStaleAfter,
            tracksPlayedSinceStart: sig.tracksPlayedSinceStart,
            isStation: s.source.kind === "station",
            profileIds: (sig.sessionProfile ?? []).map((t) => t.id).filter((id) => !deps.isLocalTrack(id)),
            likedSessionIds: sig.likedSessionTracks.map((t) => t.id).filter((id) => !deps.isLocalTrack(id)),
            completedIds: sig.completedTracks.map((t) => t.id).filter((id) => !deps.isLocalTrack(id)),
            autopilotCompletedIds: (sig.autopilotCompletedTracks ?? []).map((t) => t.id).filter((id) => !deps.isLocalTrack(id)),
            fallbackId: fallbackSeedTrack && !deps.isLocalTrack(fallbackSeedTrack.id) ? fallbackSeedTrack.id : null,
            seedMultipliers: sig.seedMultipliers,
            maxSeeds: 5,
          });
          if (!seeds.length) return { kind: "stopped", reason: "noSeeds" };
          const trackById = new Map<number, Track>();
          if (sig.anchorTrack && !deps.isLocalTrack(sig.anchorTrack.id)) trackById.set(sig.anchorTrack.id, sig.anchorTrack);
          for (const t of sig.sessionProfile ?? []) if (!deps.isLocalTrack(t.id)) trackById.set(t.id, t);
          for (const t of sig.likedSessionTracks) if (!deps.isLocalTrack(t.id)) trackById.set(t.id, t);
          for (const t of sig.completedTracks) if (!deps.isLocalTrack(t.id)) trackById.set(t.id, t);
          for (const t of sig.autopilotCompletedTracks ?? []) if (!deps.isLocalTrack(t.id)) trackById.set(t.id, t);
          if (fallbackSeedTrack && !deps.isLocalTrack(fallbackSeedTrack.id)) trackById.set(fallbackSeedTrack.id, fallbackSeedTrack);

          const stationSeeds: { id: number; weight: number }[] = [];
          if (deps.fetchTrackStation) {
            const validSeeds = seeds.filter((seed) => trackById.has(seed.id));
            let primary: { id: number; weight: number } | undefined;
            if (s.source.kind === "station") {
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

          stage = "related";
          const fetchStation = deps.fetchTrackStation;
          const [settled, stationSettled] = await Promise.all([
            Promise.allSettled(seeds.map((seed) => deps.fetchRelated(seed.id))),
            fetchStation && stationSeeds.length > 0
              ? Promise.allSettled(stationSeeds.map((seed) => fetchStation(seed.id)))
              : Promise.resolve([] as PromiseSettledResult<Track[]>[]),
          ]);
          if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
          const seedLists: Track[][] = [];
          const seedWeights: number[] = [];
          const seedTracks: Track[] = [];
          let fulfilledCount = 0;
          let failedCount = 0;
          let emptyCount = 0;
          let poolBefore = 0;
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
            seedLists.push(list);
            seedWeights.push(seeds[i]!.weight);
            seedTracks.push(seedTrack);
          }
          for (let i = 0; i < stationSettled.length; i++) {
            const res = stationSettled[i];
            const stationSeed = stationSeeds[i];
            if (!res || !stationSeed || res.status !== "fulfilled") continue;
            const list = res.value.filter(deps.playable);
            poolBefore += list.length;
            const seedTrack = trackById.get(stationSeed.id);
            if (!list.length || !seedTrack) continue;
            const stationWeight = Math.min(2.0, Math.max(0.2, stationSeed.weight * 1.15));
            seedLists.push(list);
            seedWeights.push(stationWeight);
            seedTracks.push(seedTrack);
          }
          const recentHistory = sig.history.slice(0, 200);
          const qNow = deps.getState().queue;
          const tail = qNow.slice(-200);
          const recentIds = new Set<number>([...tail.map((t) => t.id), ...sig.recentPlayedIds, ...recentHistory.map((t) => t.id)]);
          const recentTitleKeys = new Set<string>(
            [...tail, ...recentHistory].map((t) => deps.normalizeTrackKey(t.artist, t.title)).filter(Boolean),
          );
          const tailArtists = qNow.slice(-4).map(deps.primaryArtistKey);
          const familiarArtists = new Set(recentHistory.map(deps.primaryArtistKey).filter(Boolean));
          const scoringVersion: AutopilotScoringVersion = deps.getAutopilotScoringVersion?.() ?? "v3";
          const anchorForRules = sig.anchorTrack ?? cur;
          const baseRankOpts: RankCandidatesOptions = {
            recentIds,
            recentTitleKeys,
            tailArtists,
            skippedArtists: sig.skippedArtists,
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
            isFirstBatch: s.autoFrom < 0,
            anchorDurationMs: anchorForRules?.durationMs,
            anchorAltered: anchorForRules ? deps.isAlteredVersion(anchorForRules.title) : false,
            preferFullPlayable: true,
            maxPerArtist: 1,
            limit: 4,
          };

          const runRank = (lists: Track[][], opts: RankCandidatesOptions): RankedAutopilotCandidate[] => {
            if (deps.rankAutopilotCandidatesDetailed) {
              return deps.rankAutopilotCandidatesDetailed(lists, opts);
            }
            const fallbackSeedIds = (opts.seedIds ?? opts.seedTracks?.map((t) => t.id) ?? []).filter((id) => id > 0);
            return deps.rankAutopilotCandidates(lists, opts).map((track) => ({
              track,
              seedIds: fallbackSeedIds,
              genreFamily: null,
              breakdown: zeroBreakdown(),
            }));
          };

          let detailedPicks: RankedAutopilotCandidate[] = [];
          let fallbackStage = "primary";

          // When every remote related lookup fails (offline), prefer guaranteed-playable downloaded tracks
          // on disk instead of injecting un-downloaded online likes or spinning on doomed retries.
          const remoteOffline = fulfilledCount === 0 && failedCount > 0 && seedLists.length === 0;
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
                limit: 4,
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
            const primaryIds = new Set(seeds.map((s) => s.id));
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

          // Stage 3: emergency reserve (seed artist tracks, then shuffled user likes).
          if (!detailedPicks.length) {
            stage = "fallback3";
            fallbackStage = "stage3";
            const reserveSeed =
              seedTracks.find((t) => t.user.id > 0) ??
              (anchorForRules && !deps.isLocalTrack(anchorForRules.id) && anchorForRules.user.id > 0 ? anchorForRules : null);
            const filterReserve = (items: Track[]) =>
              items.filter((t) => deps.playable(t) && !recentIds.has(t.id) && !sig.rejectedIds.has(t.id));
            if (reserveSeed) {
              try {
                const artistPage = await deps.fetchUserTracks(reserveSeed.user.id, null);
                if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
                detailedPicks = filterReserve(artistPage.items)
                  .slice(0, 4)
                  .map((track) => ({
                    track,
                    seedIds: [reserveSeed.id],
                    genreFamily: null,
                    breakdown: zeroBreakdown(),
                  }));
              } catch (err) {
                warn("[topUp]", "fallback3:userTracks", err);
              }
            }
            if (!detailedPicks.length) {
              try {
                const likesPage = await deps.fetchLikes(null);
                if (gen !== deps.getRebuildGen()) return { kind: "stopped", reason: "rebuilt" };
                detailedPicks = deps
                  .shuffled(filterReserve(likesPage.items))
                  .slice(0, 4)
                  .map((track) => ({
                    track,
                    seedIds: [],
                    genreFamily: null,
                    breakdown: zeroBreakdown(),
                  }));
              } catch (err) {
                warn("[topUp]", "fallback3:likes", err);
              }
            }
          }

          const picks = detailedPicks.map((item) => item.track);
          const from = deps.getState().queue.length;
          const added = append(picks);
          if (added > 0) {
            appendedAny = true;
            if (fallbackStage !== "stage3") {
              deps.onAutopilotPicked?.(
                detailedPicks
                  .filter((item) => deps.playable(item.track))
                  .map((item) => ({ ...item, scoringVersion })),
              );
            }
          }
          if (deps.isDev) {
            debug("[autopilot]", {
              stage: fallbackStage,
              seeds: seeds.map((s) => s.id),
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
            if (!seedLists.length) {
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
    try {
      const outcome = await run;
      lastTopUpOutcome = outcome;
      return outcome;
    } finally {
      if (activeTopUp === run) activeTopUp = null;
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
    getLastOutcome: () => lastTopUpOutcome,
    hasActiveRetry: () => retryTimer !== null,
  };
}
