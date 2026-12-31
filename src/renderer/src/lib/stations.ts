import { isLocalTrack, type AutopilotMode, type Page, type Track } from "@shared/types";
import {
  AUTOPILOT_REJECTED_TTL_MS,
  isAlteredVersion,
  isArtistMatch,
  normalizeTrackKey,
  primaryArtistKey,
  rankAutopilotCandidatesDetailed,
  resolveStationUserId,
} from "@/lib/autopilot";
import { isHidden } from "@/lib/hidden";
import { call } from "@/lib/sky";
import type { TopUpOutcome } from "@/lib/topup-controller";
import { connectActions } from "@/state/connect";
import { useLikes } from "@/state/likes";
import { inRoom, playbackGeneration, player } from "@/state/player";
import { useSettings } from "@/state/settings";

export interface StationStarterDeps {
  playSeed: (seed: Track) => void;
  getGeneration: () => number;
  recordStation?: (seed: Track) => Promise<unknown>;
  fillStation: (seed: Track) => Promise<TopUpOutcome | null>;
  isRemoteMode?: () => boolean;
  playRemoteStation?: (seed: Track, picks: Track[]) => void;
  fetchUserTracks?: (userId: number, cursor: string | null) => Promise<Page<Track>>;
  fetchSearchTracks?: (query: string, cursor: string | null) => Promise<Page<Track>>;
  fetchRelated?: (trackId: number) => Promise<Track[]>;
  fetchTrackStation?: (trackId: number) => Promise<Track[]>;
  playable?: (track: Track) => boolean;
  getAutopilotMode?: () => AutopilotMode;
  getRejectedIds?: () => Set<number>;
  getLikedIds?: () => Set<number>;
}

function isLabelMismatch(items: Track[], stationArtistKey: string): boolean {
  if (items.length === 0) return false;
  let matched = 0;
  for (const item of items) {
    if (isArtistMatch(item, stationArtistKey, null)) matched++;
  }
  if (matched === 0) return true;
  return items.length >= 3 && matched / items.length < 0.25;
}

/**
 * Builds an artist-centered station launcher that starts playing `seed` immediately for local
 * playback (while pre-ranking remote room/Connect stations before dispatch), records station
 * history, and discards late async results whenever a newer station or playback transition begins.
 */
