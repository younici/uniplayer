import assert from "node:assert/strict";
import { test } from "node:test";
import type { Playability, Track } from "../../../shared/types.ts";
import {
  applySoftArtistPenalty,
  areAdjacentGenreFamilies,
  classifyGenreFamily,
  classifyTrackGenreFamily,
  decaySoftArtistPenalties,
  detectTrackScript,
  isArtistMatch,
  orderBatchCoherently,
  pickWeightedAutopilotSeeds,
  primaryArtistKey,
  rankAutopilotCandidates,
  rankAutopilotCandidatesDetailed,
  rankFallbackCandidates,
  resolveStationUserId,
  revertSoftArtistPenalty,
  SOFT_ARTIST_PENALTY_DURATION,
} from "./autopilot.ts";
import {
  clearAutopilotTelemetry,
  emptyAutopilotBreakdown,
  getAutopilotTrackDebugSummary,
  recordAutopilotPick,
} from "./autopilot-telemetry.ts";

function makeLcg(seed = 1337): () => number {
  let state = seed >>> 0;
  return () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 0x1_0000_0000;
  };
}

function makeTrack(
  id: number,
  artist: string,
  title: string,
  opts: {
    durationMs?: number;
    playability?: Playability;
    genre?: string | null;
    tags?: string[];
    plays?: number | null;
    likes?: number | null;
  } = {},
): Track {
  return {
    id,
    title,
    artist,
    user: { id: id * 10, username: artist, permalinkUrl: `https://soundcloud.com/u${id}` },
    durationMs: opts.durationMs ?? 180_000,
    artworkUrl: null,
    waveformUrl: null,
    permalinkUrl: `https://soundcloud.com/u${id}/t${id}`,
    playability: opts.playability ?? "ok",
    genre: opts.genre ?? null,
    tags: opts.tags,
    plays: opts.plays ?? 10_000,
    likes: opts.likes ?? 500,
  };
}

test("classifyGenreFamily normalizes SoundCloud genres and treats Other/empty as neutral null", () => {
  assert.equal(classifyGenreFamily(null), null);
  assert.equal(classifyGenreFamily(""), null);
  assert.equal(classifyGenreFamily("Other"), null);
  assert.equal(classifyGenreFamily("none"), null);
  assert.equal(classifyGenreFamily("Unknown"), null);
  assert.equal(classifyGenreFamily("Podcast"), null);

  assert.equal(classifyGenreFamily("Hip-Hop & Rap"), "hiphop");
  assert.equal(classifyGenreFamily("Phonk"), "hiphop");
  assert.equal(classifyGenreFamily("Рэп"), "hiphop");
  assert.equal(classifyGenreFamily("Drum & Bass"), "electronic");
  assert.equal(classifyGenreFamily("Deep House"), "electronic");
  assert.equal(classifyGenreFamily("UK Garage"), "electronic");
  assert.equal(classifyGenreFamily("Indie Rock"), "rock");
  assert.equal(classifyGenreFamily("Shoegaze"), "rock");
  assert.equal(classifyGenreFamily("Metalcore"), "metal");
  assert.equal(classifyGenreFamily("Synthpop"), "pop");
  assert.equal(classifyGenreFamily("K-Pop"), "pop");
  assert.equal(classifyGenreFamily("Dance Pop"), "pop");
  assert.equal(classifyGenreFamily("R&B & Soul"), "rnb");
  assert.equal(classifyGenreFamily("Lo-Fi"), "chill");
  assert.equal(classifyGenreFamily("Chillhop"), "chill");
  assert.equal(classifyGenreFamily("Ambient"), "chill");
  assert.equal(classifyGenreFamily("Bossa Nova"), "jazz");
  assert.equal(classifyGenreFamily("Symphonic"), "classical");
  assert.equal(classifyGenreFamily("Reggaeton"), "latin");
  assert.equal(classifyGenreFamily("Americana"), "country");
  assert.equal(classifyGenreFamily("Dancehall"), "reggae");
  assert.equal(classifyGenreFamily("Anime OST"), "soundtrack");
});

test("v3 calibration prevents any single secondary signal from overtaking top-3 related over rank-35", () => {
  const seed = makeTrack(1, "Seed Artist", "Seed Song", {
    genre: "Hip-Hop",
    tags: ["trap", "dark"],
    durationMs: 180_000,
    plays: 50_000,
    likes: 2_500,
  });

  // Top-3 candidate (rank 2) with NO secondary bonuses at all (neutral genre, no tags, odd duration, unknown plays).
  const top3Plain = makeTrack(101, "Top3 Artist", "Top3 Song", {
    genre: "Other",
    durationMs: 650_000,
    plays: null,
    likes: null,
  });
  const fillers = Array.from({ length: 34 }, (_, i) =>
    makeTrack(200 + i, `Filler ${i}`, `Filler Song ${i}`, { genre: "Other", durationMs: 650_000, plays: null }),
  );

  // Single secondary signal (genre match alone: +0.8, or duration +0.7, or engagement +0.5) must NOT beat top-3.
  const rank35GenreOnly = makeTrack(103, "GenreOnly Artist", "Rank35 GenreOnly", {
    genre: "Trap",
    durationMs: 650_000,
    plays: null,
    likes: null,
  });

  const list = [fillers[0]!, fillers[1]!, top3Plain, ...fillers.slice(2), rank35GenreOnly];
  const ranked = rankAutopilotCandidates([list], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [seed],
    temperature: 0,
    limit: 40,
  });
  assert.ok(ranked.findIndex((t) => t.id === 101) < ranked.findIndex((t) => t.id === 103));

  // Also test pure duration-only and engagement-only signals on rank-35 vs top-3 plain.
  const rank35DurationOnly = makeTrack(104, "Dur Artist", "Rank35 Dur", {
    genre: "Other",
    durationMs: 180_000,
    plays: null,
  });
  const rank35EngagementOnly = makeTrack(105, "Eng Artist", "Rank35 Eng", {
    genre: "Other",
    durationMs: 650_000,
    plays: 10_000_000,
    likes: 1_000_000,
  });
  const ranked2 = rankAutopilotCandidates(
    [[fillers[0]!, fillers[1]!, top3Plain, ...fillers.slice(2), rank35DurationOnly, rank35EngagementOnly]],
    {
      recentIds: new Set(),
      recentTitleKeys: new Set(),
      tailArtists: [],
      skippedArtists: new Map(),
      seedTracks: [seed],
      temperature: 0,
      limit: 40,
    },
  );
  const top3Idx = ranked2.findIndex((t) => t.id === 101);
  assert.ok(top3Idx < ranked2.findIndex((t) => t.id === 104));
  assert.ok(top3Idx < ranked2.findIndex((t) => t.id === 105));
});

test("v3 skip penalty (-4.5 * skippedCount) reliably sinks skipped artists even at rank 0", () => {
  const skippedTop = makeTrack(11, "Skipped Artist", "Top Hit");
  const goodSecond = makeTrack(12, "Good Artist", "Solid Track");
  const filler = makeTrack(13, "Filler Artist", "Filler Track");

  const ranked = rankAutopilotCandidates([[skippedTop, filler, goodSecond]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map([["skipped artist", 1]]),
    temperature: 0,
    limit: 3,
  });
  assert.deepEqual(
    ranked.map((t) => t.id),
    [13, 12, 11],
  );
});

