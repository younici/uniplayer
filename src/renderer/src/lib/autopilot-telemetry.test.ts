import assert from "node:assert/strict";
import { test } from "node:test";
import {
  clearAutopilotTelemetry,
  emptyAutopilotBreakdown,
  getAutopilotScoringVersion,
  getAutopilotTelemetryEntries,
  recordAutopilotOutcome,
  recordAutopilotPick,
  SCORING_STORAGE_KEY,
  setAutopilotScoringVersion,
  summarizeAutopilotTelemetry,
  TELEMETRY_MAX_ENTRIES,
  TELEMETRY_STORAGE_KEY,
} from "./autopilot-telemetry.ts";

test("autopilot telemetry ring buffer caps at 200 entries and preserves order", () => {
  clearAutopilotTelemetry();
  for (let i = 1; i <= TELEMETRY_MAX_ENTRIES + 25; i++) {
    recordAutopilotPick({
      trackId: i,
      scoringVersion: i % 2 === 0 ? "v3" : "v2",
      seedIds: [10, 20],
      genreFamily: "electronic",
      breakdown: { ...emptyAutopilotBreakdown(), rrf: 3.5, total: 4.5 },
      addedAt: 1_000 + i,
    });
  }

  const entries = getAutopilotTelemetryEntries();
  assert.equal(entries.length, TELEMETRY_MAX_ENTRIES);
  assert.equal(entries[0]?.trackId, 26);
  assert.equal(entries[entries.length - 1]?.trackId, TELEMETRY_MAX_ENTRIES + 25);
});

test("recordAutopilotOutcome updates latest pick and respects explicit outcome precedence", () => {
  clearAutopilotTelemetry();
  recordAutopilotPick({
    trackId: 101,
    scoringVersion: "v2",
    seedIds: [1],
    genreFamily: "hiphop",
    breakdown: emptyAutopilotBreakdown(),
  });
  recordAutopilotPick({
    trackId: 102,
    scoringVersion: "v3",
    seedIds: [1],
    genreFamily: "hiphop",
    breakdown: emptyAutopilotBreakdown(),
  });
  recordAutopilotPick({
    trackId: 103,
    scoringVersion: "v3",
    seedIds: [1],
    genreFamily: "hiphop",
    breakdown: emptyAutopilotBreakdown(),
  });

  // Unrecorded track is a safe no-op.
  assert.equal(recordAutopilotOutcome(999, "skip<25s"), false);

  // Completed cannot be downgraded to skip<25s, but can be upgraded to liked.
  assert.equal(recordAutopilotOutcome(101, "completed"), true);
  assert.equal(recordAutopilotOutcome(101, "skip<25s"), false);
  assert.equal(recordAutopilotOutcome(101, "liked"), true);
  // Liked / disliked are terminal.
  assert.equal(recordAutopilotOutcome(101, "completed"), false);

  assert.equal(recordAutopilotOutcome(102, "disliked"), true);
  assert.equal(recordAutopilotOutcome(102, "completed"), false);

  // Re-queued same track gets a fresh entry and records its own outcome.
  recordAutopilotPick({
    trackId: 101,
    scoringVersion: "v3",
    seedIds: [2],
    genreFamily: "hiphop",
    breakdown: emptyAutopilotBreakdown(),
  });
  assert.equal(recordAutopilotOutcome(101, "skip<25s"), true);

  const entries = getAutopilotTelemetryEntries();
  assert.equal(entries[0]?.outcome, "liked");
  assert.equal(entries[1]?.outcome, "disliked");
  assert.equal(entries[2]?.outcome, undefined);
  assert.equal(entries[3]?.outcome, "skip<25s");
});

