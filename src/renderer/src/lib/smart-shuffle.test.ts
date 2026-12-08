import assert from "node:assert/strict";
import { test } from "node:test";
import type { Track } from "../../../shared/types.ts";
import { isAlteredVersion, normalizeTrackKey, pickAutopilotSeeds, rankAutopilotCandidates } from "./autopilot.ts";
import { artistKey, balancedShuffle, spaceBatch } from "./smart-shuffle.ts";

function makeRng(seed = 1337): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state * 1664525 + 1013904223) >>> 0;
    return state / 0x1_0000_0000;
  };
}

function makeTrack(id: number, artist: string, title = `Track ${id}`, durationMs = 180_000, userId = id): Track {
  return {
    id,
    title,
    artist,
    user: { id: userId, username: artist || `user-${userId}`, permalinkUrl: `https://soundcloud.com/u/${id}` },
    durationMs,
    artworkUrl: null,
    waveformUrl: null,
    permalinkUrl: `https://soundcloud.com/t/${id}`,
    playability: "ok",
  };
}

test("artistKey normalizes artist names and falls back to user id", () => {
  assert.equal(artistKey({ artist: "  Daft Punk ", user: { id: 1 } }), "daft punk");
  assert.equal(artistKey({ artist: "   ", user: { id: 42 } }), "u:42");
  assert.equal(artistKey({ artist: "", userId: 77 }), "u:77");
});

test("balancedShuffle spreads 10 tracks of Artist A across 100 tracks with zero adjacent Artist A tracks", () => {
  const tracks: Track[] = [];
  for (let i = 1; i <= 10; i++) tracks.push(makeTrack(i, "Artist A"));
  for (let i = 11; i <= 100; i++) tracks.push(makeTrack(i, `Artist ${i}`));

  for (const seed of [1, 42, 99, 1337, 2026]) {
    const shuffled = balancedShuffle(tracks, {
      keyOf: artistKey,
      idOf: (t) => t.id,
      rng: makeRng(seed),
    });

    assert.equal(shuffled.length, 100);
    const aPositions: number[] = [];
    for (let i = 0; i < shuffled.length; i++) {
      if (artistKey(shuffled[i]!) === "artist a") aPositions.push(i);
    }
    assert.equal(aPositions.length, 10);
    for (let i = 1; i < aPositions.length; i++) {
      assert.ok(aPositions[i]! - aPositions[i - 1]! > 1, `Adjacent Artist A at ${aPositions[i - 1]} and ${aPositions[i]}`);
    }
  }
});

test("balancedShuffle biases recentIds toward the second half", () => {
  const tracks = Array.from({ length: 100 }, (_, idx) => makeTrack(idx + 1, `Artist ${idx + 1}`));
  const recentIds = new Set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);

  const shuffled = balancedShuffle(tracks, {
    keyOf: artistKey,
    idOf: (t) => t.id,
    recentIds,
    rng: makeRng(2025),
  });

  const recentIndices = shuffled
    .map((t, idx) => (recentIds.has(t.id) ? idx : -1))
    .filter((idx) => idx >= 0);

  assert.equal(recentIndices.length, 10);
  for (const idx of recentIndices) {
    assert.ok(idx >= 50, `Expected recent track in second half (>= 50), got index ${idx}`);
  }
});

test("spaceBatch avoids colliding with tailKeys and minimizes adjacent duplicates", () => {
  const batch = [
    makeTrack(1, "Artist Z"),
    makeTrack(2, "Artist Z"),
    makeTrack(3, "Artist A"),
    makeTrack(4, "Artist B"),
    makeTrack(5, "Artist C"),
  ];

  const spaced = spaceBatch(batch, ["artist x", "artist y", "artist z"], artistKey);
  assert.equal(spaced.length, 5);
  assert.notEqual(artistKey(spaced[0]!), "artist z");
  for (let i = 1; i < spaced.length; i++) {
    assert.notEqual(artistKey(spaced[i]!), artistKey(spaced[i - 1]!));
  }
});