test("v3 hard preview filter excludes preview/drm/blocked when >= limit full tracks exist, else falls back", () => {
  const ok1 = makeTrack(1, "Artist 1", "OK 1", { playability: "ok" });
  const ok2 = makeTrack(2, "Artist 2", "OK 2", { playability: "ok" });
  const previewTop = makeTrack(3, "Artist 3", "Preview Hit", { playability: "preview" });
  const drmTop = makeTrack(4, "Artist 4", "DRM Hit", { playability: "drm" });
  const blockedTop = makeTrack(5, "Artist 5", "Blocked Hit", { playability: "blocked" });

  // limit = 2 and 2 full tracks exist -> preview/drm/blocked completely excluded even if ranked higher.
  const strict = rankAutopilotCandidates([[previewTop, drmTop, blockedTop, ok1, ok2]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    preferFullPlayable: true,
    temperature: 0,
    limit: 2,
  });
  assert.deepEqual(
    strict.map((t) => t.id),
    [1, 2],
  );

  // limit = 4 and only 2 full tracks exist -> falls back to playability score ordering (ok > drm > preview > blocked).
  const fallback = rankAutopilotCandidates([[blockedTop, previewTop, drmTop, ok1, ok2]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    preferFullPlayable: true,
    temperature: 0,
    limit: 4,
  });
  assert.deepEqual(
    fallback.map((t) => t.id),
    [1, 2, 4, 3],
  );
});

test("v3 golden parity vectors: deterministic softmax sampling, capped artist boost, and breakdown", () => {
  const seed1 = makeTrack(100, "Seed One", "Seed Track", { genre: "Trap", tags: ["dark", "808"] });
  const seed2 = makeTrack(101, "Seed Two", "Second Seed", { genre: "Hip-Hop", tags: ["808"] });

  const candidates1 = [
    makeTrack(1, "Artist A", "Track 1", { genre: "Phonk", tags: ["dark"] }),
    makeTrack(2, "Artist B", "Track 2", { genre: "Trap", tags: ["808"] }),
    makeTrack(3, "Artist C", "Track 3", { genre: "Electronic", tags: ["edm"] }),
    makeTrack(4, "Artist D", "Track 4", { genre: "Other" }),
    makeTrack(5, "Artist E", "Track 5", { genre: "Rap", tags: ["dark", "808"] }),
    makeTrack(6, "Artist F", "Track 6", { genre: "Hip Hop" }),
  ];
  const candidates2 = [
    makeTrack(4, "Artist D", "Track 4", { genre: "Other" }),
    makeTrack(5, "Artist E", "Track 5", { genre: "Rap", tags: ["dark", "808"] }),
    makeTrack(7, "Artist G", "Track 7", { genre: "Rock" }),
    makeTrack(8, "Artist H", "Track 8", { genre: "Hip-Hop" }),
  ];

  // Golden Vector 1: greedy argmax (temperature: 0) with boosted Artist C (capped at 2 * 1.2 = +2.4).
  const greedy = rankAutopilotCandidatesDetailed([candidates1, candidates2], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    boostedArtists: new Map([["artist c", 5]]),
    seedTracks: [seed1, seed2],
    seedWeights: [1.2, 1.0],
    temperature: 0,
    limit: 6,
  });
  assert.deepEqual(
    greedy.map((r) => r.track.id),
    [5, 1, 2, 6, 4, 3],
  );
  // Check exact breakdown for track 3 (capped artist boost = 2.4, not 11.0).
  const item3 = greedy.find((r) => r.track.id === 3)!;
  assert.equal(item3.genreFamily, "electronic");
  assert.deepEqual(item3.seedIds, [100]);
  assert.ok(Math.abs(item3.breakdown.artistBoost - 2.4) < 1e-9);
  assert.ok(Math.abs(item3.breakdown.rrf - 1.2 * (42 / 14)) < 1e-9);

  // Check track 5 co-occurrence across both seeds.
  const item5 = greedy.find((r) => r.track.id === 5)!;
  assert.equal(item5.genreFamily, "hiphop");
  assert.deepEqual(item5.seedIds, [100, 101]);
  assert.ok(Math.abs(item5.breakdown.coOccurrence - 1.8) < 1e-9);

  // Golden Vector 2: seeded LCG softmax sampling with default similar temperature (0.38).
  const sampled = rankAutopilotCandidates([candidates1, candidates2], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    boostedArtists: new Map([["artist c", 5]]),
    seedTracks: [seed1, seed2],
    seedWeights: [1.2, 1.0],
    rng: makeLcg(424242),
    limit: 6,
  });
  assert.deepEqual(
    sampled.map((t) => t.id),
    [5, 2, 1, 8, 4, 3],
  );

  // Golden Vector 3: v2 legacy scoring preserves original weights for A/B comparison.
  const legacy = rankAutopilotCandidatesDetailed([candidates1, candidates2], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    boostedArtists: new Map([["artist c", 5]]),
    seedTracks: [seed1, seed2],
    seedWeights: [1.2, 1.0],
    scoringVersion: "v2",
    rng: () => 0,
    limit: 6,
  });
  assert.deepEqual(
    legacy.map((r) => r.track.id),
    [3, 5, 4, 2, 6, 8],
  );
  assert.ok(Math.abs(legacy[0]!.breakdown.artistBoost - 6.6) < 1e-9);
});

test("detectTrackScript inspects title first, falls back to artist only without title letters, and marks >=25% two scripts mixed", () => {
  assert.equal(detectTrackScript("Дико например", "PHARAOH"), "cyrillic");
  assert.equal(detectTrackScript("1999", "PHARAOH"), "latin");
  assert.equal(detectTrackScript("???", "Кино"), "cyrillic");
  assert.equal(detectTrackScript("2026", "123"), "mixed");
  assert.equal(detectTrackScript("Ночь (Remix)", "Artist"), "mixed");
  assert.equal(detectTrackScript("Очень длинное русское название x", "PHARAOH"), "cyrillic");
  assert.equal(detectTrackScript("東京ナイト", "Artist"), "cjk");
  assert.equal(detectTrackScript("밤편지", "IU"), "cjk");
  assert.equal(detectTrackScript("Ελλάδα", "Artist"), "mixed");
});

