import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { test } from "node:test";
import type { AutopilotMode, Page, Track } from "../../../shared/types.ts";
import {
  SOFT_ARTIST_PENALTY_DURATION,
  applySoftArtistPenalty,
  decaySoftArtistPenalties,
  isAlteredVersion,
  isArtistMatch,
  normalizeTrackKey,
  pickWeightedAutopilotSeeds,
  primaryArtistKey,
  rankAutopilotCandidates,
  rankAutopilotCandidatesDetailed,
  rankFallbackCandidatesDetailed,
  resolveStationUserId,
} from "./autopilot.ts";
import {
  clearAutopilotTelemetry,
  getAutopilotTelemetryEntries,
  recordAutopilotPick,
} from "./autopilot-telemetry.ts";
import { artistKey, spaceBatch } from "./smart-shuffle.ts";
import {
  createTopUpController,
  recomputeStationPacingFromQueue,
  type AutopilotPickTelemetry,
  type AutopilotSignals,
  type StationSessionSignals,
  type TopUpDeps,
  type TopUpState,
} from "./topup-controller.ts";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "@shared/types") return nextResolve(new URL("../../../shared/types.ts", import.meta.url).href, context);
    if (specifier === "@shared/ipc") return nextResolve(new URL("../../../shared/ipc.ts", import.meta.url).href, context);
    if (specifier === "@/lib/topup-controller") return nextResolve(new URL("./topup-controller.ts", import.meta.url).href, context);
    if (specifier === "@/lib/autopilot") return nextResolve(new URL("./autopilot.ts", import.meta.url).href, context);
    if (specifier === "@/lib/hidden") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const isHidden = () => false;",
      };
    }
    if (specifier === "@/lib/sky") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const call = async () => undefined;",
      };
    }
    if (specifier === "@/state/connect") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const connectActions = { isRemoteControlling: () => false };",
      };
    }
    if (specifier === "@/state/likes") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const useLikes = { getState: () => ({ ids: new Set() }) };",
      };
    }
    if (specifier === "@/state/settings") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const useSettings = { getState: () => ({ prefs: { autopilotMode: 'similar' }, autopilotRejected: [] }) };",
      };
    }
    if (specifier === "@/state/player") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const inRoom = () => false; export const playbackGeneration = () => 0; export const player = { playFrom() {}, fillStation: async () => ({ kind: 'filled' }) };",
      };
    }
    return nextResolve(specifier, context);
  },
});

const { createStationStarter } = await import("./stations.ts");

function makeTrack(
  id: number,
  artist = `Artist ${id}`,
  title = `Track ${id}`,
  userId = id,
  username = artist,
  extra: Partial<Track> = {},
): Track {
  return {
    id,
    title,
    artist,
    user: { id: userId, username, permalinkUrl: `https://soundcloud.com/u/${userId}` },
    durationMs: 180_000,
    artworkUrl: null,
    waveformUrl: null,
    permalinkUrl: `https://soundcloud.com/t/${id}`,
    playability: "ok",
    genre: "Hyperpop",
    tags: ["hyperpop", "underground"],
    plays: 25_000,
    likes: 1_500,
    ...extra,
  };
}

function emptyPage(): Page<Track> {
  return { items: [], next: null };
}