test("normalizeTrackKey and isAlteredVersion detect and strip noisy edit tags", () => {
  assert.equal(isAlteredVersion("Midnight (Slowed + Reverb)"), true);
  assert.equal(isAlteredVersion("Midnight - Sped Up"), true);
  assert.equal(isAlteredVersion("Midnight [Nightcore]"), true);
  assert.equal(isAlteredVersion("Midnight (8D Audio)"), true);
  assert.equal(isAlteredVersion("Midnight (Original Mix)"), false);

  const base = normalizeTrackKey("Paper Moon", "Midnight");
  assert.equal(normalizeTrackKey("Paper Moon", "Midnight (Slowed + Reverb)"), base);
  assert.equal(normalizeTrackKey("Paper Moon", "Midnight - Sped Up"), base);
  assert.equal(normalizeTrackKey("Paper Moon", "Midnight [Nightcore]"), base);
  assert.equal(normalizeTrackKey("Paper Moon", "Midnight (8D Audio)"), base);
  assert.equal(normalizeTrackKey("Paper Moon", "Midnight (DJ Remix)"), base);
  assert.equal(normalizeTrackKey("Paper Moon!", "Midnight feat. Someone"), base);
});

test("pickAutopilotSeeds picks up to 3 unique positive IDs in priority order", () => {
  assert.deepEqual(pickAutopilotSeeds(10, [20, 30], 40), [10, 30, 40]);
  assert.deepEqual(pickAutopilotSeeds(10, [10, 20], 10), [10, 20]);
  assert.deepEqual(pickAutopilotSeeds(null, [-1, 0, 50], 60), [50, 60]);
  assert.deepEqual(pickAutopilotSeeds(0, [], -5), []);
});

test("rankAutopilotCandidates prioritizes co-occurrence, enforces 4-track cooldown, filters duplicates/slowed, and demotes skipped artists", () => {
  const shared = makeTrack(101, "Artist Shared", "Shared Song");
  const single = makeTrack(102, "Artist Single", "Single Song");
  const skipped = makeTrack(103, "Artist Skipped", "Skipped Song");
  const slowedDup = makeTrack(104, "Artist Slowed", "Already Heard (Slowed + Reverb)");
  const recentDup = makeTrack(105, "Artist Recent", "Queued Song");
  const dupTitleVariant = makeTrack(106, "Paper Moon", "Midnight (Remix)");
  const coolA1 = makeTrack(107, "Cool Artist", "Track One");
  const coolA2 = makeTrack(108, "Cool Artist", "Track Two");
  const filler1 = makeTrack(109, "Filler 1", "F1");
  const filler2 = makeTrack(110, "Filler 2", "F2");
  const filler3 = makeTrack(111, "Filler 3", "F3");
  const filler4 = makeTrack(112, "Filler 4", "F4");

  const seed1 = [skipped, slowedDup, recentDup, dupTitleVariant, coolA1, coolA2, shared, single];
  const seed2 = [shared, filler1, filler2, filler3, filler4];

  const ranked = rankAutopilotCandidates([seed1, seed2], {
    recentIds: new Set([105]),
    recentTitleKeys: new Set([normalizeTrackKey("Paper Moon", "Midnight")]),
    tailArtists: ["tail 1", "tail 2", "tail 3", "cool artist"],
    skippedArtists: new Map([["artist skipped", 2]]),
    rng: () => 0.1,
  });

  const ids = ranked.map((t) => t.id);

  // Filtered out: recentIds (105), altered version (104), normalized title duplicate (106)
  assert.equal(ids.includes(104), false);
  assert.equal(ids.includes(105), false);
  assert.equal(ids.includes(106), false);

  // Co-occurrence (+3) puts shared (101) first
  assert.equal(ranked[0]?.id, 101);

  // Skipped artist (103, -8 penalty) ranks behind non-skipped tracks
  const skippedIdx = ids.indexOf(103);
  const singleIdx = ids.indexOf(102);
  if (skippedIdx >= 0 && singleIdx >= 0) {
    assert.ok(singleIdx < skippedIdx, "Skipped artist should rank below non-skipped track");
  }

  // 4-track cooldown: "cool artist" was in tailArtists[3], so 4 other tracks must precede Cool Artist
  const coolIdx = ranked.findIndex((t) => artistKey(t) === "cool artist");
  assert.ok(coolIdx === -1 || coolIdx >= 4, `Expected Cool Artist delayed by 4-track cooldown, got index ${coolIdx}`);
});