test("v3 script mismatch, >=70% non-mixed seed rule, popularity gap penalty, and outlier hard gate parity", () => {
  const cyrSeed1 = makeTrack(100, "PHARAOH", "Дико например", { genre: "Trap", tags: ["cloud"], plays: 1_000_000 });
  const cyrSeed2 = makeTrack(101, "Скриптонит", "Положение", { genre: "Hip-Hop", plays: 1_000_000 });
  const cyrSeed3 = makeTrack(102, "Платина", "Бэнтли", { genre: "Rap", plays: 0 });
  const mixedSeed = makeTrack(103, "Mixed", "Ночь Remix", { genre: "Trap", plays: null });
  const latSeed = makeTrack(104, "Travis", "Sicko Mode", { genre: "Trap", plays: 1_000_000 });

  const fillers = Array.from({ length: 20 }, (_, i) =>
    makeTrack(200 + i, `СидАртист ${i}`, `Русский трек ${i}`, { genre: "Trap", plays: 500_000 }),
  );
  // Rank 20+: Latin artist + Russian title -> title is cyrillic, must NOT get penalized or cut.
  const latinArtistRusTitle = makeTrack(301, "BOULEVARD DEPO", "Белый шум", { genre: "Other", plays: 500_000 });
  // Rank 21+: mixed title -> strictly neutral, must NOT get penalized or cut.
  const mixedTitle = makeTrack(302, "Artist M", "Трек Remix", { genre: "Other", plays: 500_000 });
  // Rank 22+: single-seed Latin outlier with no genre/tag match -> MUST be cut when >=70% non-mixed seeds are Cyrillic.
  const latinOutlier = makeTrack(303, "English Band", "Pure English", { genre: "Other", plays: 500_000 });
  // Rank 23+: single-seed Latin with genre-family match -> NOT cut by outlier gate, gets -1.5 scriptPenalty.
  const latinGenreMatch = makeTrack(304, "US Rapper", "Trap Anthem", { genre: "Phonk", plays: 500_000 });
  // Rank 24+: single-seed Latin with tag match -> NOT cut by outlier gate, gets -1.5 scriptPenalty.
  const latinTagMatch = makeTrack(305, "US Cloud", "Cloud Nine", { genre: "Other", tags: ["cloud"], plays: 500_000 });
  // Rank 25+: Cyrillic with massive popularity gap (plays=10 vs median 1_000_000) -> popularityPenalty = -1.5.
  const obscureRus = makeTrack(306, "Ноунейм", "Редкий трек", { genre: "Trap", plays: 10 });
  // Rank 26+: Cyrillic with moderate popularity gap (plays=1_000, gap ~ 3.0) -> popularityPenalty ~ -0.75.
  const midRus = makeTrack(307, "Андер", "Средний трек", { genre: "Trap", plays: 1_000 });

  const list = [
    ...fillers,
    latinArtistRusTitle,
    mixedTitle,
    latinOutlier,
    latinGenreMatch,
    latinTagMatch,
    obscureRus,
    midRus,
  ];

  // Case A: 3 Cyrillic + 1 mixed -> 3/3 = 100% of non-mixed seeds are Cyrillic (>= 70%).
  const resStrict = rankAutopilotCandidatesDetailed([list], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [cyrSeed1, cyrSeed2, cyrSeed3, mixedSeed],
    temperature: 0,
    limit: 30,
  });
  const strictIds = resStrict.map((r) => r.track.id);
  assert.equal(strictIds.includes(301), true);
  assert.equal(strictIds.includes(302), true);
  assert.equal(strictIds.includes(303), false);
  assert.equal(strictIds.includes(304), true);
  assert.equal(strictIds.includes(305), true);

  assert.equal(resStrict.find((r) => r.track.id === 301)!.breakdown.scriptPenalty, 0);
  assert.equal(resStrict.find((r) => r.track.id === 302)!.breakdown.scriptPenalty, 0);
  assert.equal(resStrict.find((r) => r.track.id === 304)!.breakdown.scriptPenalty, -1.5);
  assert.equal(resStrict.find((r) => r.track.id === 305)!.breakdown.scriptPenalty, -1.5);

  const obscureBreakdown = resStrict.find((r) => r.track.id === 306)!.breakdown;
  assert.equal(obscureBreakdown.popularityPenalty, -1.5);
  const midBreakdown = resStrict.find((r) => r.track.id === 307)!.breakdown;
  const expectedMidGap = Math.abs(Math.log10(1_001) - Math.log10(1_000_001));
  assert.ok(Math.abs(midBreakdown.popularityPenalty - -(expectedMidGap - 2.0) * 0.75) < 1e-9);

  // Case B: 2 Cyrillic + 1 Latin -> 2/3 = 66.7% < 70% -> NO dominant script, so latinOutlier is NOT cut and scriptPenalty is 0.
  const resUnder70 = rankAutopilotCandidatesDetailed([list], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [cyrSeed1, cyrSeed2, latSeed],
    temperature: 0,
    limit: 30,
  });
  const under70Outlier = resUnder70.find((r) => r.track.id === 303);
  assert.ok(under70Outlier);
  assert.equal(under70Outlier.breakdown.scriptPenalty, 0);

  // Case C: Non-empty fallback when ALL candidates are outliers -> outlier gate does not empty the pool.
  const allOutliers = Array.from({ length: 22 }, (_, i) =>
    makeTrack(400 + i, `English ${i}`, `English Song ${i}`, { genre: "Other", plays: 500_000 }),
  );
  const resFallback = rankAutopilotCandidatesDetailed([allOutliers], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [cyrSeed1, cyrSeed2, cyrSeed3],
    temperature: 0,
    limit: 5,
  });
  assert.equal(resFallback.length, 5);
  assert.equal(resFallback[0]!.breakdown.scriptPenalty, -1.5);

  // Case D: v2 legacy scoring keeps scriptPenalty = 0, popularityPenalty = 0, and skips outlier gate.
  const resV2 = rankAutopilotCandidatesDetailed([list], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [cyrSeed1, cyrSeed2, cyrSeed3],
    scoringVersion: "v2",
    rng: () => 0,
    limit: 30,
  });
  const v2Outlier = resV2.find((r) => r.track.id === 303);
  assert.ok(v2Outlier);
  assert.equal(v2Outlier.breakdown.scriptPenalty, 0);
  assert.equal(v2Outlier.breakdown.popularityPenalty, 0);
});

test("v3 isFirstBatch halves softmax temperature and orderBatchCoherently chains transitions with cooldown", () => {
  // Part 1: orderBatchCoherently keeps batch[0] first and chains by genre, tags, script, plays, duration, and cooldown.
  const t0 = makeTrack(1, "Alpha", "Track Zero", {
    genre: "Trap",
    tags: ["dark", "808"],
    plays: 100_000,
    durationMs: 180_000,
  });
  const t1Contrast = makeTrack(2, "Beta", "Песня Один", {
    genre: "Classical",
    tags: ["piano"],
    plays: 500,
    durationMs: 420_000,
  });
  const t2SameFamAndTags = makeTrack(3, "Gamma", "Track Two", {
    genre: "Phonk",
    tags: ["dark", "808"],
    plays: 120_000,
    durationMs: 190_000,
  });
  const t3SameFamNoTags = makeTrack(4, "Delta", "Track Three", {
    genre: "Hip-Hop",
    tags: [],
    plays: 150_000,
    durationMs: 200_000,
  });
  const t4SameArtistCooldown = makeTrack(5, "Alpha", "Alpha Encore", {
    genre: "Trap",
    tags: ["dark", "808"],
    plays: 100_000,
    durationMs: 180_000,
  });

  const chained = orderBatchCoherently([t0, t1Contrast, t2SameFamAndTags, t3SameFamNoTags, t4SameArtistCooldown], {
    cooldownWindow: 2,
  });
  // t0 stays first; t4 (same artist Alpha) is held by cooldownWindow=2 until after t2 and t3;
  // t2 (+1.5 fam, +1.0 tags, +0.8 script, +0.6 plays, +0.4 dur = 4.3) precedes t3 (3.3), then t4 beats t1Contrast.
  assert.deepEqual(
    chained.map((t) => t.id),
    [1, 3, 4, 5, 2],
  );

  // Part 2: isFirstBatch halves softmax temperature (0.55 -> 0.275 in similar mode), keeping picks closer to top-ranked.
  const seed = makeTrack(90, "Seed", "Seed Song", { genre: "Other", plays: 10_000 });
  const pool = Array.from({ length: 6 }, (_, i) =>
    makeTrack(10 + i, `Artist ${i}`, `Song ${i}`, { genre: "Other", plays: 10_000 }),
  );
  const laterBatch = rankAutopilotCandidates([pool], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [seed],
    isFirstBatch: false,
    rng: makeLcg(777),
    limit: 4,
  });
  const firstBatch = rankAutopilotCandidates([pool], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [seed],
    isFirstBatch: true,
    rng: makeLcg(777),
    limit: 4,
  });
  assert.deepEqual(
    laterBatch.map((t) => t.id),
    [11, 12, 13, 10],
  );
  assert.deepEqual(
    firstBatch.map((t) => t.id),
    [10, 12, 11, 13],
  );
});