function createStationHarness(
  seed: Track,
  overrides: Partial<TopUpDeps> = {},
  initialSignals: Partial<AutopilotSignals> = {},
  isHiddenFn: (t: Track) => boolean = () => false,
) {
  let rebuildGen = 0;
  let startsGen = 0;
  let playGen = 0;
  const playCalls: Track[] = [];
  const recordedStations: Track[] = [];
  const pickedLog: AutopilotPickTelemetry[] = [];

  const artistKeyVal = primaryArtistKey(seed) || null;
  const userIdVal = resolveStationUserId(seed, artistKeyVal);

  const station: StationSessionSignals = {
    seed,
    artistKey: artistKeyVal,
    userId: userIdVal,
    artistName: seed.artist.trim() || seed.user.username.trim() || null,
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
  };

  const state: TopUpState = {
    queue: [seed],
    index: 0,
    source: { kind: "station", seedId: seed.id },
    shuffle: false,
    pending: [],
    autoFrom: -1,
    repeat: "off",
  };

  const signals: AutopilotSignals = {
    anchorTrack: seed,
    tracksPlayedSinceStart: 0,
    sessionProfile: [seed],
    completedTracks: [],
    autopilotCompletedTracks: [],
    likedSessionTracks: [],
    recentPlayedIds: [seed.id],
    history: [],
    likedIds: new Set(),
    skippedArtists: new Map(),
    softPenalizedArtists: new Map(),
    boostedArtists: new Map(),
    rejectedIds: new Set(),
    autopilotEnabled: true,
    autopilotMode: "similar",
    station,
    ...initialSignals,
  };

  const playable = (t: Track | undefined) =>
    !!t && !isHiddenFn(t) && (t.playability === "ok" || t.playability === "preview");

  clearAutopilotTelemetry();

  const deps: TopUpDeps = {
    ahead: 3,
    aheadAuto: 5,
    fill: 20,
    anchorStaleAfter: 10,
    retryDelaysMs: [10, 20],
    isRemote: () => false,
    isStoppedAtEnd: () => false,
    hasHolds: () => false,
    getRebuildGen: () => rebuildGen,
    getStartsGen: () => startsGen,
    getState: () => state,
    setState: (patch) => Object.assign(state, patch),
    getSignals: () => signals,
    updateStation: (patch) => Object.assign(station, patch),
    playable,
    isLocalTrack: (id) => id >= 9_000_000_000_000_000,
    fetchTracks: async () => [],
    fetchPage: async () => emptyPage(),
    fetchSourceIds: async () => [],
    fetchRelated: async () => [],
    fetchTrackStation: async () => [],
    fetchUserTracks: async () => emptyPage(),
    fetchSearchTracks: async () => emptyPage(),
    fetchLikes: async () => emptyPage(),
    fetchOfflineTracks: async () => [],
    resolveLocalSeed: async () => null,
    shuffled: (list) => [...list],
    spaceBatch,
    artistKey,
    primaryArtistKey,
    isArtistMatch,
    normalizeTrackKey,
    isAlteredVersion,
    pickWeightedAutopilotSeeds,
    rankAutopilotCandidates,
    rankAutopilotCandidatesDetailed: (lists, opts) =>
      rankAutopilotCandidatesDetailed(lists, { ...opts, rng: () => 0 }),
    rankFallbackCandidatesDetailed: (tracks, opts) =>
      rankFallbackCandidatesDetailed(tracks, { ...opts, rng: () => 0 }),
    decaySoftArtistPenalties,
    getAutopilotScoringVersion: () => "v3",
    onAutopilotPicked: (picks) => {
      pickedLog.push(...picks);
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
    nextIndex: (from, wrap) => {
      for (let i = from + 1; i < state.queue.length; i++) if (playable(state.queue[i])) return i;
      if (wrap) for (let i = 0; i <= from && i < state.queue.length; i++) if (playable(state.queue[i])) return i;
      return -1;
    },
    onStart: (idx) => {
      startsGen++;
      state.index = idx;
    },
    onRetryLoading: () => {},
    onStopPaused: () => {},
    scheduleTimer: (fn, ms) => Number(setTimeout(fn, ms)),
    clearTimer: (id) => clearTimeout(id),
    ...overrides,
  };

  const controller = createTopUpController(deps);

  const startStation = createStationStarter({
    playSeed: (s) => {
      playGen++;
      rebuildGen++;
      playCalls.push(s);
      state.queue = [s];
      state.index = 0;
      state.source = { kind: "station", seedId: s.id };
      state.autoFrom = -1;
      const ak = primaryArtistKey(s) || null;
      const uid = resolveStationUserId(s, ak);
      Object.assign(station, {
        seed: s,
        artistKey: ak,
        userId: uid,
        artistName: s.artist.trim() || s.user.username.trim() || null,
        catalogTracks: [],
        catalogCursor: null,
        catalogSearchCursor: null,
        catalogLoaded: false,
        catalogExhausted: false,
        catalogMode: uid !== null ? "userTracks" : "search",
        seenCatalogCursors: [],
        autoCount: 0,
        primaryCount: 0,
        lastPickedWasGuest: false,
        lastGuestGlobalSlot: null,
      });
      signals.anchorTrack = s;
      signals.sessionProfile = [s];
      signals.completedTracks = [];
      signals.autopilotCompletedTracks = [];
      signals.likedSessionTracks = [];
      signals.recentPlayedIds = [s.id];
    },
    getGeneration: () => playGen,
    recordStation: async (s) => {
      recordedStations.push(s);
    },
    fillStation: () => controller.topUp(true),
  });

  return {
    startStation,
    controller,
    state,
    signals,
    station,
    playCalls,
    recordedStations,
    pickedLog,
    bumpPlayIntent() {
      playGen++;
      rebuildGen++;
    },
  };
}

test("startStation starts playing seed IMMEDIATELY before IPC promises resolve and survives data:related failure", async () => {
  const seed = makeTrack(1, "Fortuna812", "Glitter", 10);
  const tsTrack = makeTrack(20, "Fortuna812", "TrackStation Pick", 10);
  const catTrack = makeTrack(21, "Fortuna812", "Catalog Pick", 10);

  let releaseCatalog!: () => void;
  const catalogGate = new Promise<void>((r) => {
    releaseCatalog = r;
  });

  const h = createStationHarness(seed, {
    fetchRelated: async () => {
      throw new Error("related network error");
    },
    fetchTrackStation: async () => [tsTrack],
    fetchUserTracks: async () => {
      await catalogGate;
      return { items: [catTrack], next: null };
    },
  });

  const pending = h.startStation(seed);
  // Immediately after invoking startStation (before any IPC resolves), seed is already playing!
  assert.equal(h.playCalls.length, 1);
  assert.equal(h.playCalls[0]?.id, seed.id);
  assert.equal(h.state.queue[0]?.id, seed.id);
  assert.equal(h.recordedStations[0]?.id, seed.id);

  releaseCatalog();
  const outcome = await pending;
  assert.deepEqual(outcome, { kind: "filled" });
  assert.equal(h.state.queue.length, 3);
  assert.equal(h.state.autoFrom, 1);
  assert.ok(h.state.queue.some((t) => t.id === catTrack.id));
  assert.ok(h.state.queue.some((t) => t.id === tsTrack.id));
});

test("Stale station switch discards slower Station A results and never blocks or overwrites Station B", async () => {
  const seedA = makeTrack(1, "Artist A", "Song A", 10);
  const seedB = makeTrack(2, "Artist B", "Song B", 20);
  const catA = makeTrack(101, "Artist A", "Catalog A", 10);
  const catB = makeTrack(201, "Artist B", "Catalog B", 20);

  let releaseA!: () => void;
  const gateA = new Promise<void>((r) => {
    releaseA = r;
  });

  const h = createStationHarness(seedA, {
    fetchRelated: async (id) => {
      if (id === seedA.id) {
        await gateA;
        return [catA];
      }
      return [catB];
    },
    fetchUserTracks: async (uid) => {
      if (uid === seedA.user.id) {
        await gateA;
        return { items: [catA], next: null };
      }
      return { items: [catB], next: null };
    },
  });

  const pA = h.startStation(seedA);
  assert.equal(h.state.queue[0]?.id, seedA.id);

  // User immediately switches to Station B while Station A IPC is still hanging!
  const outB = await h.startStation(seedB);
  assert.deepEqual(outB, { kind: "filled" });
  assert.equal(h.state.queue[0]?.id, seedB.id);
  assert.ok(h.state.queue.some((t) => t.id === catB.id));

  // Now Station A's slow IPC finally resolves. It must be discarded cleanly!
  releaseA();
  const outA = await pA;
  assert.equal(outA, null);
  assert.equal(h.state.queue[0]?.id, seedB.id);
  assert.equal(h.state.queue.some((t) => t.id === catA.id), false, "Station A picks must never pollute Station B");
});

test("30-track long station: >=27/30 Fortuna, first 3 Fortuna, zero consecutive guests across batches, paginated catalog", async () => {
  const seed = makeTrack(1, "Fortuna812", "Glitter Seed", 10);
  const guestTracks = Array.from({ length: 60 }, (_, i) =>
    makeTrack(2000 + i, `Guest ${i}`, `Guest Song ${i}`, 2000 + i),
  );
  const catalogPage1 = Array.from({ length: 14 }, (_, i) =>
    makeTrack(100 + i, "Fortuna812", `Fortuna P1 #${i}`, 10),
  );
  const catalogPage2 = Array.from({ length: 14 }, (_, i) =>
    makeTrack(200 + i, "Fortuna812", `Fortuna P2 #${i}`, 10),
  );
  const catalogPage3 = Array.from({ length: 12 }, (_, i) =>
    makeTrack(300 + i, "Fortuna812", `Fortuna P3 #${i}`, 10),
  );

  const fetchedCursors: Array<string | null> = [];
  const h = createStationHarness(seed, {
    fetchRelated: async () => guestTracks,
    fetchTrackStation: async () => guestTracks.slice(0, 10),
    fetchUserTracks: async (_uid, cursor) => {
      fetchedCursors.push(cursor);
      if (cursor === null) return { items: catalogPage1, next: "p2" };
      if (cursor === "p2") return { items: catalogPage2, next: "p3" };
      if (cursor === "p3") return { items: catalogPage3, next: null };
      return emptyPage();
    },
  });

  // Initial batch (12 tracks)
  const out = await h.startStation(seed);
  assert.deepEqual(out, { kind: "filled" });
  assert.equal(h.state.queue.length, 13, "seed + 12 initial automatic picks");

  // Advance through playback triggering 4-track top-ups until at least 30 automatic picks exist.
  while (h.state.queue.length - 1 < 30) {
    h.state.index = h.state.queue.length - 5;
    h.signals.recentPlayedIds.push(h.state.queue[h.state.index]!.id);
    const stepOut = await h.controller.topUp(true);
    assert.deepEqual(stepOut, { kind: "filled" });
  }

  const auto30 = h.state.queue.slice(1, 31);
  assert.equal(auto30.length, 30);

  const fortunaFlags = auto30.map((t) => isArtistMatch(t, "fortuna812", 10));
  assert.deepEqual(fortunaFlags.slice(0, 3), [true, true, true], "first 3 automatic picks must be Fortuna");

  const fortunaCount = fortunaFlags.filter(Boolean).length;
  assert.ok(fortunaCount >= 27, `expected >= 27 of 30 Fortuna tracks, got ${fortunaCount}`);

  for (let i = 1; i < fortunaFlags.length; i++) {
    assert.equal(
      !fortunaFlags[i - 1] && !fortunaFlags[i],
      false,
      `guests must never appear consecutively (even across batch boundaries) at ${i - 1},${i}`,
    );
  }

  assert.deepEqual(fetchedCursors, [null, "p2", "p3"], "pagination must advance through catalog pages on demand");

  const entries = getAutopilotTelemetryEntries();
  assert.ok(entries.some((e) => e.source === "catalog"));
  assert.ok(entries.some((e) => e.source === "trackStation" || e.source === "related"));
});

test("Label/aggregator uploader triggers search fallback, attributes only confirmed Fortuna tracks, and excludes label spam", async () => {
  const labelUserId = 9999;
  const seed = makeTrack(1, "Fortuna812", "Glitter", labelUserId, "MONOLITH LABEL");
  // Even if seed uploader matched username on a different label account:
  const disguisedSeed = makeTrack(2, "Fortuna812", "Glitter", labelUserId, "Fortuna812");

  const labelSpam = Array.from({ length: 8 }, (_, i) =>
    makeTrack(500 + i, `Other Label Artist ${i}`, `Label Track ${i}`, labelUserId, "Fortuna812"),
  );
  const searchResults = [
    makeTrack(601, "Fortuna812", "Confirmed Search 1", 77, "fan-upload"),
    makeTrack(602, "Random Uploader", "Collab (feat. Fortuna812)", 78, "Random Uploader"),
    makeTrack(603, "Unrelated Artist", "False Positive", 79, "Unrelated Artist"),
  ];

  // Case A: resolveStationUserId detects label immediately -> starts directly in search mode.
  let userTracksCalledA = false;
  const hA = createStationHarness(seed, {
    fetchUserTracks: async () => {
      userTracksCalledA = true;
      return { items: labelSpam, next: null };
    },
    fetchSearchTracks: async (query) => {
      assert.equal(query, "Fortuna812");
      return { items: searchResults, next: null };
    },
  });
  await hA.startStation(seed);
  assert.equal(userTracksCalledA, false, "mismatched uploader username should skip userTracks and use search directly");
  assert.equal(hA.station.catalogMode, "search");
  assert.equal(hA.station.userId, null);
  assert.deepEqual(
    hA.station.catalogTracks.map((t) => t.id),
    [601, 602],
  );
  assert.equal(hA.state.queue.some((t) => t.id === 603), false, "unconfirmed search track must not enter catalog");

  // Case B: uploader username matched, but userTracks page contains label catalog (<25% match) -> switches to search!
  let searchCalledB = false;
  const hB = createStationHarness(disguisedSeed, {
    fetchUserTracks: async () => ({ items: labelSpam, next: null }),
    fetchSearchTracks: async () => {
      searchCalledB = true;
      return { items: searchResults, next: null };
    },
  });
  await hB.startStation(disguisedSeed);
  assert.equal(searchCalledB, true, "label userTracks mismatch must fall back to search");
  assert.equal(hB.station.catalogMode, "search");
  assert.equal(hB.station.userId, null);
  assert.equal(hB.state.queue.some((t) => t.id >= 500 && t.id < 510), false, "label tracks must never be attributed");
  assert.ok(hB.state.queue.some((t) => t.id === 601));
  const entriesB = getAutopilotTelemetryEntries();
  assert.ok(entriesB.some((e) => e.source === "search"));
});

test("Reupload deduplication, unavailable (drm/blocked), and hidden tracks are excluded from station catalog", async () => {
  const seed = makeTrack(1, "Fortuna812", "Glitter", 10);
  const dupSeedReupload = makeTrack(10, "Fortuna812", "Glitter (Slowed + Reverb)", 10);
  const previewUpload = makeTrack(11, "Fortuna812", "Echoes", 10, "Fortuna812", { playability: "preview" });
  const fullReupload = makeTrack(12, "Fortuna812", "Echoes [Remix]", 10, "Fortuna812", { playability: "ok" });
  const drmTrack = makeTrack(13, "Fortuna812", "DRM Locked", 10, "Fortuna812", { playability: "drm" });
  const blockedTrack = makeTrack(14, "Fortuna812", "Blocked", 10, "Fortuna812", { playability: "blocked" });
  const hiddenTrack = makeTrack(15, "Fortuna812", "Hidden Keyword Track", 10);

  const h = createStationHarness(
    seed,
    {
      fetchUserTracks: async () => ({
        items: [dupSeedReupload, previewUpload, fullReupload, drmTrack, blockedTrack, hiddenTrack],
        next: null,
      }),
    },
    {},
    (t) => t.id === hiddenTrack.id,
  );

  await h.startStation(seed);
  const ids = h.state.queue.map((t) => t.id);
  assert.equal(ids.includes(dupSeedReupload.id), false, "reupload of seed must be deduped");
  assert.equal(ids.includes(fullReupload.id), true, "ok reupload of Echoes should win over preview");
  assert.equal(ids.includes(previewUpload.id), false, "duplicate Echoes upload must collapse");
  assert.equal(ids.includes(drmTrack.id), false);
  assert.equal(ids.includes(blockedTrack.id), false);
  assert.equal(ids.includes(hiddenTrack.id), false);
});

test("Small/exhausted catalog fallback order: next page -> non-queued history (no tiny loops, no lifted rejections) -> guests with deviation reason", async () => {
  const seed = makeTrack(1, "Fortuna812", "Song 1", 10);
  const page1Track = makeTrack(2, "Fortuna812", "Song 2", 10);
  const page2Track = makeTrack(3, "Fortuna812", "Song 3", 10);
  const historyTrack = makeTrack(4, "Fortuna812", "Old History Song", 10);
  const rejectedPrimary = makeTrack(5, "Fortuna812", "Explicitly Disliked", 10);
  const guest1 = makeTrack(50, "Юпи", "Guest 1", 50);
  const guest2 = makeTrack(51, "nyx812", "Guest 2", 51);

  const h = createStationHarness(
    seed,
    {
      fetchUserTracks: async (_uid, cursor) => {
        if (cursor === null) return { items: [page1Track], next: "page2" };
        return { items: [page2Track, rejectedPrimary], next: null };
      },
      fetchRelated: async () => [guest1, guest2],
    },
    {
      history: [historyTrack, rejectedPrimary],
      rejectedIds: new Set([rejectedPrimary.id]),
    },
  );

  await h.startStation(seed);
  const pickedIds = h.state.queue.slice(1).map((t) => t.id);
  // 1. Both catalog pages consumed (page1Track, page2Track), 2. non-queued historyTrack replayed,
  // rejectedPrimary NEVER lifted, 3. guests fill remainder with stationDeviationReason recorded!
  assert.ok(pickedIds.includes(page1Track.id), "page 1 track must be picked");
  assert.ok(pickedIds.includes(page2Track.id), "page 2 track must be fetched and picked");
  assert.ok(pickedIds.includes(historyTrack.id), "previously played Fortuna track outside queue is allowed before guests");
  assert.equal(pickedIds.includes(rejectedPrimary.id), false, "explicit rejection must NEVER be lifted");
  assert.ok(pickedIds.includes(guest1.id) && pickedIds.includes(guest2.id), "guests expand after primary exhausted");

  const entries = getAutopilotTelemetryEntries();
  const guestEntries = entries.filter((e) => e.trackId === guest1.id || e.trackId === guest2.id);
  assert.ok(
    guestEntries.every((e) => e.stationDeviationReason === "primary_catalog_exhausted"),
    "deviation reason must be recorded when falling back to guests",
  );

  // Tiny 1-2 track set must NOT loop back-to-back.
  const tinySeed = makeTrack(900, "TinyArtist", "Only One", 900);
  const tinyHistory = makeTrack(901, "TinyArtist", "Only Two", 900);
  const tinyGuest = makeTrack(902, "SimilarGuest", "Guest Track", 902);
  const hTiny = createStationHarness(
    tinySeed,
    {
      fetchUserTracks: async () => emptyPage(),
      fetchRelated: async () => [tinyGuest],
    },
    {
      history: [tinyHistory],
      recentPlayedIds: [tinySeed.id, tinyHistory.id],
    },
  );
  await hTiny.startStation(tinySeed);
  assert.equal(hTiny.state.queue.some((t) => t.id === tinyHistory.id), false, "tiny <=2 track set must not loop");
  assert.equal(hTiny.state.queue[1]?.id, tinyGuest.id);
});

test("Offline station fallback uses downloaded tracks and records source='offline' and stationDeviationReason='offline_fallback'", async () => {
  const seed = makeTrack(1, "Fortuna812", "Glitter", 10);
  const offlineVibe = makeTrack(701, "Юпи", "Offline Vibe", 70);
  const offlineOther = makeTrack(702, "nyx812", "Offline Other", 71);

  const h = createStationHarness(seed, {
    fetchRelated: async () => {
      throw new Error("offline");
    },
    fetchTrackStation: async () => {
      throw new Error("offline");
    },
    fetchUserTracks: async () => {
      throw new Error("offline");
    },
    fetchOfflineTracks: async () => [offlineVibe, offlineOther],
  });

  const out = await h.startStation(seed);
  assert.deepEqual(out, { kind: "filled" });
  assert.ok(h.state.queue.length >= 2);
  const entries = getAutopilotTelemetryEntries();
  assert.ok(entries.length >= 1);
  assert.ok(entries.every((e) => e.source === "offline"));
  assert.ok(entries.every((e) => e.stationDeviationReason === "offline_fallback"));
});

test("Modes (similar, familiar, discovery) preserve Fortuna dominance, and disliking one Fortuna track keeps station locked on Fortuna", async () => {
  const seed = makeTrack(1, "Fortuna812", "Glitter", 10);
  const catalog = Array.from({ length: 15 }, (_, i) =>
    makeTrack(100 + i, "Fortuna812", `Fortuna ${i}`, 10),
  );
  const guests = Array.from({ length: 15 }, (_, i) =>
    makeTrack(300 + i, `Guest ${i}`, `Guest ${i}`, 300 + i),
  );

  for (const mode of ["similar", "familiar", "discovery"] as AutopilotMode[]) {
    const likedIds = new Set(catalog.slice(0, 12).map((t) => t.id));
    const h = createStationHarness(
      seed,
      {
        fetchUserTracks: async () => ({ items: catalog, next: null }),
        fetchRelated: async () => guests,
      },
      {
        autopilotMode: mode,
        likedIds,
      },
    );
    await h.startStation(seed);
    const auto = h.state.queue.slice(1);
    const primaryCount = auto.filter((t) => isArtistMatch(t, "fortuna812", 10)).length;
    assert.ok(primaryCount >= 10, `mode=${mode} must not starve Fortuna (got ${primaryCount}/${auto.length})`);
  }

  // Disliking one Fortuna track (and softly penalizing fortuna812 in normal penalty map) must NOT switch station artist,
  // and recomputeStationPacingFromQueue after refreshAutopilot keeps station anchored on Fortuna812.
  const hDislike = createStationHarness(seed, {
    fetchUserTracks: async () => ({ items: catalog, next: null }),
    fetchRelated: async () => guests,
  });
  await hDislike.startStation(seed);
  const dislikedTrack = hDislike.state.queue[2]!;
  hDislike.signals.rejectedIds.add(dislikedTrack.id);
  applySoftArtistPenalty(hDislike.signals.softPenalizedArtists!, "fortuna812", SOFT_ARTIST_PENALTY_DURATION);
  hDislike.state.queue = hDislike.state.queue.filter((t) => t.id !== dislikedTrack.id);

  // Simulate refreshAutopilot keeping tracks before cut=4 and refilling.
  const pacing = recomputeStationPacingFromQueue(
    hDislike.state.queue,
    hDislike.state.autoFrom,
    4,
    hDislike.station.artistKey,
    hDislike.station.userId,
    () => false,
    isArtistMatch,
  );
  Object.assign(hDislike.station, pacing);
  hDislike.state.queue = hDislike.state.queue.slice(0, 4);
  hDislike.state.index = 2;
  const refillOut = await hDislike.controller.topUp(true, { refresh: true });
  assert.deepEqual(refillOut, { kind: "filled" });
  assert.equal(hDislike.station.artistKey, "fortuna812");
  const refilled = hDislike.state.queue.slice(4);
  assert.ok(refilled.some((t) => isArtistMatch(t, "fortuna812", 10)), "station remains anchored on Fortuna812");
  assert.equal(hDislike.state.queue.some((t) => t.id === dislikedTrack.id), false);
});

test("ingestCatalogPage runs label mismatch guard only on page 1, preserving page-1 catalog and userId on sparse page 2+", async () => {
  const seed = makeTrack(1, "Fortuna812", "Glitter", 10);
  const page1 = Array.from({ length: 4 }, (_, i) =>
    makeTrack(100 + i, "Fortuna812", `Fortuna P1 #${i}`, 10),
  );
  // Page 2 has < 25% match (1 of 5), which must NOT trigger label mismatch or clear page 1 / userId.
  const page2Match = makeTrack(200, "Fortuna812", "Fortuna P2 Match", 10);
  const page2Unrelated = Array.from({ length: 4 }, (_, i) =>
    makeTrack(300 + i, `Other Artist ${i}`, `Repost ${i}`, 300 + i),
  );

  let searchCalled = false;
  const h = createStationHarness(seed, {
    fetchUserTracks: async (_uid, cursor) => {
      if (cursor === null) return { items: page1, next: "p2" };
      if (cursor === "p2") return { items: [page2Match, ...page2Unrelated], next: null };
      return emptyPage();
    },
    fetchSearchTracks: async () => {
      searchCalled = true;
      return emptyPage();
    },
  });

  await h.startStation(seed);
  assert.equal(searchCalled, false, "sparse page 2+ must not switch userTracks to search");
  assert.equal(h.station.userId, 10, "confirmed userId must be preserved");
  assert.equal(h.station.catalogMode, "userTracks");
  const catalogIds = h.station.catalogTracks.map((t) => t.id);
  for (const p1 of page1) assert.ok(catalogIds.includes(p1.id));
  assert.ok(catalogIds.includes(page2Match.id));
  for (const u of page2Unrelated) assert.equal(catalogIds.includes(u.id), false);
});

test("multi-page catalog cursor cycle (A -> B -> A) terminates cleanly on first repeat", async () => {
  const seed = makeTrack(1, "Fortuna812", "Glitter", 10);
  const p1Track = makeTrack(101, "Fortuna812", "Track P1", 10);
  const pATrack = makeTrack(102, "Fortuna812", "Track PA", 10);
  const pBTracks = Array.from({ length: 4 }, (_, i) =>
    makeTrack(103 + i, "Fortuna812", `Track PB #${i}`, 10),
  );

  const fetchedCursors: Array<string | null> = [];
  const h = createStationHarness(seed, {
    fetchUserTracks: async (_uid, cursor) => {
      fetchedCursors.push(cursor);
      if (cursor === null) return { items: [p1Track], next: "A" };
      if (cursor === "A") return { items: [pATrack], next: "B" };
      if (cursor === "B") return { items: pBTracks, next: "A" };
      return emptyPage();
    },
  });

  await h.startStation(seed);
  assert.deepEqual(fetchedCursors, [null, "A", "B"], "cursor 'A' must not be re-fetched on repeat");
  assert.equal(h.station.catalogExhausted, true);
  assert.equal(h.station.catalogCursor, null);
  assert.deepEqual(
    h.station.catalogTracks.map((t) => t.id),
    [101, 102, 103, 104, 105, 106],
  );
});

test("fallback3:userTracks records source='catalog' in station telemetry", async () => {
  const seed = makeTrack(1, "Fortuna812", "Glitter", 10);
  const reserveTrack = makeTrack(401, "Fortuna812", "Reserve Track", 10);

  let userTracksCalls = 0;
  const h = createStationHarness(seed, {
    fetchRelated: async () => [],
    fetchTrackStation: async () => [],
    fetchUserTracks: async () => {
      userTracksCalls++;
      // Initial catalog load yields nothing (exhausted), then fallback3:userTracks fetches reserveTrack.
      if (userTracksCalls === 1) return emptyPage();
      return { items: [reserveTrack], next: null };
    },
  });

  const outcome = await h.startStation(seed);
  assert.deepEqual(outcome, { kind: "filled" });
  assert.ok(h.state.queue.some((t) => t.id === reserveTrack.id));
  const entries = getAutopilotTelemetryEntries();
  const reserveEntry = entries.find((e) => e.trackId === reserveTrack.id);
  assert.ok(reserveEntry, "telemetry entry must exist for fallback3:userTracks pick");
  assert.equal(reserveEntry.source, "catalog");
});

test("remote station start (room or Connect) ranks [seed, ...picks], tolerates data:related failure, and guards stale switches", async () => {
  const seed = makeTrack(1, "Fortuna812", "Glitter", 10);
  const rejected = makeTrack(105, "Fortuna812", "Disliked Fortuna", 10);
  const catalog = [
    ...Array.from({ length: 10 }, (_, i) => makeTrack(100 + i, "Fortuna812", `Fortuna ${i}`, 10)),
    rejected,
  ];
  const stationTracks = [makeTrack(201, "Юпи", "Station Guest", 201)];

  let playSeedCalled = false;
  let fillStationCalled = false;
  let remoteDispatches: Array<{ seed: Track; picks: Track[] }> = [];
  let gen = 0;

  const startRemote = createStationStarter({
    playSeed: () => {
      playSeedCalled = true;
    },
    getGeneration: () => gen,
    fillStation: async () => {
      fillStationCalled = true;
      return { kind: "filled" };
    },
    isRemoteMode: () => true,
    playRemoteStation: (s, picks) => {
      remoteDispatches.push({ seed: s, picks });
    },
    fetchUserTracks: async () => ({ items: catalog, next: null }),
    fetchRelated: async () => {
      throw new Error("related failed");
    },
    fetchTrackStation: async () => stationTracks,
    playable: (t) => t.playability === "ok" || t.playability === "preview",
    getAutopilotMode: () => "similar",
    getRejectedIds: () => new Set([rejected.id]),
  });

  const outcome = await startRemote(seed);
  assert.deepEqual(outcome, { kind: "filled" });
  assert.equal(playSeedCalled, false, "remote station start must not touch local playSeed");
  assert.equal(fillStationCalled, false, "remote station start must not call local fillStation");
  assert.equal(remoteDispatches.length, 1);
  assert.equal(remoteDispatches[0]!.seed.id, seed.id);
  const picks = remoteDispatches[0]!.picks;
  assert.ok(picks.length >= 10 && picks.length <= 12);
  assert.equal(picks.some((t) => t.id === rejected.id), false, "rejected tracks must remain excluded");
  assert.ok(picks.slice(0, 3).every((t) => isArtistMatch(t, "fortuna812", 10)), "first 3 remote picks are primary artist");

  // Label-account fallback to search + isArtistMatch, plus stale request cancellation.
  const labelSeed = makeTrack(2, "Fortuna812", "Glitter 2", 9999, "Fortuna812");
  const labelSpam = Array.from({ length: 5 }, (_, i) => makeTrack(500 + i, `Other ${i}`, `Spam ${i}`, 9999, "Fortuna812"));
  const searchMatched = makeTrack(601, "Fortuna812", "Search Match", 88, "fan-upload");
  const searchUnrelated = makeTrack(602, "Random Artist", "False Positive", 89, "Random Artist");

  let releaseSlow!: () => void;
  const slowGate = new Promise<void>((r) => {
    releaseSlow = r;
  });
  remoteDispatches = [];
  let userTracksCount = 0;

  const startRemoteStale = createStationStarter({
    playSeed: () => {
      playSeedCalled = true;
    },
    getGeneration: () => gen,
    fillStation: async () => {
      fillStationCalled = true;
      return { kind: "filled" };
    },
    isRemoteMode: () => true,
    playRemoteStation: (s, p) => {
      remoteDispatches.push({ seed: s, picks: p });
    },
    fetchUserTracks: async (uid) => {
      userTracksCount++;
      if (uid === seed.user.id) {
        await slowGate;
        return { items: catalog, next: null };
      }
      return { items: labelSpam, next: null };
    },
    fetchSearchTracks: async () => ({ items: [searchMatched, searchUnrelated], next: null }),
    fetchRelated: async () => [],
    fetchTrackStation: async () => [],
  });

  const pSlow = startRemoteStale(seed);
  const outFast = await startRemoteStale(labelSeed);
  assert.deepEqual(outFast, { kind: "filled" });
  assert.equal(userTracksCount, 2);
  assert.equal(remoteDispatches.length, 1);
  assert.equal(remoteDispatches[0]!.seed.id, labelSeed.id);
  assert.deepEqual(
    remoteDispatches[0]!.picks.map((t) => t.id),
    [searchMatched.id],
  );

  // When the slower first station resolves, it is discarded cleanly without calling playRemoteStation.
  releaseSlow();
  assert.equal(await pSlow, null);
  assert.equal(remoteDispatches.length, 1);

  // Playback transition (getGeneration() bump) mid-flight also discards remote station results.
  let releaseGenSlow!: () => void;
  const genGate = new Promise<void>((r) => {
    releaseGenSlow = r;
  });
  const startGenGuarded = createStationStarter({
    playSeed: () => {
      playSeedCalled = true;
    },
    getGeneration: () => gen,
    fillStation: async () => {
      fillStationCalled = true;
      return { kind: "filled" };
    },
    isRemoteMode: () => true,
    playRemoteStation: (s, p) => {
      remoteDispatches.push({ seed: s, picks: p });
    },
    fetchUserTracks: async () => {
      await genGate;
      return { items: catalog, next: null };
    },
    fetchRelated: async () => [],
    fetchTrackStation: async () => [],
  });
  const pGen = startGenGuarded(seed);
  gen++;
  releaseGenSlow();
  assert.equal(await pGen, null);
  assert.equal(remoteDispatches.length, 1);
});
