import assert from "node:assert/strict";
import { test } from "node:test";
import type { Playability, Track } from "../../../shared/types.ts";
import {
  classifyGenreFamily,
  rankAutopilotCandidates,
  rankAutopilotCandidatesDetailed,
} from "./autopilot.ts";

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
    [5, 4, 3, 1, 2, 6],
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

  // Golden Vector 2: seeded LCG softmax sampling with default similar temperature (0.55).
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
    [5, 4, 1, 3, 2, 7],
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