test("Step 2.3: smooth anchor decay, station pinning, profile+fresh mix, 0.75x autopilot completions, and math guards", () => {
  // 1. Smooth anchor decay from 1.1 down to 0.5 floor (never dropped).
  const decayed5 = pickWeightedAutopilotSeeds({
    anchorId: 10,
    tracksPlayedSinceStart: 5,
    profileIds: [10, 11, 12],
    completedIds: [30],
    fallbackId: null,
  });
  assert.equal(decayed5[0]?.id, 10);
  assert.ok(Math.abs(decayed5[0]!.weight - 0.98) < 1e-9);
  assert.deepEqual(
    decayed5.map((s) => s.id),
    [10, 12, 30],
  );
  assert.ok(Math.abs(decayed5[1]!.weight - 1.0) < 1e-9);
  assert.ok(Math.abs(decayed5[2]!.weight - 1.2) < 1e-9);

  const decayedFloor = pickWeightedAutopilotSeeds({
    anchorId: 10,
    tracksPlayedSinceStart: 30,
    profileIds: [10, 11],
    likedSessionIds: [50],
    completedIds: [30],
    fallbackId: null,
  });
  assert.equal(decayedFloor[0]?.id, 10);
  assert.ok(Math.abs(decayedFloor[0]!.weight - 0.5) < 1e-9);
  assert.deepEqual(decayedFloor[1], { id: 11, weight: 1.0 });
  assert.deepEqual(decayedFloor[2], { id: 50, weight: 1.35 });

  // 2. Station seed stays pinned first at 1.1 forever regardless of tracksPlayedSinceStart.
  const stationSeeds = pickWeightedAutopilotSeeds({
    anchorId: 10,
    isStation: true,
    tracksPlayedSinceStart: 50,
    profileIds: [10, 20, 30],
    likedSessionIds: [20],
    completedIds: [],
    autopilotCompletedIds: [40],
    fallbackId: null,
  });
  assert.deepEqual(stationSeeds, [
    { id: 10, weight: 1.1 },
    { id: 30, weight: 1.0 },
    { id: 20, weight: 1.35 },
  ]);

  // 3. Autopilot completions enter at 1.2 * 0.75 = 0.9 when no stronger fresh signal exists.
  const apOnlyFresh = pickWeightedAutopilotSeeds({
    anchorId: 10,
    tracksPlayedSinceStart: 10,
    profileIds: [10, 11, 12],
    completedIds: [],
    autopilotCompletedIds: [40],
    fallbackId: null,
    seedMultipliers: new Map([
      [10, 0.6],
      [12, 5.0], // clamped to 1.6
      [40, 0.05], // clamped to 0.2
    ]),
  });
  assert.equal(apOnlyFresh[0]?.id, 10);
  assert.ok(Math.abs(apOnlyFresh[0]!.weight - 0.78 * 0.6) < 1e-9);
  assert.equal(apOnlyFresh[1]?.id, 12);
  assert.ok(Math.abs(apOnlyFresh[1]!.weight - 1.6) < 1e-9);
  assert.equal(apOnlyFresh[2]?.id, 40);
  assert.ok(Math.abs(apOnlyFresh[2]!.weight - 1.2 * 0.75 * 0.2) < 1e-9);

  // 4. Math guards: NaN rng picks top-scored candidate, and non-finite/negative plays & likes stay finite.
  const badMeta = makeTrack(1, "Alpha", "Song One", { plays: Number.NaN, likes: -10 });
  const goodMeta = makeTrack(2, "Beta", "Song Two", { plays: 5000, likes: 250 });
  const nanRng = rankAutopilotCandidatesDetailed([[goodMeta, badMeta]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    rng: () => Number.NaN,
    limit: 2,
  });
  assert.equal(nanRng[0]?.track.id, 2);
  assert.equal(Number.isFinite(nanRng[1]!.breakdown.total), true);
  assert.equal(nanRng[1]!.breakdown.engagement, 0);
});

test("Step 2.4: penalizedGenreFamilies and penalizedTags reduce v3 genreTag score predictably", () => {
  const seed = makeTrack(100, "Seed", "Seed Song", { genre: "Trap", tags: ["dark"] });
  const trapTrack = makeTrack(1, "Artist A", "Trap Track", { genre: "Phonk", tags: ["Dark", "808"] });
  const houseTrack = makeTrack(2, "Artist B", "House Track", { genre: "Deep House", tags: ["groove"] });

  const penalized = rankAutopilotCandidatesDetailed([[trapTrack, houseTrack]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [seed],
    penalizedGenreFamilies: new Map([["hiphop", 2.0]]), // -min(1.5, 2.0 * 0.6) = -1.2
    penalizedTags: new Map([
      ["Dark", 1.5],
      ["808", 0.5],
    ]), // sumW = 2.0 -> -min(1.0, 2.0 * 0.35) = -0.7
    temperature: 0,
    limit: 2,
  });
  const trapBd = penalized.find((r) => r.track.id === 1)!.breakdown;
  const houseBd = penalized.find((r) => r.track.id === 2)!.breakdown;
  // Trap track had +0.8 (family) + 0.4 (tag match) = +1.2, minus 1.2 (fam penalty) - 0.7 (tag penalty) = -0.7.
  assert.ok(Math.abs(trapBd.genreTag - -0.7) < 1e-9);
  // House (electronic) vs Trap (hiphop) is a hard genre mismatch (-2.2).
  assert.ok(Math.abs(houseBd.genreTag - -2.2) < 1e-9);

  // Capping check: huge penalties cap at -1.5 (genre family) and -1.0 (tags).
  const capped = rankAutopilotCandidatesDetailed([[trapTrack]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [seed],
    penalizedGenreFamilies: new Map([["hiphop", 10.0]]),
    penalizedTags: new Map([["dark", 10.0]]),
    temperature: 0,
    limit: 1,
  });
  // +1.2 - 1.5 - 1.0 = -1.3
  assert.ok(Math.abs(capped[0]!.breakdown.genreTag - -1.3) < 1e-9);
});

test("Step 2.7: getAutopilotTrackDebugSummary formats compact dev tooltip from latest telemetry pick", () => {
  clearAutopilotTelemetry();
  assert.equal(getAutopilotTrackDebugSummary(555), null);

  recordAutopilotPick({
    trackId: 555,
    scoringVersion: "v2",
    seedIds: [10],
    genreFamily: null,
    breakdown: { ...emptyAutopilotBreakdown(), rrf: 1.0, total: 1.0 },
  });
  recordAutopilotPick({
    trackId: 555,
    scoringVersion: "v3",
    seedIds: [101, 202],
    genreFamily: "hiphop",
    breakdown: {
      ...emptyAutopilotBreakdown(),
      rrf: 3.6,
      coOccurrence: 1.8,
      genreTag: 0.8,
      scriptPenalty: 0,
      popularityPenalty: 0,
      total: 5.42,
    },
  });

  assert.equal(
    getAutopilotTrackDebugSummary(555),
    "[v3] score=5.42 (RRF 3.60, co 1.80, genre +0.80, script 0.00, pop 0.00) | genre=hiphop | seeds=101,202",
  );
  clearAutopilotTelemetry();
});