test("rankAutopilotCandidates relaxes cooldown only when needed and allows altered tracks when anchorAltered is true", () => {
  const sameArtistTracks = [
    makeTrack(201, "Only Artist", "Song 1"),
    makeTrack(202, "Only Artist", "Song 2 (Slowed)"),
  ];

  const relaxed = rankAutopilotCandidates([sameArtistTracks], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: ["only artist"],
    skippedArtists: new Map(),
    anchorAltered: true,
    rng: () => 0.1,
  });

  assert.equal(relaxed.length, 2);
  assert.deepEqual(
    relaxed.map((t) => t.id).sort((a, b) => a - b),
    [201, 202],
  );
});

test("normalizeTrackKey and rankAutopilotCandidates preserve noise-only titles and avoid collapsing punctuation-only titles", () => {
  assert.equal(normalizeTrackKey("Artist", "(Remix)"), "artist::remix");
  assert.equal(normalizeTrackKey("Artist", "[Instrumental]"), "artist::instrumental");
  assert.equal(normalizeTrackKey("Artist", "!!!"), "");
  assert.equal(normalizeTrackKey("Artist", "..."), "");

  const punct1 = makeTrack(301, "Artist A", "!!!");
  const punct2 = makeTrack(302, "Artist B", "...");
  const noise1 = makeTrack(303, "Artist C", "(Remix)");
  const noise2 = makeTrack(304, "Artist C", "[Instrumental]");
  const realShared = makeTrack(305, "Artist D", "Real Track");

  // Unrelated punctuation-only tracks across seeds must not merge or gain a +3 co-occurrence boost.
  const ranked = rankAutopilotCandidates([[punct1, noise1, realShared], [punct2, noise2, realShared]], {
    recentIds: new Set(),
    recentTitleKeys: new Set([normalizeTrackKey("Artist X", "???")]),
    tailArtists: [],
    skippedArtists: new Map(),
    rng: () => 0.1,
  });

  const ids = ranked.map((t) => t.id);
  assert.equal(ranked[0]?.id, 305);
  assert.equal(ids.includes(301), true);
  assert.equal(ids.includes(302), true);
  assert.equal(ids.includes(303), true);
  assert.equal(ids.includes(304), true);
});

test("rankAutopilotCandidates matches blank artist with user.id 0 to artistKey u:0", () => {
  const anon = makeTrack(401, "", "Anon Track", 180_000, 0);
  const named = makeTrack(402, "Named Artist", "Named Track", 180_000, 2);
  const skipped = new Map([[artistKey(anon), 2]]);

  const ranked = rankAutopilotCandidates([[anon, named]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [artistKey(anon)],
    skippedArtists: skipped,
    rng: () => 0.1,
  });

  assert.equal(artistKey(anon), "u:0");
  assert.equal(ranked[0]?.id, 402);
  assert.equal(ranked[1]?.id, 401);
});

test("balancedShuffle handles single-artist playlists cleanly", () => {
  const tracks = Array.from({ length: 25 }, (_, i) => makeTrack(i + 1, "Solo Artist"));
  const shuffled = balancedShuffle(tracks, {
    keyOf: artistKey,
    idOf: (t) => t.id,
    rng: makeRng(77),
  });

  assert.equal(shuffled.length, 25);
  assert.deepEqual(
    shuffled.map((t) => t.id).sort((a, b) => a - b),
    tracks.map((t) => t.id),
  );
});