test("summarizeAutopilotTelemetry computes per-version counts and fast-skip rate for v2 vs v3", () => {
  clearAutopilotTelemetry();

  // v2: 4 total (2 skip<25s, 1 completed, 1 unresolved -> 3 resolved, 2/3 fast-skip)
  recordAutopilotPick({ trackId: 1, scoringVersion: "v2", seedIds: [10], genreFamily: null, breakdown: emptyAutopilotBreakdown(), outcome: "skip<25s" });
  recordAutopilotPick({ trackId: 2, scoringVersion: "v2", seedIds: [10], genreFamily: null, breakdown: emptyAutopilotBreakdown(), outcome: "skip<25s" });
  recordAutopilotPick({ trackId: 3, scoringVersion: "v2", seedIds: [10], genreFamily: null, breakdown: emptyAutopilotBreakdown(), outcome: "completed" });
  recordAutopilotPick({ trackId: 4, scoringVersion: "v2", seedIds: [10], genreFamily: null, breakdown: emptyAutopilotBreakdown() });

  // v3: 4 total (1 skip<25s, 2 completed, 1 liked -> 4 resolved, 1/4 fast-skip)
  recordAutopilotPick({ trackId: 5, scoringVersion: "v3", seedIds: [10], genreFamily: "rock", breakdown: emptyAutopilotBreakdown(), outcome: "skip<25s" });
  recordAutopilotPick({ trackId: 6, scoringVersion: "v3", seedIds: [10], genreFamily: "rock", breakdown: emptyAutopilotBreakdown(), outcome: "completed" });
  recordAutopilotPick({ trackId: 7, scoringVersion: "v3", seedIds: [10], genreFamily: "rock", breakdown: emptyAutopilotBreakdown(), outcome: "completed" });
  recordAutopilotPick({ trackId: 8, scoringVersion: "v3", seedIds: [10], genreFamily: "rock", breakdown: emptyAutopilotBreakdown(), outcome: "liked" });

  const summary = summarizeAutopilotTelemetry();
  assert.equal(summary.v2.total, 4);
  assert.equal(summary.v2.resolved, 3);
  assert.equal(summary.v2.unresolved, 1);
  assert.equal(summary.v2.outcomes["skip<25s"], 2);
  assert.ok(Math.abs(summary.v2.fastSkipRate - 2 / 3) < 1e-9);

  assert.equal(summary.v3.total, 4);
  assert.equal(summary.v3.resolved, 4);
  assert.equal(summary.v3.unresolved, 0);
  assert.equal(summary.v3.outcomes["skip<25s"], 1);
  assert.equal(summary.v3.outcomes.liked, 1);
  assert.equal(summary.v3.fastSkipRate, 0.25);
});

test("dev scoring version toggle defaults to v3 and persists via localStorage when present", () => {
  assert.equal(getAutopilotScoringVersion(), "v3");

  const backing = new Map<string, string>();
  const prevStorage = (globalThis as { localStorage?: unknown }).localStorage;
  (globalThis as { localStorage?: unknown }).localStorage = {
    getItem: (k: string) => backing.get(k) ?? null,
    setItem: (k: string, v: string) => void backing.set(k, v),
    removeItem: (k: string) => void backing.delete(k),
  };

  try {
    setAutopilotScoringVersion("v2");
    assert.equal(backing.get(SCORING_STORAGE_KEY), "v2");
    assert.equal(getAutopilotScoringVersion(), "v2");

    setAutopilotScoringVersion("v3");
    assert.equal(backing.get(SCORING_STORAGE_KEY), "v3");
    assert.equal(getAutopilotScoringVersion(), "v3");

    clearAutopilotTelemetry();
    recordAutopilotPick({
      trackId: 42,
      scoringVersion: "v3",
      seedIds: [7],
      genreFamily: "chill",
      breakdown: emptyAutopilotBreakdown(),
    });
    assert.equal(backing.has(TELEMETRY_STORAGE_KEY), true);
  } finally {
    (globalThis as { localStorage?: unknown }).localStorage = prevStorage;
    setAutopilotScoringVersion("v3");
    clearAutopilotTelemetry();
  }
});