test("Step 2.6: maxSeeds=5 mixes decaying profile and fresh weights with NaN guard and TS-Rust parity", () => {
  // Golden Vector 1: 5 seeds from decayed anchor (0.98), 2 profile tracks (0.95, 0.85), session like (1.35), completion (1.2).
  const full5 = pickWeightedAutopilotSeeds({
    anchorId: 10,
    tracksPlayedSinceStart: 5,
    profileIds: [10, 11, 12, 13, 14],
    likedSessionIds: [50],
    completedIds: [30, 31],
    autopilotCompletedIds: [40, 41],
    fallbackId: null,
    maxSeeds: 5,
  });
  assert.deepEqual(
    full5.map((s) => s.id),
    [10, 14, 50, 13, 31],
  );
  const expectedFullWeights = [0.98, 0.95, 1.35, 0.85, 1.2];
  for (let i = 0; i < expectedFullWeights.length; i++) {
    assert.ok(Math.abs(full5[i]!.weight - expectedFullWeights[i]!) < 1e-9);
  }

  // Golden Vector 2: station pins anchor at 1.1 and fills up to 5 with profile + like + 2 completions.
  const station5 = pickWeightedAutopilotSeeds({
    anchorId: 10,
    isStation: true,
    tracksPlayedSinceStart: 50,
    profileIds: [10, 14],
    likedSessionIds: [50],
    completedIds: [30, 31],
    autopilotCompletedIds: [40],
    fallbackId: null,
    maxSeeds: 5,
  });
  assert.deepEqual(station5, [
    { id: 10, weight: 1.1 },
    { id: 14, weight: 0.95 },
    { id: 50, weight: 1.35 },
    { id: 31, weight: 1.2 },
    { id: 30, weight: 1.0 },
  ]);

  // Golden Vector 3: no fresh signals -> extra profile tracks fill slots 4 & 5 with decaying weights (0.75, 0.65).
  const profileOnly5 = pickWeightedAutopilotSeeds({
    anchorId: 10,
    tracksPlayedSinceStart: 0,
    profileIds: [10, 11, 12, 13, 14],
    completedIds: [],
    fallbackId: null,
    maxSeeds: 5,
  });
  assert.deepEqual(
    profileOnly5.map((s) => s.id),
    [10, 14, 13, 12, 11],
  );
  const expectedProfileWeights = [1.1, 0.95, 0.85, 0.75, 0.65];
  for (let i = 0; i < expectedProfileWeights.length; i++) {
    assert.ok(Math.abs(profileOnly5[i]!.weight - expectedProfileWeights[i]!) < 1e-9);
  }

  // Golden Vector 4: autopilot completions enter at 0.75x (0.9, 0.75).
  const apFresh = pickWeightedAutopilotSeeds({
    anchorId: 10,
    tracksPlayedSinceStart: 0,
    profileIds: [10, 14],
    completedIds: [],
    autopilotCompletedIds: [40, 41],
    fallbackId: null,
    maxSeeds: 5,
  });
  assert.deepEqual(apFresh, [
    { id: 10, weight: 1.1 },
    { id: 14, weight: 0.95 },
    { id: 41, weight: 1.2 * 0.75 },
    { id: 40, weight: 0.75 },
  ]);

  // NaN tracksPlayedSinceStart never produces NaN anchorWeight.
  const nanPlayed = pickWeightedAutopilotSeeds({
    anchorId: 10,
    tracksPlayedSinceStart: Number.NaN,
    anchorStale: true,
    profileIds: [10, 14],
    completedIds: [],
    fallbackId: null,
    maxSeeds: 5,
  });
  assert.equal(nanPlayed[0]?.id, 10);
  assert.equal(nanPlayed[0]?.weight, 0.65);
  assert.equal(Number.isFinite(nanPlayed[0]!.weight), true);
});

test("v3 vibe protection: dedupes same-seed related+station, penalizes hard genre mismatch and viral hubs (Fortuna812/Юпи vs madk1d)", () => {
  // 1. Tag-assisted classification and expanded subgenre rules.
  assert.equal(classifyTrackGenreFamily("Other", ["digicore", "2025"]), "pop");
  assert.equal(classifyTrackGenreFamily(null, ["вичуха", "coldwave"]), "electronic");
  assert.equal(classifyTrackGenreFamily("", ["постпанк", "шугейз"]), "rock");
  assert.equal(classifyTrackGenreFamily("None", ["emo rap", "plugg"]), "hiphop");
  assert.equal(classifyTrackGenreFamily("Podcast", ["hyperpop"]), null);

  // 2. Soft-adjacent symmetry vs hard vibe clash.
  assert.equal(areAdjacentGenreFamilies("electronic", "pop"), true);
  assert.equal(areAdjacentGenreFamilies("pop", "electronic"), true);
  assert.equal(areAdjacentGenreFamilies("rnb", "hiphop"), true);
  assert.equal(areAdjacentGenreFamilies("hiphop", "pop"), false);
  assert.equal(areAdjacentGenreFamilies("hiphop", "rock"), false);
  assert.equal(areAdjacentGenreFamilies("hiphop", "electronic"), false);

  const seedA = makeTrack(1001, "Fortuna812", "glitter glitch", {
    genre: "Other",
    tags: ["hyperpop", "glitchcore", "underground"],
    plays: 15_000,
    likes: 1_200,
  });
  const seedB = makeTrack(1002, "юпи", "осколки", {
    genre: "",
    tags: ["постпанк", "шугейз", "underground"],
    plays: 25_000,
    likes: 2_000,
  });

  // Viral rap track appearing in BOTH related(seedA) and track-station(seedA).
  const madk1dViral = makeTrack(2001, "madk1d", "вирусный рэп", {
    genre: "Hip-Hop & Rap",
    tags: ["plugg"],
    plays: 20_000_000,
    likes: 400_000,
  });
  // Soft-adjacent electronic track (witch house) with shared underground tag.
  const adjacentWitchHouse = makeTrack(2002, "кристалл", "холод", {
    genre: "Witch House",
    tags: ["вичуха", "underground"],
    plays: 18_000,
    likes: 1_500,
  });
  // Tag-classified digicore/hyperpop match from track-station(seedA).
  const sameSeedDigi = makeTrack(2003, "nyx812", "pixel tears", {
    genre: "Other",
    tags: ["digicore", "hyperpop"],
    plays: 12_000,
    likes: 900,
  });
  // Same-script low-rank hard genre mismatch present in BOTH lists for seedA (best rank 18 >= 18).
  const lowRankHardOutlier = makeTrack(2004, "Random Rapper", "Андерграунд бит", {
    genre: "Other",
    tags: ["андеграунд рэп"],
    plays: 20_000,
    likes: 1_000,
  });
  // True co-occurring match across distinct seeds (seedA + seedB) with 3 matching tags (cap 1.2).
  const trueCoMatch = makeTrack(2005, "тени лета", "стекло", {
    genre: "Other",
    tags: ["постпанк", "hyperpop", "underground"],
    plays: 22_000,
    likes: 1_800,
  });

  const relatedFillersA = Array.from({ length: 15 }, (_, i) =>
    makeTrack(3001 + i, `FillerA ${i}`, `ТрекA ${i}`, { genre: "Pop", plays: 20_000, likes: 1_000 }),
  );
  const stationFillersA = Array.from({ length: 17 }, (_, i) =>
    makeTrack(3101 + i, `FillerS ${i}`, `ТрекS ${i}`, { genre: "Pop", plays: 20_000, likes: 1_000 }),
  );

  // List 0 = related(seedA), List 1 = track-station(seedA), List 2 = related(seedB).
  const list0 = [madk1dViral, adjacentWitchHouse, trueCoMatch, ...relatedFillersA, lowRankHardOutlier];
  const list1 = [sameSeedDigi, madk1dViral, ...stationFillersA, lowRankHardOutlier];
  const list2 = [trueCoMatch];

  const ranked = rankAutopilotCandidatesDetailed([list0, list1, list2], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedIds: [1001, 1001, 1002],
    seedWeights: [1.2, 1.38, 1.0],
    seedTracks: [seedA, seedA, seedB],
    temperature: 0,
    limit: 40,
  });

  const ids = ranked.map((r) => r.track.id);
  // Same-script low-rank hard-genre outlier (even across 2 lists of the SAME seedA at rank 18/19) is gated out!
  assert.equal(ids.includes(2004), false);

  // True co-occurring match ranks #1, digicore & witch house outrank viral madk1d.
  assert.equal(ids[0], 2005);
  assert.ok(ids.indexOf(2003) < ids.indexOf(2001));
  assert.ok(ids.indexOf(2002) < ids.indexOf(2001));

  // Verify exact math on madk1dViral (id 2001):
  // - RRF = max(1.2*(42/12), 1.38*(42/13)) + 0.35 = 4.458461538... + 0.35 = 4.808461538...
  // - coOccurrence = 0 (only 1 unique seed: 1001)
  // - genreTag = -2.2 (hard genre mismatch: hiphop vs pop/rock)
  // - popularityPenalty = -min(2.0, ((log10(20_000_001) - median([log10(15_001), log10(25_001)])) - 1.3) * 0.9)
  const madBd = ranked.find((r) => r.track.id === 2001)!.breakdown;
  const expectedMadRrf = 1.38 * (42 / 13) + 0.35;
  const seedMedian = Math.log10(15_001);
  const expectedMadPop = -Math.min(2.0, (Math.log10(20_000_001) - seedMedian - 1.3) * 0.9);
  assert.ok(Math.abs(madBd.rrf - expectedMadRrf) < 1e-9);
  assert.equal(madBd.coOccurrence, 0);
  assert.ok(Math.abs(madBd.genreTag - -2.2) < 1e-9);
  assert.ok(Math.abs(madBd.popularityPenalty - expectedMadPop) < 1e-9);
  assert.equal(madBd.scriptPenalty, 0);

  // Verify trueCoMatch (id 2005): coOccurrence across 2 unique seeds = 1.8, genreTag = 0.8 + 1.2 = 2.0.
  const coBd = ranked.find((r) => r.track.id === 2005)!.breakdown;
  assert.ok(Math.abs(coBd.coOccurrence - 1.8) < 1e-9);
  assert.ok(Math.abs(coBd.genreTag - 2.0) < 1e-9);

  // Verify adjacentWitchHouse (id 2002): soft-adjacent (-0.5) + 1 tag (+0.4) = -0.1.
  const witchBd = ranked.find((r) => r.track.id === 2002)!.breakdown;
  assert.ok(Math.abs(witchBd.genreTag - -0.1) < 1e-9);

  // Verify mode-aware softmaxTopK + tighter default temperatures (similar vs discovery).
  const softmaxPool = Array.from({ length: 12 }, (_, i) =>
    makeTrack(4001 + i, `PoolArtist ${i}`, `PoolSong ${i}`, { genre: "Pop", plays: 20_000 }),
  );
  const similarPicks = rankAutopilotCandidates([softmaxPool], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [seedA],
    mode: "similar",
    rng: () => 0.99,
    limit: 1,
  });
  const discoveryPicks = rankAutopilotCandidates([softmaxPool], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [seedA],
    mode: "discovery",
    rng: () => 0.99,
    limit: 1,
  });
  // With rng=0.99, similar picks within top 6 (rank <= 5), while discovery can reach top 12 (rank > 5).
  assert.ok(similarPicks[0]!.id <= 4006);
  assert.ok(discoveryPicks[0]!.id > 4006);
});