export function createStationStarter(deps: StationStarterDeps) {
  let stationRequest = 0;

  return async function startStation(seed: Track): Promise<TopUpOutcome | null> {
    const req = ++stationRequest;
    void deps.recordStation?.(seed).catch(() => undefined);

    if (!deps.isRemoteMode?.()) {
      deps.playSeed(seed);
      const intent = deps.getGeneration();
      if (req !== stationRequest) return null;
      const outcome = await deps.fillStation(seed);
      if (req !== stationRequest || deps.getGeneration() !== intent) return null;
      return outcome;
    }

    // Remote targets (listening rooms and Connect) receive the full queue at once rather than refilling locally.
    const intent = deps.getGeneration();
    const stationArtistKey = primaryArtistKey(seed) || null;
    let stationUserId = resolveStationUserId(seed, stationArtistKey);
    const artistName = seed.artist.trim() || seed.user.username.trim() || null;
    const isPlayable = deps.playable ?? ((t: Track) => !isHidden(t) && (t.playability === "ok" || t.playability === "preview"));
    const localSeed = isLocalTrack(seed.id);

    let catalogMode: "userTracks" | "search" | null = null;
    let catalogPromise: Promise<Page<Track>> | null = null;
    if (stationUserId !== null && deps.fetchUserTracks) {
      catalogMode = "userTracks";
      catalogPromise = deps.fetchUserTracks(stationUserId, null);
    } else if (artistName && deps.fetchSearchTracks) {
      catalogMode = "search";
      catalogPromise = deps.fetchSearchTracks(artistName, null);
    }

    const relatedPromise = !localSeed && deps.fetchRelated ? deps.fetchRelated(seed.id) : null;
    const stationPromise = !localSeed && deps.fetchTrackStation ? deps.fetchTrackStation(seed.id) : null;

    const [catalogRes, relatedRes, stationRes] = await Promise.all([
      catalogPromise ? Promise.allSettled([catalogPromise]) : Promise.resolve([] as PromiseSettledResult<Page<Track>>[]),
      relatedPromise ? Promise.allSettled([relatedPromise]) : Promise.resolve([] as PromiseSettledResult<Track[]>[]),
      stationPromise ? Promise.allSettled([stationPromise]) : Promise.resolve([] as PromiseSettledResult<Track[]>[]),
    ]);
    if (req !== stationRequest || deps.getGeneration() !== intent) return null;

    let catalogTracks: Track[] = [];
    const catSettled = catalogRes[0];
    if (catSettled?.status === "fulfilled") {
      if (catalogMode === "userTracks" && stationArtistKey && isLabelMismatch(catSettled.value.items, stationArtistKey)) {
        stationUserId = null;
        if (artistName && deps.fetchSearchTracks) {
          try {
            const searchPage = await deps.fetchSearchTracks(artistName, null);
            if (req !== stationRequest || deps.getGeneration() !== intent) return null;
            catalogTracks = searchPage.items.filter(
              (t) => !isLocalTrack(t.id) && isPlayable(t) && isArtistMatch(t, stationArtistKey, null),
            );
          } catch {
            catalogTracks = [];
          }
        }
      } else {
        const uid = catalogMode === "userTracks" ? stationUserId : null;
        catalogTracks = catSettled.value.items.filter(
          (t) => !isLocalTrack(t.id) && isPlayable(t) && (!stationArtistKey || isArtistMatch(t, stationArtistKey, uid)),
        );
      }
    }

    const relSettled = relatedRes[0];
    const relatedTracks =
      relSettled?.status === "fulfilled" ? relSettled.value.filter((t) => !isLocalTrack(t.id) && isPlayable(t)) : [];
    const stSettled = stationRes[0];
    const trackStationTracks =
      stSettled?.status === "fulfilled" ? stSettled.value.filter((t) => !isLocalTrack(t.id) && isPlayable(t)) : [];

    const seedLists: Track[][] = [];
    const seedWeights: number[] = [];
    const seedTracks: Track[] = [];
    if (catalogTracks.length > 0) {
      seedLists.push(catalogTracks);
      seedWeights.push(1.8);
      seedTracks.push(seed);
    }
    if (trackStationTracks.length > 0) {
      seedLists.push(trackStationTracks);
      seedWeights.push(1.15);
      seedTracks.push(seed);
    }
    if (relatedTracks.length > 0) {
      seedLists.push(relatedTracks);
      seedWeights.push(1.0);
      seedTracks.push(seed);
    }

    const seedTitleKey = normalizeTrackKey(seed.artist, seed.title);
    const rejectedIds = deps.getRejectedIds?.() ?? new Set<number>();
    const likedIds = deps.getLikedIds?.();
    const mode = deps.getAutopilotMode?.() ?? "similar";
    const rankOpts = {
      recentIds: new Set([seed.id]),
      recentTitleKeys: new Set(seedTitleKey ? [seedTitleKey] : []),
      tailArtists: [primaryArtistKey(seed)],
      skippedArtists: new Map<string, number>(),
      boostedArtists: new Map<string, number>(),
      keyOf: primaryArtistKey,
      seedIds: seedTracks.map((t) => t.id),
      seedWeights,
      seedTracks,
      likedIds,
      rejectedIds,
      mode,
      scoringVersion: "v3" as const,
      isFirstBatch: true,
      anchorDurationMs: seed.durationMs,
      anchorAltered: isAlteredVersion(seed.title),
      preferFullPlayable: true,
      maxPerArtist: 1,
      limit: 12,
      stationArtistKey,
      stationUserId,
      stationAutoCount: 0,
      stationPrimaryCount: 0,
      lastPickedWasGuest: false,
      lastGuestGlobalSlot: null,
    };

    let ranked = seedLists.length > 0 ? rankAutopilotCandidatesDetailed(seedLists, rankOpts) : [];
    if (ranked.length === 0 && seedLists.length > 0) {
      ranked = rankAutopilotCandidatesDetailed(seedLists, { ...rankOpts, anchorAltered: true });
    }
    const picks = ranked.map((item) => item.track);

    if (req !== stationRequest || deps.getGeneration() !== intent) return null;
    deps.playRemoteStation?.(seed, picks);
    if (picks.length > 0) return { kind: "filled" };
    const relatedFailed =
      relSettled?.status === "rejected" && catalogTracks.length === 0 && trackStationTracks.length === 0;
    return { kind: "failed", reason: relatedFailed ? "relatedFailed" : "relatedEmpty" };
  };
}

function activeRejectedIds(): Set<number> {
  const cutoff = Date.now() - AUTOPILOT_REJECTED_TTL_MS;
  const ids = new Set<number>();
  for (const entry of useSettings.getState().autopilotRejected) {
    if (entry.at >= cutoff) ids.add(entry.id);
  }
  return ids;
}

const runStartStation = createStationStarter({
  playSeed: (seed) => {
    player.playFrom([seed], 0, { kind: "station", seedId: seed.id }, { autoFrom: -1 });
  },
  getGeneration: playbackGeneration,
  recordStation: (seed) => call("history:recordStation", seed),
  fillStation: () => player.fillStation(),
  isRemoteMode: () => inRoom() || connectActions.isRemoteControlling(),
  playRemoteStation: (seed, picks) => {
    player.playFrom([seed, ...picks], 0, { kind: "station", seedId: seed.id }, { autoFrom: picks.length ? 1 : -1 });
  },
  fetchUserTracks: (userId, cursor) => call("data:userTracks", userId, cursor),
  fetchSearchTracks: (query, cursor) => call("data:search", query, "tracks", cursor) as Promise<Page<Track>>,
  fetchRelated: (trackId) => call("data:related", trackId),
  fetchTrackStation: (trackId) => call("data:trackStation", trackId),
  playable: (track) => !isHidden(track) && (track.playability === "ok" || track.playability === "preview"),
  getAutopilotMode: () => useSettings.getState().prefs.autopilotMode,
  getRejectedIds: activeRejectedIds,
  getLikedIds: () => useLikes.getState().ids,
});

/** Start a station: play the seed track immediately, then populate primary-artist & related picks. */
export async function startStation(seed: Track): Promise<TopUpOutcome | null> {
  return runStartStation(seed);
}
