import type { Track } from "@shared/types";
import { AUTOPILOT_REJECTED_TTL_MS, isAlteredVersion, normalizeTrackKey, primaryArtistKey, rankAutopilotCandidatesDetailed } from "@/lib/autopilot";
import { getAutopilotScoringVersion, recordAutopilotPick } from "@/lib/autopilot-telemetry";
import { call } from "@/lib/sky";
import { useLikes } from "@/state/likes";
import { canPlay, inRoom, playbackGeneration, player, recordAutopilotProvenance } from "@/state/player";
import { useSettings } from "@/state/settings";

/** Bumped on each station request so slower lookups never overwrite a newer station or playback action. */
let stationRequest = 0;

/** Start a station: the seed track, then ranked tracks like it; the autopilot keeps it going after that. */
export async function startStation(seed: Track) {
  const req = ++stationRequest;
  const intent = playbackGeneration();
  let related: Track[];
  let stationTracks: Track[];
  try {
    [related, stationTracks] = await Promise.all([
      call("data:related", seed.id),
      call("data:trackStation", seed.id).catch(() => [] as Track[]),
    ]);
  } catch (err) {
    if (req !== stationRequest || playbackGeneration() !== intent) return;
    throw err;
  }
  if (req !== stationRequest || playbackGeneration() !== intent) return;
  void call("history:recordStation", seed).catch(() => undefined);
  const { history, prefs, autopilotRejected } = useSettings.getState();
  const recentHistory = history.slice(0, 150);
  const recentIds = new Set<number>([seed.id, ...recentHistory.map((t) => t.id)]);
  const recentTitleKeys = new Set<string>(
    [seed, ...recentHistory].map((t) => normalizeTrackKey(t.artist, t.title)).filter(Boolean),
  );
  const familiarArtists = new Set(recentHistory.map(primaryArtistKey).filter(Boolean));
  const cutoff = Date.now() - AUTOPILOT_REJECTED_TTL_MS;
  const rejectedIds = new Set<number>(
    (autopilotRejected ?? []).filter((e) => e.at >= cutoff).map((e) => e.id),
  );
  const relatedCandidates = related.filter(canPlay);
  const stationCandidates = stationTracks.filter(canPlay);
  const seedLists: Track[][] = [];
  const seedWeights: number[] = [];
  const seedTracks: Track[] = [];
  if (relatedCandidates.length) {
    seedLists.push(relatedCandidates);
    seedWeights.push(1.1);
    seedTracks.push(seed);
  }
  if (stationCandidates.length) {
    seedLists.push(stationCandidates);
    seedWeights.push(1.15 * 1.1);
    seedTracks.push(seed);
  }
  const scoringVersion = getAutopilotScoringVersion();
  const detailedPicks = seedLists.length
    ? rankAutopilotCandidatesDetailed(seedLists, {
        recentIds,
        recentTitleKeys,
        tailArtists: [primaryArtistKey(seed)],
        skippedArtists: new Map(),
        seedIds: seedTracks.map((t) => t.id),
        seedWeights,
        seedTracks,
        likedIds: useLikes.getState().ids,
        familiarArtists,
        rejectedIds,
        mode: prefs.autopilotMode,
        scoringVersion,
        isFirstBatch: true,
        anchorDurationMs: seed.durationMs,
        anchorAltered: isAlteredVersion(seed.title),
        keyOf: primaryArtistKey,
        preferFullPlayable: true,
        maxPerArtist: 1,
        limit: 12,
      })
    : [];
  const picks = detailedPicks.map((item) => item.track);
  player.playFrom([seed, ...picks], 0, { kind: "station", seedId: seed.id }, { autoFrom: picks.length ? 1 : -1 });
  if (detailedPicks.length && !inRoom()) {
    recordAutopilotProvenance(detailedPicks);
    for (const pick of detailedPicks) {
      recordAutopilotPick({
        trackId: pick.track.id,
        scoringVersion,
        seedIds: pick.seedIds,
        genreFamily: pick.genreFamily,
        breakdown: pick.breakdown,
      });
    }
  }
}