test("softPenalizedArtists helpers: apply, decay 5->0, no unbounded stacking, and undo revert", () => {
  const map = new Map<string, number>();
  applySoftArtistPenalty(map, "madk1d");
  assert.equal(map.get("madk1d"), SOFT_ARTIST_PENALTY_DURATION);

  // Repeated click on the same artist does not stack above 5.
  applySoftArtistPenalty(map, "madk1d");
  assert.equal(map.get("madk1d"), 5);

  decaySoftArtistPenalties(map, 1);
  assert.equal(map.get("madk1d"), 4);

  decaySoftArtistPenalties(map, 3);
  assert.equal(map.get("madk1d"), 1);

  // Re-applying while active refreshes back to 5; undo restores previous remaining (1).
  const prev = map.get("madk1d") ?? 0;
  applySoftArtistPenalty(map, "madk1d");
  assert.equal(map.get("madk1d"), 5);
  revertSoftArtistPenalty(map, "madk1d", prev);
  assert.equal(map.get("madk1d"), 1);

  decaySoftArtistPenalties(map, 1);
  assert.equal(map.has("madk1d"), false);

  // Undo when previously absent deletes the key.
  applySoftArtistPenalty(map, "madk1d");
  revertSoftArtistPenalty(map, "madk1d", 0);
  assert.equal(map.has("madk1d"), false);
});

test("100 paired runs (Fortuna812 + madk1d): softPenalizedArtists suppresses madk1d in first 5 picks, restores at 0, and never hard-bans", () => {
  const seed = makeTrack(1001, "Fortuna812", "glitter glitch", {
    genre: "Pop",
    tags: ["hyperpop", "digicore"],
    plays: 25_000,
    likes: 2_000,
  });

  const candidates = [
    makeTrack(2001, "madk1d", "трек один", { genre: "Pop", tags: ["hyperpop"], plays: 28_000, likes: 2_100 }),
    makeTrack(2002, "nyx812", "pixel dust", { genre: "Pop", tags: ["hyperpop"], plays: 24_000, likes: 1_900 }),
    makeTrack(2003, "yuki812", "chrome heart", { genre: "Pop", tags: ["digicore"], plays: 22_000, likes: 1_800 }),
    makeTrack(2004, "madk1d", "трек два", { genre: "Pop", tags: ["digicore"], plays: 27_000, likes: 2_000 }),
    makeTrack(2005, "kiri", "neon glass", { genre: "Pop", tags: ["hyperpop"], plays: 21_000, likes: 1_700 }),
    makeTrack(2006, "velo", "starlight", { genre: "Pop", tags: ["hyperpop"], plays: 20_000, likes: 1_600 }),
    makeTrack(2007, "sova", "ice echo", { genre: "Pop", tags: ["digicore"], plays: 19_000, likes: 1_500 }),
    makeTrack(2008, "lumi", "soft static", { genre: "Pop", tags: ["hyperpop"], plays: 18_000, likes: 1_400 }),
  ];

  let baselineMadCount = 0;
  let penalizedMadCount = 0;
  let recoveredMadCount = 0;

  for (let run = 0; run < 100; run++) {
    const baseSeed = 10_000 + run * 7919;
    const baseline = rankAutopilotCandidates([candidates], {
      recentIds: new Set(),
      recentTitleKeys: new Set(),
      tailArtists: [],
      skippedArtists: new Map(),
      seedTracks: [seed],
      rng: makeLcg(baseSeed),
      limit: 5,
    });
    baselineMadCount += baseline.filter((t) => primaryArtistKey(t) === "madk1d").length;

    const softMap = new Map<string, number>();
    applySoftArtistPenalty(softMap, "madk1d", 5);
    const penalized = rankAutopilotCandidates([candidates], {
      recentIds: new Set(),
      recentTitleKeys: new Set(),
      tailArtists: [],
      skippedArtists: new Map(),
      softPenalizedArtists: softMap,
      seedTracks: [seed],
      rng: makeLcg(baseSeed),
      limit: 5,
    });
    penalizedMadCount += penalized.filter((t) => primaryArtistKey(t) === "madk1d").length;
    // Input map must not be mutated by ranking.
    assert.equal(softMap.get("madk1d"), 5);

    decaySoftArtistPenalties(softMap, 5);
    assert.equal(softMap.has("madk1d"), false);
    const recovered = rankAutopilotCandidates([candidates], {
      recentIds: new Set(),
      recentTitleKeys: new Set(),
      tailArtists: [],
      skippedArtists: new Map(),
      softPenalizedArtists: softMap,
      seedTracks: [seed],
      rng: makeLcg(baseSeed),
      limit: 5,
    });
    recoveredMadCount += recovered.filter((t) => primaryArtistKey(t) === "madk1d").length;
  }

  assert.ok(
    penalizedMadCount < baselineMadCount,
    `expected madk1d to appear strictly less with soft penalty (${penalizedMadCount} vs ${baselineMadCount})`,
  );
  assert.ok(penalizedMadCount <= Math.floor(baselineMadCount * 0.5));
  assert.equal(recoveredMadCount, baselineMadCount);

  // When NO comparable alternative exists, madk1d remains available (not hard-banned).
  const madOnlyPool = [candidates[0]!, candidates[3]!];
  const fallbackMad = rankAutopilotCandidates([madOnlyPool], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    softPenalizedArtists: new Map([["madk1d", 5]]),
    seedTracks: [seed],
    temperature: 0,
    limit: 2,
  });
  assert.deepEqual(
    fallbackMad.map((t) => t.id),
    [2001, 2004],
  );

  // Fallback helper respects rejectedIds AND softPenalizedArtists (e.g. shuffled likes / offline).
  const fallbackRanked = rankFallbackCandidates([candidates[0]!, candidates[1]!, candidates[2]!, candidates[3]!], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    rejectedIds: new Set([2002]),
    softPenalizedArtists: new Map([["madk1d", 5]]),
    seedTracks: [seed],
    temperature: 0,
    limit: 3,
  });
  assert.equal(fallbackRanked.some((t) => t.id === 2002), false);
  assert.equal(fallbackRanked[0]?.id, 2003);
});

