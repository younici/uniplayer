import assert from "node:assert/strict";
import { test } from "node:test";
import type { Track } from "../../../shared/types.ts";
import {
  isAlteredVersion,
  isNonMusicNoise,
  normalizeTrackKey,
  pickAutopilotSeeds,
  pickWeightedAutopilotSeeds,
  primaryArtistKey,
  rankAutopilotCandidates,
} from "./autopilot.ts";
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

test("spaceBatch relocates trailing duplicate to match Rust rotate_right parity", () => {
  const batch = [
    makeTrack(1, "a"),
    makeTrack(2, "a"),
    makeTrack(3, "b"),
    makeTrack(4, "c"),
  ];
  const spaced = spaceBatch(batch, ["a"], artistKey);
  assert.deepEqual(
    spaced.map((t) => [artistKey(t), t.id]),
    [
      ["b", 3],
      ["a", 2],
      ["c", 4],
      ["a", 1],
    ],
  );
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
  // Enable anchorAltered so the noise-only "[Instrumental]" title exercises key deduplication rather than altered-version filtering.
  const ranked = rankAutopilotCandidates([[punct1, noise1, realShared], [punct2, noise2, realShared]], {
    recentIds: new Set(),
    recentTitleKeys: new Set([normalizeTrackKey("Artist X", "???")]),
    tailArtists: [],
    skippedArtists: new Map(),
    anchorAltered: true,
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

test("primaryArtistKey strips collaboration tails, diacritics, and - Topic suffixes with user id fallback", () => {
  assert.equal(primaryArtistKey({ artist: "  Daft Punk - Topic " }), "daft punk");
  assert.equal(primaryArtistKey({ artist: "Beyoncé feat. Jay-Z" }), "beyonce");
  assert.equal(primaryArtistKey({ artist: "Artist A ft. Artist B" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A featuring Artist B" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A prod. by Producer" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A prod. Producer" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A x Artist B" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A & Artist B" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A vs Artist B" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A vs. Artist B" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A with Artist B" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A, Artist B" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A; Artist B" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A / Artist B" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "Artist A (feat. Artist B)" }), "artist a");
  assert.equal(primaryArtistKey({ artist: "   ", user: { id: 0 } }), "u:0");
  assert.equal(primaryArtistKey({ artist: "", userId: 77 }), "u:77");
});

test("isAlteredVersion detects expanded English/Cyrillic edits and isNonMusicNoise flags non-music uploads", () => {
  for (const title of [
    "Track (slowed+reverb)",
    "Track - Speed Up",
    "Track (Daycore)",
    "Track [Reverb]",
    "Track (Bass Boosted)",
    "Track (TikTok Version)",
    "Track (Pitched Up)",
    "Track (Chopped & Screwed)",
    "Track (Karaoke)",
    "Track (Instrumental)",
    "Track (Acapella)",
    "Track (Cover)",
    "Track (Live at Wembley)",
    "Track (Live Version)",
    "Трек (замедленная)",
    "Трек (ускоренная)",
    "Трек (реверб)",
    "Трек (басс буст)",
    "Трек (караоке)",
    "Трек (минус)",
    "Трек (акапелла)",
  ]) {
    assert.equal(isAlteredVersion(title), true, `Expected altered for: ${title}`);
  }
  assert.equal(isAlteredVersion("Midnight (Original Mix)"), false);

  for (const title of [
    "Episode 12 Podcast",
    "Exclusive Interview",
    "Full Album 2026",
    "Dark Trap Type Beat",
    "New Snippet",
    "Album Teaser",
    "Sci-Fi Audiobook",
    "Ночной подкаст",
    "Большое интервью",
    "Свежий сниппет",
  ]) {
    assert.equal(isNonMusicNoise(title, 180_000), true, `Expected noise for: ${title}`);
  }
  assert.equal(isNonMusicNoise("Short Clip", 25_000), true);
  assert.equal(isNonMusicNoise("Real Song", 0), false);
  assert.equal(isNonMusicNoise("Real Song", 180_000), false);
});

test("pickWeightedAutopilotSeeds orders liked, completed, anchor, and fallback seeds with weights", () => {
  assert.deepEqual(
    pickWeightedAutopilotSeeds({
      anchorId: 10,
      likedSessionIds: [50, 60],
      completedIds: [20, 30, 40],
      fallbackId: 99,
    }),
    [
      { id: 60, weight: 1.35 },
      { id: 40, weight: 1.2 },
      { id: 30, weight: 1.0 },
    ],
  );

  // Stale anchor is skipped once 2+ stronger seeds exist.
  assert.deepEqual(
    pickWeightedAutopilotSeeds({
      anchorId: 10,
      anchorStale: true,
      completedIds: [20, 30],
      fallbackId: 99,
    }),
    [
      { id: 30, weight: 1.2 },
      { id: 20, weight: 1.0 },
    ],
  );

  // Stale anchor is included at reduced weight when fewer than 2 seeds exist, preventing fallback from crowding it out.
  assert.deepEqual(
    pickWeightedAutopilotSeeds({
      anchorId: 10,
      anchorStale: true,
      completedIds: [20],
      fallbackId: 99,
    }),
    [
      { id: 20, weight: 1.2 },
      { id: 10, weight: 0.65 },
    ],
  );

  // Fallback is used only when fewer than 2 seeds were collected.
  assert.deepEqual(
    pickWeightedAutopilotSeeds({
      anchorId: null,
      completedIds: [20],
      fallbackId: 99,
    }),
    [
      { id: 20, weight: 1.2 },
      { id: 99, weight: 0.9 },
    ],
  );

  // Duplicate ID keeps the highest weight.
  assert.deepEqual(
    pickWeightedAutopilotSeeds({
      anchorId: 30,
      likedSessionIds: [30],
      completedIds: [30, 20],
      fallbackId: 30,
    }),
    [
      { id: 30, weight: 1.35 },
      { id: 20, weight: 1.2 },
    ],
  );
});

test("rankAutopilotCandidates prefers higher RRF rank, full playability, and genre/tag coherence", () => {
  const fillers = Array.from({ length: 18 }, (_, i) => makeTrack(500 + i, `Filler ${i}`, `Song ${i}`));
  const topHit = makeTrack(601, "Top Artist", "Top Hit");
  const deepHit = makeTrack(602, "Deep Artist", "Deep Hit");

  const rrfRanked = rankAutopilotCandidates([[topHit, ...fillers, deepHit]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    limit: 20,
    rng: () => 0,
  });
  assert.ok(rrfRanked.findIndex((t) => t.id === 601) < rrfRanked.findIndex((t) => t.id === 602));

  const okTrack: Track = { ...makeTrack(701, "Artist OK", "Same Tune"), playability: "ok" };
  const previewTrack: Track = { ...makeTrack(702, "Artist Preview", "Preview Tune"), playability: "preview" };
  const drmTrack: Track = { ...makeTrack(703, "Artist DRM", "DRM Tune"), playability: "drm" };
  const mergedDupPreview: Track = { ...makeTrack(701, "Artist OK", "Same Tune"), playability: "preview" };

  const playabilityRanked = rankAutopilotCandidates([[mergedDupPreview, previewTrack, drmTrack], [okTrack]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    rng: () => 0,
  });
  assert.equal(playabilityRanked[0]?.id, 701);
  assert.equal(playabilityRanked[0]?.playability, "ok");
  assert.ok(playabilityRanked.findIndex((t) => t.id === 701) < playabilityRanked.findIndex((t) => t.id === 703));
  assert.ok(playabilityRanked.findIndex((t) => t.id === 703) < playabilityRanked.findIndex((t) => t.id === 702));

  const seedTrack: Track = { ...makeTrack(800, "Seed Artist", "Seed Song"), genre: "Electronic", tags: ["house", "synth"] };
  const matching: Track = { ...makeTrack(801, "Match Artist", "Match"), genre: "electronic", tags: ["House", "synth"] };
  const spoken: Track = { ...makeTrack(802, "Talk Host", "Daily Talk"), genre: "Podcast", tags: ["talk"] };
  const neutral: Track = { ...makeTrack(803, "Other Artist", "Other"), genre: "Other", tags: ["guitar"] };

  const genreRanked = rankAutopilotCandidates([[spoken, neutral, matching]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    seedTracks: [seedTrack],
    rng: () => 0,
  });
  assert.equal(genreRanked[0]?.id, 801);
  assert.equal(genreRanked[2]?.id, 802);
});

test("rankAutopilotCandidates excludes rejectedIds/noise, applies boostedArtists, modes, and maxPerArtist cap", () => {
  const rejected = makeTrack(901, "Rejected Artist", "Bad Track");
  const noise = makeTrack(902, "Podcaster", "Weekly Podcast");
  const boosted = makeTrack(903, "Boosted Artist", "Great Track");
  const liked = makeTrack(904, "Familiar Artist", "Liked Track");
  const fresh = makeTrack(905, "Fresh Artist", "New Track");
  const dupArtist1 = makeTrack(906, "Repeat Artist", "Repeat 1");
  const dupArtist2 = makeTrack(907, "Repeat Artist", "Repeat 2");
  const alt1 = makeTrack(908, "Alt 1", "Alt Track 1");
  const alt2 = makeTrack(909, "Alt 2", "Alt Track 2");
  const alt3 = makeTrack(910, "Alt 3", "Alt Track 3");

  const discovery = rankAutopilotCandidates([[rejected, noise, liked, fresh, boosted, dupArtist1, dupArtist2, alt1, alt2, alt3]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    rejectedIds: new Set([901]),
    boostedArtists: new Map([["boosted artist", 2]]),
    likedIds: new Set([904]),
    familiarArtists: new Set(["familiar artist"]),
    mode: "discovery",
    limit: 5,
    maxPerArtist: 1,
    rng: () => 0,
  });
  const discoveryIds = discovery.map((t) => t.id);
  assert.equal(discoveryIds.includes(901), false);
  assert.equal(discoveryIds.includes(902), false);
  assert.equal(discoveryIds.includes(904), false);
  assert.equal(discovery[0]?.id, 903);
  assert.equal(discovery.filter((t) => primaryArtistKey(t) === "repeat artist").length <= 1, true);

  // Discovery falls back to liked track when fewer than limit non-liked candidates exist.
  const discoveryFallback = rankAutopilotCandidates([[liked, fresh]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    likedIds: new Set([904]),
    familiarArtists: new Set(["familiar artist"]),
    mode: "discovery",
    limit: 2,
    rng: () => 0,
  });
  assert.deepEqual(discoveryFallback.map((t) => t.id), [905, 904]);

  const familiar = rankAutopilotCandidates([[fresh, liked]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    likedIds: new Set([904]),
    familiarArtists: new Set(["familiar artist"]),
    mode: "familiar",
    limit: 2,
    rng: () => 0,
  });
  assert.equal(familiar[0]?.id, 904);

  // maxPerArtist: 1 gracefully relaxes when only one artist remains to fill limit.
  const relaxedCap = rankAutopilotCandidates([[dupArtist1, dupArtist2]], {
    recentIds: new Set(),
    recentTitleKeys: new Set(),
    tailArtists: [],
    skippedArtists: new Map(),
    limit: 2,
    maxPerArtist: 1,
    rng: () => 0,
  });
  assert.equal(relaxedCap.length, 2);
});