test("isArtistMatch and resolveStationUserId guard against label uploaders and handle collaborations", () => {
  const selfSeed: Track = {
    id: 1,
    title: "glitter",
    artist: "Fortuna812",
    user: { id: 777, username: "Fortuna812", permalinkUrl: "https://soundcloud.com/fortuna812" },
    durationMs: 160_000,
    artworkUrl: null,
    waveformUrl: null,
    permalinkUrl: "https://soundcloud.com/fortuna812/glitter",
    playability: "ok",
  };
  const labelSeed: Track = {
    ...selfSeed,
    id: 2,
    user: { id: 999, username: "Vortex Records", permalinkUrl: "https://soundcloud.com/vortex-records" },
  };

  assert.equal(resolveStationUserId(selfSeed, "fortuna812"), 777);
  assert.equal(resolveStationUserId(labelSeed, "fortuna812"), null);

  // Label uploads by same user.id=999 with different artist names are NEVER treated as Fortuna812.
  const labelOtherArtist: Track = {
    ...labelSeed,
    id: 3,
    title: "Random Song",
    artist: "OtherRapper",
  };
  assert.equal(isArtistMatch(labelOtherArtist, "fortuna812", resolveStationUserId(labelSeed, "fortuna812")), false);
  assert.equal(isArtistMatch(labelOtherArtist, "fortuna812", 999), false);

  // Direct, collaboration artist, and title feat. credits all match Fortuna812.
  const collabArtist: Track = { ...labelOtherArtist, id: 4, artist: "OtherRapper x Fortuna812" };
  const featTitle: Track = { ...labelOtherArtist, id: 5, artist: "OtherRapper", title: "Night (feat. Fortuna812)" };
  const sameAccountAltName: Track = {
    ...selfSeed,
    id: 6,
    artist: "Fortuna812",
    user: { id: 777, username: "Fortuna812", permalinkUrl: "https://soundcloud.com/fortuna812" },
  };
  const friendOnSelfAccount: Track = {
    ...selfSeed,
    id: 7,
    artist: "Completely Different Artist",
  };
  assert.equal(isArtistMatch(collabArtist, "fortuna812", null), true);
  assert.equal(isArtistMatch(featTitle, "fortuna812", null), true);
  assert.equal(isArtistMatch(sameAccountAltName, "fortuna812", 777), true);
  assert.equal(isArtistMatch(friendOnSelfAccount, "fortuna812", 777), false);
});

test("station 9/10 continuous pacing: 12 initial + 4-track batches (30 total), >=27/30 primary, first 3 primary, zero consecutive guests, TS-Rust parity", () => {
  const seed = makeTrack(9000, "Fortuna812", "anchor track", {
    genre: "Pop",
    tags: ["hyperpop", "digicore"],
    plays: 30_000,
    likes: 2_500,
  });

  const fortunaCatalog: Track[] = Array.from({ length: 32 }, (_, i) =>
    makeTrack(100 + i, "Fortuna812", `Fortuna Song ${i}`, {
      genre: "Pop",
      tags: ["hyperpop", "digicore"],
      plays: 25_000,
      likes: 2_000,
    }),
  );
  const worthyGuests: Track[] = Array.from({ length: 10 }, (_, i) =>
    makeTrack(500 + i, `GuestArtist ${i}`, `Guest Song ${i}`, {
      genre: "Pop",
      tags: ["hyperpop", "digicore"],
      plays: 26_000,
      likes: 2_100,
    }),
  );
  const hardMismatchGuest = makeTrack(701, "madk1d", "Hard Rap", {
    genre: "Hip-Hop & Rap",
    tags: ["trap"],
    plays: 20_000_000,
    likes: 300_000,
  });
  const labelUnrelated: Track = {
    ...makeTrack(702, "Label Stranger", "Label Track", { genre: "Pop", tags: ["hyperpop"], plays: 25_000 }),
    user: { id: 999, username: "Vortex Label", permalinkUrl: "https://soundcloud.com/vortex" },
  };
  fortunaCatalog[0] = {
    ...fortunaCatalog[0]!,
    user: { id: 999, username: "Vortex Label", permalinkUrl: "https://soundcloud.com/vortex" },
  };

  const recentIds = new Set<number>([seed.id]);
  const recentTitleKeys = new Set<string>([normalizeTrackKeyHelper(seed)]);
  const tailArtists: string[] = ["fortuna812"];
  const allPicks: Track[] = [];
  const batchSizes = [12, 4, 4, 4, 4, 2];
  let autoCount = 0;
  let primaryCount = 0;
  let lastPickedWasGuest = false;
  const rng = makeLcg(424242);

  for (const batchLimit of batchSizes) {
    const picks = rankAutopilotCandidates([fortunaCatalog, [hardMismatchGuest, labelUnrelated, ...worthyGuests]], {
      recentIds,
      recentTitleKeys,
      tailArtists,
      skippedArtists: new Map(),
      seedIds: [seed.id, seed.id],
      seedWeights: [1.1, 1.05],
      seedTracks: [seed, seed],
      stationArtistKey: "fortuna812",
      stationUserId: null,
      stationAutoCount: autoCount,
      stationPrimaryCount: primaryCount,
      lastPickedWasGuest,
      rng,
      limit: batchLimit,
    });
    assert.equal(picks.length, batchLimit);
    for (const t of picks) {
      allPicks.push(t);
      recentIds.add(t.id);
      const tk = `${t.artist.toLowerCase()}::${t.title.toLowerCase()}`;
      recentTitleKeys.add(tk);
      tailArtists.push(primaryArtistKey(t));
      const isPrimary = isArtistMatch(t, "fortuna812", null);
      autoCount++;
      if (isPrimary) primaryCount++;
      lastPickedWasGuest = !isPrimary;
    }
  }

  assert.equal(allPicks.length, 30);
  // First 3 automatic tracks belong to Fortuna812.
  for (let i = 0; i < 3; i++) {
    assert.equal(isArtistMatch(allPicks[i]!, "fortuna812", null), true);
  }
  // At least 27 of 30 belong to Fortuna812.
  const totalFortuna = allPicks.filter((t) => isArtistMatch(t, "fortuna812", null)).length;
  assert.ok(totalFortuna >= 27, `expected >= 27/30 Fortuna, got ${totalFortuna}`);
  // Zero consecutive guests across all 30 tracks (including batch boundaries).
  for (let i = 1; i < allPicks.length; i++) {
    const prevGuest = !isArtistMatch(allPicks[i - 1]!, "fortuna812", null);
    const curGuest = !isArtistMatch(allPicks[i]!, "fortuna812", null);
    assert.equal(prevGuest && curGuest, false, `consecutive guests at ${i - 1} and ${i}`);
  }
  // Label unrelated track (id 702) was NOT mistaken for Fortuna.
  assert.equal(isArtistMatch(labelUnrelated, "fortuna812", null), false);

  // Assert exact deterministic golden vector for TS-Rust parity.
  assert.deepEqual(
    allPicks.map((t) => t.id),
    [
      101, 100, 105, 103, 500, 109, 102, 104, 110, 108, 501, 112, 106, 115, 113, 111, 107, 120, 116, 114, 503, 117,
      119, 121, 118, 122, 126, 123, 124, 131,
    ],
  );

  // When no worthy guests exist (only hard genre mismatch), pick Fortuna instead of forcing bad guest.
  const allFortunaWhenNoWorthyGuest = rankAutopilotCandidates([fortunaCatalog.slice(0, 12), [hardMismatchGuest]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: ["fortuna812"],
    skippedArtists: new Map(),
    seedTracks: [seed, seed],
    stationArtistKey: "fortuna812",
    temperature: 0,
    limit: 12,
  });
  assert.equal(allFortunaWhenNoWorthyGuest.every((t) => isArtistMatch(t, "fortuna812", null)), true);

  // When primary catalog runs out, fall back gracefully to worthy guests with deviation reason.
  const exhausted = rankAutopilotCandidatesDetailed([fortunaCatalog.slice(0, 2), worthyGuests.slice(0, 4)], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: ["fortuna812"],
    skippedArtists: new Map(),
    seedTracks: [seed, seed],
    stationArtistKey: "fortuna812",
    temperature: 0,
    limit: 5,
  });
  assert.equal(exhausted.length, 5);
  assert.equal(exhausted[0]!.stationDeviationReason, undefined);
  assert.equal(exhausted[1]!.stationDeviationReason, undefined);
  assert.equal(exhausted[2]!.stationDeviationReason, "primary_catalog_exhausted");
  assert.equal(exhausted[3]!.stationDeviationReason, "primary_catalog_exhausted");
  assert.equal(exhausted[4]!.stationDeviationReason, "primary_catalog_exhausted");

  // Discovery mode inside a station prefers unliked Fortuna tracks when >= 9 unliked exist,
  // and still preserves >= 9/10 Fortuna even when nearly all Fortuna tracks are liked.
  const mostlyUnlikedIds = new Set(fortunaCatalog.slice(0, 10).map((t) => t.id));
  const discoveryStation = rankAutopilotCandidates([fortunaCatalog, worthyGuests], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: ["fortuna812"],
    skippedArtists: new Map(),
    seedTracks: [seed, seed],
    likedIds: mostlyUnlikedIds,
    mode: "discovery",
    stationArtistKey: "fortuna812",
    temperature: 0,
    limit: 10,
  });
  const discoveryFortuna = discoveryStation.filter((t) => isArtistMatch(t, "fortuna812", null));
  assert.ok(discoveryFortuna.length >= 9);
  assert.equal(discoveryFortuna.every((t) => !mostlyUnlikedIds.has(t.id)), true);

  const almostAllLiked = new Set(fortunaCatalog.slice(0, 28).map((t) => t.id));
  const discoveryFallbackStation = rankAutopilotCandidates([fortunaCatalog, worthyGuests], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: ["fortuna812"],
    skippedArtists: new Map(),
    seedTracks: [seed, seed],
    likedIds: almostAllLiked,
    mode: "discovery",
    stationArtistKey: "fortuna812",
    temperature: 0,
    limit: 10,
  });
  assert.ok(discoveryFallbackStation.filter((t) => isArtistMatch(t, "fortuna812", null)).length >= 9);

  // Normal (non-station) autopilot retains artist diversity (maxPerArtist + cooldown).
  const normalAutopilot = rankAutopilotCandidates([fortunaCatalog.slice(0, 5), worthyGuests.slice(0, 5)], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [seed, seed],
    temperature: 0,
    limit: 6,
  });
  const normalFortunaCount = normalAutopilot.filter((t) => isArtistMatch(t, "fortuna812", null)).length;
  assert.equal(normalFortunaCount, 1);
});

function normalizeTrackKeyHelper(t: Track): string {
  return `${t.artist.toLowerCase()}::${t.title.toLowerCase()}`;
}

test("station mode cross-batch lastGuestGlobalSlot prevents a second guest in the same 10-track block", () => {
  const seed = makeTrack(9000, "Fortuna812", "anchor track", {
    genre: "Pop",
    tags: ["hyperpop"],
    plays: 30_000,
    likes: 2_500,
  });
  const fortunaCatalog = Array.from({ length: 10 }, (_, i) =>
    makeTrack(100 + i, "Fortuna812", `Fortuna Song ${i}`, {
      genre: "Pop",
      tags: ["hyperpop"],
      plays: 25_000,
      likes: 2_000,
    }),
  );
  const guests = Array.from({ length: 4 }, (_, i) =>
    makeTrack(500 + i, `GuestArtist ${i}`, `Guest Song ${i}`, {
      genre: "Pop",
      tags: ["hyperpop"],
      plays: 50_000,
      likes: 5_000,
    }),
  );

  // Batch ends on primary tracks (lastPickedWasGuest=false), but a guest already appeared at slot 11
  // inside block 1 (slots 10..19). Slots 14..17 must stay primary.
  const sameBlockRefill = rankAutopilotCandidates([fortunaCatalog, guests], {
    recentIds: new Set([seed.id]),
    recentTitleKeys: new Set(),
    tailArtists: ["fortuna812"],
    skippedArtists: new Map(),
    seedTracks: [seed],
    stationArtistKey: "fortuna812",
    stationAutoCount: 14,
    stationPrimaryCount: 13,
    lastPickedWasGuest: false,
    lastGuestGlobalSlot: 11,
    temperature: 0,
    limit: 4,
  });
  assert.equal(sameBlockRefill.length, 4);
  assert.equal(
    sameBlockRefill.every((t) => isArtistMatch(t, "fortuna812", null)),
    true,
    "must not allow a 2nd guest in block 1 (10..19) when lastGuestGlobalSlot=11",
  );

  // Once we reach block 2 (slot 20) and >= 6 slots have elapsed since slot 11, a guest is allowed again.
  const nextBlockRefill = rankAutopilotCandidates([fortunaCatalog, guests], {
    recentIds: new Set([seed.id]),
    recentTitleKeys: new Set(),
    tailArtists: ["fortuna812"],
    skippedArtists: new Map(),
    seedTracks: [seed],
    stationArtistKey: "fortuna812",
    stationAutoCount: 20,
    stationPrimaryCount: 19,
    lastPickedWasGuest: false,
    lastGuestGlobalSlot: 11,
    temperature: 0,
    limit: 4,
  });
  assert.equal(nextBlockRefill.length, 4);
  assert.equal(
    nextBlockRefill.some((t) => !isArtistMatch(t, "fortuna812", null)),
    true,
    "should allow a guest in block 2 once >= 6 slots elapsed since slot 11",
  );
});

test("station mode preferFullPlayable keeps primary preview tracks when guests have ok tracks", () => {
  const seed = makeTrack(9001, "Fortuna812", "anchor track", {
    genre: "Pop",
    tags: ["hyperpop"],
    plays: 30_000,
    likes: 2_500,
  });
  const primaryPreviews = Array.from({ length: 4 }, (_, i) =>
    makeTrack(200 + i, "Fortuna812", `Preview Song ${i}`, {
      playability: "preview",
      genre: "Pop",
      tags: ["hyperpop"],
      plays: 25_000,
      likes: 2_000,
    }),
  );
  const okGuests = Array.from({ length: 10 }, (_, i) =>
    makeTrack(600 + i, `GuestOk ${i}`, `Guest OK ${i}`, {
      playability: "ok",
      genre: "Pop",
      tags: ["hyperpop"],
      plays: 30_000,
      likes: 2_500,
    }),
  );

  const picks = rankAutopilotCandidates([primaryPreviews, okGuests], {
    recentIds: new Set([seed.id]),
    recentTitleKeys: new Set(),
    tailArtists: ["fortuna812"],
    skippedArtists: new Map(),
    seedTracks: [seed],
    stationArtistKey: "fortuna812",
    preferFullPlayable: true,
    temperature: 0,
    limit: 6,
  });

  const primaryPicked = picks.filter((t) => isArtistMatch(t, "fortuna812", null));
  assert.equal(primaryPicked.length, 4, "all 4 primary preview tracks must be retained");
});
