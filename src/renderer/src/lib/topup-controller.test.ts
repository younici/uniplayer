import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page, Track } from "../../../shared/types.ts";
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
  revertSoftArtistPenalty,
} from "./autopilot.ts";
import { artistKey, spaceBatch } from "./smart-shuffle.ts";
import {
  applyUndoDislikeToQueue,
  createTopUpController,
  planDislikeQueueTrack,
  recomputeStationPacingFromQueue,
  removeQueueTrackAt,
  type AutopilotSignals,
  type TopUpDeps,
  type TopUpState,
} from "./topup-controller.ts";

function makeTrack(id: number, artist = `Artist ${id}`, title = `Track ${id}`, userId = id): Track {
  return {
    id,
    title,
    artist,
    user: { id: userId, username: artist, permalinkUrl: `https://soundcloud.com/u/${userId}` },
    durationMs: 180_000,
    artworkUrl: null,
    waveformUrl: null,
    permalinkUrl: `https://soundcloud.com/t/${id}`,
    playability: "ok",
  };
}

function emptyPage(): Page<Track> {
  return { items: [], next: null };
}

function createHarness(overrides: Partial<TopUpDeps> = {}, initialState?: Partial<TopUpState>, initialSignals?: Partial<AutopilotSignals>) {
  const seed = makeTrack(1, "Seed Artist", "Seed Song", 10);
  const state: TopUpState = {
    queue: [seed],
    index: 0,
    source: { kind: "static" },
    shuffle: false,
    pending: [],
    autoFrom: -1,
    repeat: "off",
    ...initialState,
  };
  const signals: AutopilotSignals = {
    anchorTrack: seed,
    tracksPlayedSinceStart: 0,
    completedTracks: [],
    likedSessionTracks: [],
    recentPlayedIds: [seed.id],
    history: [],
    likedIds: new Set(),
    skippedArtists: new Map(),
    boostedArtists: new Map(),
    rejectedIds: new Set(),
    autopilotEnabled: true,
    autopilotMode: "similar",
    ...initialSignals,
  };

  let remote = false;
  let stopAtEnd = false;
  let holds = 0;
  let rebuildGen = 0;
  let startsGen = 0;
  const started: number[] = [];
  let loadingCount = 0;
  let pausedCount = 0;
  const warnings: unknown[][] = [];
  const debugs: unknown[][] = [];

  let nextTimerId = 1;
  const timers = new Map<number, { fn: () => void; ms: number }>();
  const scheduledDelays: number[] = [];

  const playable = (t: Track | undefined) => !!t && (t.playability === "ok" || t.playability === "preview");

  const deps: TopUpDeps = {
    ahead: 3,
    fill: 2,
    anchorStaleAfter: 10,
    retryDelaysMs: [10, 20, 30],
    isDev: true,
    isRemote: () => remote,
    isStoppedAtEnd: () => stopAtEnd,
    hasHolds: () => holds > 0,
    getRebuildGen: () => rebuildGen,
    getStartsGen: () => startsGen,
    getState: () => state,
    setState: (patch) => Object.assign(state, patch),
    getSignals: () => signals,
    playable,
    isLocalTrack: (id) => id >= 9_000_000_000_000_000,
    fetchTracks: async (ids) => ids.map((id) => makeTrack(id)),
    fetchPage: async () => emptyPage(),
    fetchSourceIds: async () => [],
    fetchRelated: async () => [],
    fetchUserTracks: async () => emptyPage(),
    fetchLikes: async () => emptyPage(),
    resolveLocalSeed: async () => null,
    shuffled: (list) => [...list],
    spaceBatch,
    artistKey,
    primaryArtistKey,
    normalizeTrackKey,
    isAlteredVersion,
    pickWeightedAutopilotSeeds,
    rankAutopilotCandidates,
    nextIndex: (from, wrap) => {
      for (let i = from + 1; i < state.queue.length; i++) if (playable(state.queue[i])) return i;
      if (wrap) for (let i = 0; i <= from && i < state.queue.length; i++) if (playable(state.queue[i])) return i;
      return -1;
    },
    onStart: (idx) => {
      startsGen++;
      started.push(idx);
    },
    onRetryLoading: () => {
      loadingCount++;
    },
    onStopPaused: () => {
      pausedCount++;
    },
    scheduleTimer: (fn, ms) => {
      const id = nextTimerId++;
      timers.set(id, { fn, ms });
      scheduledDelays.push(ms);
      return id;
    },
    clearTimer: (id) => {
      timers.delete(id);
    },
    warn: (...args) => warnings.push(args),
    debug: (...args) => debugs.push(args),
    ...overrides,
  };

  const controller = createTopUpController(deps);

  const flushNextTimer = async () => {
    const first = timers.entries().next();
    if (first.done) return false;
    const [id, entry] = first.value;
    timers.delete(id);
    entry.fn();
    await new Promise((r) => setImmediate(r));
    await new Promise((r) => setImmediate(r));
    return true;
  };

  return {
    controller,
    state,
    signals,
    started,
    warnings,
    debugs,
    timers,
    scheduledDelays,
    get loadingCount() {
      return loadingCount;
    },
    get pausedCount() {
      return pausedCount;
    },
    setRemote(v: boolean) {
      remote = v;
    },
    setStopAtEnd(v: boolean) {
      stopAtEnd = v;
    },
    setHolds(v: number) {
      holds = v;
    },
    bumpRebuild() {
      rebuildGen++;
      controller.cancelRetry();
    },
    bumpStarts() {
      startsGen++;
      controller.cancelRetry();
    },
    flushNextTimer,
  };
}

test("topUp logs errors and returns structured failed outcomes with dev debug diagnostics", async () => {
  const errBoom = new Error("fetch boom");
  const hErr = createHarness(
    {
      fetchTracks: async () => {
        throw errBoom;
      },
    },
    { pending: [101, 102] },
  );
  const outErr = await hErr.controller.topUp(true);
  assert.deepEqual(outErr, { kind: "failed", reason: "error", error: errBoom });
  assert.equal(hErr.warnings.length, 1);
  assert.equal(hErr.warnings[0]?.[0], "[topUp]");
  assert.equal(hErr.warnings[0]?.[1], "pending");

  const hRelFail = createHarness({
    fetchRelated: async () => {
      throw new Error("related down");
    },
  });
  assert.deepEqual(await hRelFail.controller.topUp(true), { kind: "failed", reason: "relatedFailed" });
  assert.equal(hRelFail.debugs.length, 1);

  const hRelEmpty = createHarness({ fetchRelated: async () => [] });
  assert.deepEqual(await hRelEmpty.controller.topUp(true), { kind: "failed", reason: "relatedEmpty" });

  const hFiltered = createHarness(
    { fetchRelated: async () => [makeTrack(99, "Bad Artist", "Bad Track")] },
    {},
    { rejectedIds: new Set([99]) },
  );
  assert.deepEqual(await hFiltered.controller.topUp(true), { kind: "failed", reason: "allFiltered" });
  assert.equal(hFiltered.debugs.length, 1);
});

test("1. transient error on data:tracks or data:related retries with backoff and continues playback", async () => {
  let trackCalls = 0;
  const h1 = createHarness(
    {
      fetchTracks: async (ids) => {
        trackCalls++;
        if (trackCalls === 1) throw new Error("network blip");
        return ids.map((id) => makeTrack(id));
      },
    },
    { pending: [101, 102] },
  );

  await h1.controller.advance(true);
  assert.equal(h1.pausedCount, 0, "should not pause on first transient data:tracks failure");
  assert.equal(h1.loadingCount, 1, "should enter loading while retry waits");
  assert.equal(h1.warnings.length, 1, "should log error via warn instead of empty catch");
  assert.deepEqual(h1.scheduledDelays, [10]);
  assert.equal(h1.controller.getLastOutcome()?.kind, "failed");

  await h1.flushNextTimer();
  assert.deepEqual(h1.started, [1], "retry should refill queue and start track 1");
  assert.equal(h1.pausedCount, 0);

  let relatedCalls = 0;
  const rec = makeTrack(201, "Fresh Artist", "Fresh Song");
  const h2 = createHarness({
    fetchRelated: async () => {
      relatedCalls++;
      if (relatedCalls === 1) throw new Error("related timeout");
      return [rec];
    },
  });

  await h2.controller.advance(true);
  assert.equal(h2.pausedCount, 0, "should retry transient data:related failure");
  assert.equal(h2.controller.getLastOutcome()?.kind, "failed");
  assert.deepEqual(h2.scheduledDelays, [10]);

  await h2.flushNextTimer();
  assert.deepEqual(h2.started, [1]);
  assert.equal(h2.state.queue[1]?.id, 201);

  // Exhausting all 3 retries pauses after the 3rd delay [10, 20, 30].
  const h3 = createHarness({
    fetchRelated: async () => {
      throw new Error("still down");
    },
  });
  await h3.controller.advance(true);
  await h3.flushNextTimer();
  await h3.flushNextTimer();
  await h3.flushNextTimer();
  assert.deepEqual(h3.scheduledDelays, [10, 20, 30]);
  assert.equal(h3.pausedCount, 1);
});

test("5. rebuilding queue, starting another track, entering a room, or turning off autopilot cancels pending retries", async () => {
  const makeFailing = () =>
    createHarness({
      fetchRelated: async () => {
        throw new Error("transient");
      },
    });

  // Queue rebuild cancels retry.
  const a = makeFailing();
  await a.controller.advance(true);
  assert.equal(a.controller.hasActiveRetry(), true);
  a.bumpRebuild();
  assert.equal(a.controller.hasActiveRetry(), false);
  await a.flushNextTimer();
  assert.equal(a.started.length, 0);
  assert.equal(a.pausedCount, 0);

  // Starting another track cancels retry.
  const b = makeFailing();
  await b.controller.advance(true);
  assert.equal(b.controller.hasActiveRetry(), true);
  b.bumpStarts();
  assert.equal(b.controller.hasActiveRetry(), false);
  await b.flushNextTimer();
  assert.equal(b.started.length, 0);
  assert.equal(b.pausedCount, 0);

  // Entering room cancels retry (even if timer fires directly).
  const c = makeFailing();
  await c.controller.advance(true);
  c.setRemote(true);
  await c.flushNextTimer();
  assert.equal(c.started.length, 0);
  assert.equal(c.pausedCount, 0);

  // Turning autopilot off cancels retry on non-station queue and settles loading status to paused.
  const d = makeFailing();
  await d.controller.advance(true);
  d.signals.autopilotEnabled = false;
  await d.flushNextTimer();
  assert.equal(d.started.length, 0);
  assert.equal(d.pausedCount, 1);
});

test("2. all candidates filtered out triggers 3-stage fallback while strictly keeping rejectedIds excluded", async () => {
  const seed = makeTrack(1, "Seed Artist", "Seed Song", 10);
  const rejected = makeTrack(2, "Bad Artist", "Bad Song", 20);
  const likedDiscovery = makeTrack(3, "Liked Artist", "Liked Song", 30);
  const altered = makeTrack(4, "Alt Artist", "Alt Song (Slowed + Reverb)", 40);
  const secondaryPick = makeTrack(6, "Hop2 Artist", "Hop2 Song", 60);
  const artistTrack = makeTrack(7, "Seed Artist", "Seed Deep Cut", 10);
  const likedReserve = makeTrack(8, "Reserve Artist", "Reserve Song", 80);

  // Stage 1: relaxes recentIds / discovery liked filter / anchorAltered, NEVER rejectedIds.
  const s1 = createHarness(
    {
      fetchRelated: async () => [rejected, likedDiscovery, altered],
    },
    { queue: [seed], index: 0 },
    {
      anchorTrack: seed,
      history: [likedDiscovery],
      likedIds: new Set([likedDiscovery.id]),
      rejectedIds: new Set([rejected.id]),
      autopilotMode: "discovery",
    },
  );
  const o1 = await s1.controller.topUp(true);
  assert.deepEqual(o1, { kind: "filled" });
  const ids1 = s1.state.queue.slice(1).map((t) => t.id);
  assert.equal(ids1.includes(rejected.id), false, "rejectedIds must NEVER be relaxed");
  assert.equal(ids1.includes(likedDiscovery.id), true, "stage 1 should relax history/discovery likes");

  // Stage 1 (anchorAltered): only altered + rejected exist.
  const s1Alt = createHarness(
    {
      fetchRelated: async () => [rejected, altered],
    },
    { queue: [seed], index: 0 },
    {
      anchorTrack: seed,
      rejectedIds: new Set([rejected.id]),
    },
  );
  const o1Alt = await s1Alt.controller.topUp(true);
  assert.deepEqual(o1Alt, { kind: "filled" });
  assert.deepEqual(
    s1Alt.state.queue.slice(1).map((t) => t.id),
    [altered.id],
  );

  // Stage 2: primary seeds empty -> secondary seed (2nd hop) fills queue.
  const calledRelated: number[] = [];
  const s2 = createHarness(
    {
      fetchRelated: async (id) => {
        calledRelated.push(id);
        if (id === 900) return [rejected, secondaryPick];
        return [];
      },
    },
    { queue: [seed, makeTrack(900, "Hop Seed", "Hop")], index: 0, autoFrom: 1 },
    {
      anchorTrack: seed,
      rejectedIds: new Set([rejected.id]),
      recentPlayedIds: [seed.id],
    },
  );
  const o2 = await s2.controller.topUp(true);
  assert.deepEqual(o2, { kind: "filled" });
  assert.ok(calledRelated.includes(900), "stage 2 should query secondary seed not in primary seeds");
  assert.equal(
    s2.state.queue.some((t) => t.id === secondaryPick.id),
    true,
  );
  assert.equal(
    s2.state.queue.some((t) => t.id === rejected.id),
    false,
  );

  // Stage 3a: userTracks emergency reserve (excluding recentIds & rejectedIds).
  const s3a = createHarness(
    {
      fetchRelated: async () => [],
      fetchUserTracks: async (userId) => {
        assert.equal(userId, seed.user.id);
        return { items: [seed, rejected, artistTrack], next: null };
      },
    },
    { queue: [seed], index: 0 },
    {
      anchorTrack: seed,
      recentPlayedIds: [seed.id],
      rejectedIds: new Set([rejected.id]),
    },
  );
  const o3a = await s3a.controller.topUp(true);
  assert.deepEqual(o3a, { kind: "filled" });
  assert.deepEqual(
    s3a.state.queue.slice(1).map((t) => t.id),
    [artistTrack.id],
  );

  // Stage 3b: likes emergency reserve when userTracks also empty.
  const s3b = createHarness(
    {
      fetchRelated: async () => [],
      fetchUserTracks: async () => emptyPage(),
      fetchLikes: async () => ({ items: [seed, rejected, likedReserve], next: null }),
    },
    { queue: [seed], index: 0 },
    {
      anchorTrack: seed,
      recentPlayedIds: [seed.id],
      rejectedIds: new Set([rejected.id]),
    },
  );
  const o3b = await s3b.controller.topUp(true);
  assert.deepEqual(o3b, { kind: "filled" });
  assert.deepEqual(
    s3b.state.queue.slice(1).map((t) => t.id),
    [likedReserve.id],
  );
});

test("3. 6+ consecutive empty pending batches keep progressing up to guard 20, and return guardExhausted if hit", async () => {
  const realTracks = [777, 778, 779, 780].map((id) => makeTrack(id, `Real Artist ${id}`, `Real Song ${id}`));
  const pending = [...Array.from({ length: 14 }, (_, i) => 500 + i), ...realTracks.map((t) => t.id)];
  const h = createHarness(
    {
      fill: 2,
      fetchTracks: async (ids) => realTracks.filter((t) => ids.includes(t.id)),
    },
    { pending },
  );

  const outcome = await h.controller.topUp(true);
  assert.deepEqual(outcome, { kind: "filled" });
  assert.equal(h.state.queue.some((t) => t.id === 777), true, "should reach non-empty batch past 6 empty batches");

  const hugeEmpty = Array.from({ length: 60 }, (_, i) => 800 + i);
  const exhausted = createHarness(
    {
      fill: 2,
      fetchTracks: async () => [],
    },
    { pending: hugeEmpty },
  );
  const exOutcome = await exhausted.controller.topUp(true);
  assert.deepEqual(exOutcome, { kind: "failed", reason: "guardExhausted" });

  // Stale cursor returning the exact same cursor with 0 items breaks early at idle >= 6 with guardExhausted.
  let pageCalls = 0;
  const stuckCursor = createHarness(
    {
      fetchPage: async () => {
        pageCalls++;
        return { items: [], next: "same-cursor" };
      },
    },
    { source: { kind: "feed", cursor: "same-cursor" } },
  );
  assert.deepEqual(await stuckCursor.controller.topUp(true), { kind: "failed", reason: "guardExhausted" });
  assert.equal(pageCalls, 6);
});

test("4. intentional stops return stopped outcomes and never schedule retries", async () => {
  const rRemote = createHarness();
  rRemote.setRemote(true);
  assert.deepEqual(await rRemote.controller.topUp(true), { kind: "stopped", reason: "remote" });
  await rRemote.controller.advance(true);
  assert.equal(rRemote.scheduledDelays.length, 0);

  const rAutopilotOff = createHarness({}, {}, { autopilotEnabled: false });
  assert.deepEqual(await rAutopilotOff.controller.topUp(true), { kind: "stopped", reason: "autopilotOff" });
  await rAutopilotOff.controller.advance(true);
  assert.equal(rAutopilotOff.scheduledDelays.length, 0);

  const rRepeatAll = createHarness({}, { repeat: "all" });
  assert.deepEqual(await rRepeatAll.controller.topUp(true), { kind: "stopped", reason: "repeatAllInOrder" });
  await rRepeatAll.controller.advance(true);
  assert.equal(rRepeatAll.scheduledDelays.length, 0);

  const rStopAtEnd = createHarness({ fetchRelated: async () => { throw new Error("boom"); } });
  rStopAtEnd.setStopAtEnd(true);
  await rStopAtEnd.controller.advance(true);
  assert.equal(rStopAtEnd.scheduledDelays.length, 0);

  const rHolds = createHarness({ fetchRelated: async () => { throw new Error("boom"); } });
  rHolds.setHolds(1);
  await rHolds.controller.advance(true);
  assert.equal(rHolds.scheduledDelays.length, 0);

  const rRepeatOne = createHarness(
    { fetchRelated: async () => { throw new Error("boom"); } },
    { repeat: "one" },
  );
  await rRepeatOne.controller.advance(true);
  assert.equal(rRepeatOne.scheduledDelays.length, 0);
});

test("station queue source keeps autopilot and retries active even when autopilot preference is off", async () => {
  const rec = makeTrack(301, "Station Artist", "Station Next");
  let calls = 0;
  const station = createHarness(
    {
      fetchRelated: async () => {
        calls++;
        if (calls === 1) throw new Error("station blip");
        return [rec];
      },
    },
    { source: { kind: "station", seedId: 1 } },
    { autopilotEnabled: false },
  );

  await station.controller.advance(true);
  assert.equal(station.pausedCount, 0);
  assert.deepEqual(station.scheduledDelays, [10]);
  await station.flushNextTimer();
  assert.deepEqual(station.started, [1]);
  assert.equal(station.state.queue[1]?.id, 301);
});

test("retry aborted by intentional stop calls onStopPaused so loading state never sticks", async () => {
  const h = createHarness({
    fetchRelated: async () => {
      throw new Error("offline");
    },
  });
  await h.controller.advance(true);
  assert.equal(h.controller.hasActiveRetry(), true);
  assert.equal(h.pausedCount, 0);

  // User opens lyrics editor (holds = 1) while retry timer is pending.
  h.setHolds(1);
  await h.flushNextTimer();
  assert.equal(h.pausedCount, 1);
  assert.equal(h.controller.hasActiveRetry(), false);
});

test("concurrent advance calls do not leak duplicate retry timers", async () => {
  let resolveFirst!: () => void;
  const gate = new Promise<void>((r) => {
    resolveFirst = r;
  });
  let calls = 0;
  const h = createHarness({
    fetchRelated: async () => {
      calls++;
      if (calls === 1) await gate;
      throw new Error("still offline");
    },
  });

  const p1 = h.controller.advance(true);
  const p2 = h.controller.advance(true);
  resolveFirst();
  await Promise.all([p1, p2]);

  // Only the second advance call should schedule a retry timer; the first was superseded.
  assert.equal(h.scheduledDelays.length, 1);
  assert.equal(h.controller.hasActiveRetry(), true);
});

test("topUp passes scoringVersion and emits picked telemetry metadata on added tracks", async () => {
  const rec = makeTrack(401, "Picked Artist", "Picked Track");
  const pickedCalls: unknown[] = [];
  let seenVersion: string | undefined;
  const h = createHarness({
    fetchRelated: async () => [rec],
    getAutopilotScoringVersion: () => "v2",
    rankAutopilotCandidates: (lists, opts) => {
      seenVersion = opts.scoringVersion;
      return rankAutopilotCandidates(lists, opts);
    },
    onAutopilotPicked: (picks) => {
      pickedCalls.push(picks);
    },
  });

  const outcome = await h.controller.topUp(true);
  assert.deepEqual(outcome, { kind: "filled" });
  assert.equal(seenVersion, "v2");
  assert.equal(pickedCalls.length, 1);
  const firstBatch = pickedCalls[0] as { track: Track; scoringVersion: string; seedIds: number[] }[];
  assert.equal(firstBatch.length, 1);
  assert.equal(firstBatch[0]?.track.id, 401);
  assert.equal(firstBatch[0]?.scoringVersion, "v2");
  assert.deepEqual(firstBatch[0]?.seedIds, [1]);
});

test("exact 20th empty pending batch returns guardExhausted instead of filled", async () => {
  const exact20Batches = Array.from({ length: 20 * 20 }, (_, i) => 5000 + i);
  const h = createHarness(
    {
      fetchTracks: async () => [],
    },
    { pending: exact20Batches },
  );
  const outcome = await h.controller.topUp(true);
  assert.deepEqual(outcome, { kind: "failed", reason: "guardExhausted" });
});

test("topUp sets isFirstBatch true when autoFrom < 0 and false on subsequent autopilot batches", async () => {
  const firstFlags: Array<boolean | undefined> = [];
  let nextId = 700;
  const h = createHarness(
    {
      fetchRelated: async () => [makeTrack(nextId++, "Rel Artist", `Rel ${nextId}`)],
      rankAutopilotCandidates: (lists, opts) => {
        firstFlags.push(opts.isFirstBatch);
        return rankAutopilotCandidates(lists, opts);
      },
    },
    { autoFrom: -1 },
  );

  await h.controller.topUp(true);
  assert.equal(h.state.autoFrom, 1);
  // First iteration saw autoFrom < 0 (true); subsequent iterations after autoFrom=1 saw autoFrom >= 0 (false).
  assert.deepEqual(firstFlags, [true, false, false]);
});

test("Step 2.4: aheadAuto=5 triggers early refill in autopilot zone, requests batch limit 4, and skips Stage 3 telemetry", async () => {
  // 1. Normal list playback with 4 tracks ahead does NOT refill when ahead=3 and aheadAuto=5.
  let pageCalls = 0;
  const normalList = createHarness(
    {
      ahead: 3,
      aheadAuto: 5,
      fetchPage: async () => {
        pageCalls++;
        return { items: [makeTrack(900)], next: null };
      },
    },
    {
      queue: [1, 2, 3, 4, 5].map((id) => makeTrack(id)),
      index: 0, // 4 tracks ahead (> ahead=3)
      source: { kind: "playlist", playlistId: 1, cursor: "next-cursor" },
      autoFrom: -1,
    },
  );
  await normalList.controller.topUp(false);
  assert.equal(pageCalls, 0);

  // 2. Autopilot zone (or approaching autopilot end with aheadAuto=5) refills when <= 5 ahead and requests limit 4.
  const requestedLimits: Array<number | undefined> = [];
  const autoQueue = createHarness(
    {
      ahead: 3,
      aheadAuto: 5,
      fetchRelated: async () => [makeTrack(801), makeTrack(802), makeTrack(803), makeTrack(804), makeTrack(805)],
      rankAutopilotCandidates: (lists, opts) => {
        requestedLimits.push(opts.limit);
        return rankAutopilotCandidates(lists, opts);
      },
    },
    {
      queue: [1, 2, 3, 4, 5].map((id) => makeTrack(id)),
      index: 0, // 4 tracks ahead (<= aheadAuto=5)
      autoFrom: 2,
    },
  );
  const autoOutcome = await autoQueue.controller.topUp(false);
  assert.deepEqual(autoOutcome, { kind: "filled" });
  assert.deepEqual(requestedLimits, [4]);
  assert.equal(autoQueue.state.queue.length, 9);

  // 3. Stage 3 emergency reserve fallback skips onAutopilotPicked telemetry callback.
  const telemetryBatches: unknown[] = [];
  const stage3 = createHarness(
    {
      ahead: 3,
      aheadAuto: 5,
      fetchRelated: async () => [],
      fetchUserTracks: async () => ({
        items: [makeTrack(601), makeTrack(602), makeTrack(603), makeTrack(604), makeTrack(605)],
        next: null,
      }),
      onAutopilotPicked: (picks) => telemetryBatches.push(picks),
    },
    { queue: [makeTrack(1, "Seed Artist", "Seed Song", 10)], index: 0 },
  );
  const s3Out = await stage3.controller.topUp(true);
  assert.deepEqual(s3Out, { kind: "filled" });
  assert.equal(stage3.state.queue.length, 6); // 1 seed + 5 reserve tracks to clear aheadAuto=5
  assert.equal(telemetryBatches.length, 0);
});

test("Step 2.6: topUp requests up to 5 seeds, blends track-station into RRF, and fails soft when track-station errors", async () => {
  const anchor = makeTrack(1, "Anchor Artist", "Anchor Song", 10);
  const prof1 = makeTrack(2, "Profile Artist 1", "Profile 1", 20);
  const prof2 = makeTrack(3, "Profile Artist 2", "Profile 2", 30);
  const liked = makeTrack(4, "Liked Artist", "Liked Song", 40);
  const completed = makeTrack(5, "Completed Artist", "Completed Song", 50);

  const relCalls: number[] = [];
  const stationCalls: number[] = [];
  const coOccur = makeTrack(901, "Co Artist", "Co-occurring Track", 901);
  const relOnlyTop = makeTrack(902, "Rel Top Artist", "Rel Top Track", 902);
  const stationOnly = makeTrack(903, "Station Only Artist", "Station Track", 903);

  // 1. Blends fetchTrackStation for the top seed (liked=1.35) into RRF, boosting co-occurring tracks,
  //    and passes up to 5 unique seeds into fetchRelated.
  const blended = createHarness(
    {
      ahead: 3,
      aheadAuto: 5,
      fetchRelated: async (id) => {
        relCalls.push(id);
        if (id === liked.id) return [relOnlyTop, coOccur];
        return [];
      },
      fetchTrackStation: async (id) => {
        stationCalls.push(id);
        if (id === liked.id) return [coOccur, stationOnly];
        return [];
      },
    },
    { queue: [anchor], index: 0 },
    {
      anchorTrack: anchor,
      tracksPlayedSinceStart: 4,
      sessionProfile: [anchor, prof2, prof1],
      likedSessionTracks: [liked],
      completedTracks: [completed],
      recentPlayedIds: [anchor.id, prof1.id, prof2.id, liked.id, completed.id],
    },
  );

  const prevRandom = Math.random;
  Math.random = () => 0;
  let blendOut;
  try {
    blendOut = await blended.controller.topUp(true);
  } finally {
    Math.random = prevRandom;
  }
  assert.deepEqual(blendOut, { kind: "filled" });
  assert.equal(relCalls.length >= 5, true);
  assert.deepEqual(new Set(relCalls.slice(0, 5)), new Set([1, 2, 3, 4, 5]));
  // Normal topUp fetches track-station once for the highest-weight seed (liked=4).
  assert.equal(stationCalls[0], liked.id);
  // Co-occurring track (901) beats relOnlyTop (902) because track-station + related co-occurrence boosts it.
  assert.equal(blended.state.queue[1]?.id, coOccur.id);
  assert.equal(blended.state.queue.some((t) => t.id === stationOnly.id), true);

  // 2. Refresh mode also fetches track-station for the 2nd highest-weight seed.
  const refreshStationCalls: number[] = [];
  const refreshed = createHarness(
    {
      ahead: 3,
      aheadAuto: 5,
      fetchRelated: async () => [makeTrack(950)],
      fetchTrackStation: async (id) => {
        refreshStationCalls.push(id);
        return [makeTrack(960 + id)];
      },
    },
    { queue: [anchor], index: 0 },
    {
      anchorTrack: anchor,
      tracksPlayedSinceStart: 4,
      sessionProfile: [anchor, prof2, prof1],
      likedSessionTracks: [liked],
      completedTracks: [completed],
      recentPlayedIds: [anchor.id, prof1.id, prof2.id, liked.id, completed.id],
    },
  );
  await refreshed.controller.topUp(true, { refresh: true });
  assert.deepEqual(refreshStationCalls.slice(0, 2), [liked.id, completed.id]);

  // 3. fetchTrackStation failure is non-fatal and autopilot still fills from fetchRelated.
  const stationFail = createHarness({
    fetchRelated: async () => [makeTrack(970, "Rel Artist", "Rel Track")],
    fetchTrackStation: async () => {
      throw new Error("404 station missing");
    },
  });
  const failOut = await stationFail.controller.topUp(true);
  assert.deepEqual(failOut, { kind: "filled" });
  assert.equal(stationFail.state.queue.some((t) => t.id === 970), true);

  // 4. Empty fetchRelated can still fill when fetchTrackStation returns playable candidates.
  const stationSaves = createHarness({
    fetchRelated: async () => [],
    fetchTrackStation: async () => [makeTrack(980, "Station Hero", "Station Song")],
  });
  const saveOut = await stationSaves.controller.topUp(true);
  assert.deepEqual(saveOut, { kind: "filled" });
  assert.equal(stationSaves.state.queue.some((t) => t.id === 980), true);
});

test("Offline autopilot uses downloaded tracks matching vibe and never injects un-downloaded likes", async () => {
  const seed = { ...makeTrack(501, "Fortuna812", "Ночь"), genre: "Hyperpop", tags: ["hyperpop", "indie"], plays: 50_000 };
  const vibeDownloaded = { ...makeTrack(502, "Юпи", "Зеркала"), genre: "Pop", tags: ["hyperpop", "indie"], plays: 45_000 };
  const offVibeDownloaded = { ...makeTrack(503, "madk1d", "Бро"), genre: "Hip-hop & Rap", tags: ["rap", "trap"], plays: 5_000_000 };
  const onlineOnlyLike = makeTrack(504, "Online Only", "Not Cached");

  let likesCalled = false;
  const offlineContinue = createHarness(
    {
      fetchRelated: async () => {
        throw new Error("offline");
      },
      fetchLikes: async () => {
        likesCalled = true;
        return { items: [onlineOnlyLike], next: null };
      },
      fetchOfflineTracks: async () => [seed, offVibeDownloaded, vibeDownloaded],
    },
    { queue: [seed], index: 0, source: { kind: "playlist", playlistId: "pl-offline", cursor: null } },
    { anchorTrack: seed, recentPlayedIds: [seed.id] },
  );

  const out = await offlineContinue.controller.topUp(true);
  assert.deepEqual(out, { kind: "filled" });
  assert.equal(likesCalled, false, "offline fallback must not inject un-downloaded online likes");
  assert.equal(offlineContinue.state.queue[1]?.id, vibeDownloaded.id, "vibe-matched downloaded track should rank ahead of off-vibe rap");

  // When all downloaded tracks on disk are already played, stop cleanly instead of spinning retries.
  const exhausted = createHarness(
    {
      fetchRelated: async () => {
        throw new Error("offline");
      },
      fetchLikes: async () => {
        likesCalled = true;
        return { items: [onlineOnlyLike], next: null };
      },
      fetchOfflineTracks: async () => [seed],
    },
    { queue: [seed], index: 0, source: { kind: "playlist", playlistId: "pl-offline", cursor: null } },
    { anchorTrack: seed, recentPlayedIds: [seed.id] },
  );
  const stopOut = await exhausted.controller.topUp(true);
  assert.deepEqual(stopOut, { kind: "stopped", reason: "offlineEmpty" });
  assert.equal(likesCalled, false);
});

test("Less like this preserves 6/6 neighboring recommendations, handles prefetch & cross removal, and supports Undo", async () => {
  const seed = makeTrack(100, "Fortuna812", "Glitter", 100);
  const rec1 = makeTrack(101, "Юпи", "Осколки", 101);
  const rec2 = makeTrack(102, "nyx812", "Pixel", 102);
  const madk1d = makeTrack(103, "madk1d", "Вирусный рэп", 103);
  const madk1dOther = makeTrack(104, "madk1d", "Другой трек", 103);
  const rec4 = makeTrack(105, "тени лета", "Стекло", 105);
  const rec5 = makeTrack(106, "кристалл", "Холод", 106);
  const rec6 = makeTrack(107, "лира", "Туман", 107);
  const playable = (t: Track | undefined) => !!t && (t.playability === "ok" || t.playability === "preview");

  // 7 upcoming recommendations (1 madk1d + 6 others + 1 queued track by same artist)
  const initialQueue = [seed, rec1, rec2, madk1d, madk1dOther, rec4, rec5, rec6];

  // 1. Cross removal (removeQueueTrackAt): removes ONLY the chosen track without recording rejection or artist penalty.
  const crossRemoved = removeQueueTrackAt({
    queue: initialQueue,
    index: 0,
    autoFrom: 1,
    repeat: "off",
    removeIndex: 3,
    playable,
  });
  assert.ok(crossRemoved);
  assert.deepEqual(
    crossRemoved.queue.map((t) => t.id),
    [100, 101, 102, 104, 105, 106, 107],
  );
  assert.equal(crossRemoved.autoFrom, 1);
  assert.equal(crossRemoved.nextTrackChanged, false, "removing middle track preserves prefetch");

  // Removing nearest next track (index + 1) DOES clear prefetch; removing last track preserves prefetch.
  const removeNearest = removeQueueTrackAt({
    queue: initialQueue,
    index: 0,
    autoFrom: 1,
    repeat: "off",
    removeIndex: 1,
    playable,
  });
  assert.equal(removeNearest?.nextTrackChanged, true, "removing nearest upcoming track must clear prefetch");

  const removeLast = removeQueueTrackAt({
    queue: initialQueue,
    index: 0,
    autoFrom: 1,
    repeat: "off",
    removeIndex: initialQueue.length - 1,
    playable,
  });
  assert.equal(removeLast?.nextTrackChanged, false, "removing last track must preserve prefetch");

  // 2. "Less like this" on madk1d: leaves all 6 other neighbors (including madk1dOther) in exact order.
  const sevenUpcoming = [seed, rec1, rec2, madk1d, rec4, rec5, rec6, makeTrack(108, "соня", "Свет", 108)];
  const softPenalties = new Map<string, number>();
  const rejectedIds = new Set<number>();
  const dislikedTrackIds = new Set<number>();
  const seedMults = new Map<number, number>([[seed.id, 1.0]]);

  const plan = planDislikeQueueTrack({
    queue: sevenUpcoming,
    index: 0,
    autoFrom: 1,
    repeat: "off",
    dislikeIndex: 3,
    playable,
  });
  assert.ok(plan);
  assert.equal(plan.wasPlaying, false);
  assert.equal(plan.nextTrackChanged, false);
  assert.deepEqual(
    plan.queue.slice(1).map((t) => t.id),
    [rec1.id, rec2.id, rec4.id, rec5.id, rec6.id, 108],
    "all 6 of 6 remaining neighbors must stay in exact order",
  );

  // Deduplicated click on same track ID does not double-stack or reset penalty, and seedMultipliers stay intact.
  const artistKey = primaryArtistKey(plan.target);
  const prevRem = softPenalties.get(artistKey) ?? 0;
  if (!dislikedTrackIds.has(plan.target.id)) {
    dislikedTrackIds.add(plan.target.id);
    rejectedIds.add(plan.target.id);
    applySoftArtistPenalty(softPenalties, artistKey, SOFT_ARTIST_PENALTY_DURATION);
  }
  assert.equal(softPenalties.get(artistKey), 5);
  assert.equal(seedMults.get(seed.id), 1.0, "seed multiplier of Fortuna812 must not drop");

  // Simulate decay by 2 recommendations, then repeated click on same track ID must not reset 3 -> 5.
  decaySoftArtistPenalties(softPenalties, 2);
  assert.equal(softPenalties.get(artistKey), 3);
  if (!dislikedTrackIds.has(plan.target.id)) {
    applySoftArtistPenalty(softPenalties, artistKey, SOFT_ARTIST_PENALTY_DURATION);
  }
  assert.equal(softPenalties.get(artistKey), 3, "repeated dislike on same track ID must be deduplicated");

  // 3. Undo restores track in exact original relative slot and reverts rejection + soft artist penalty.
  dislikedTrackIds.delete(plan.target.id);
  rejectedIds.delete(plan.target.id);
  revertSoftArtistPenalty(softPenalties, artistKey, prevRem);
  assert.equal(softPenalties.has(artistKey), false);
  assert.equal(rejectedIds.has(plan.target.id), false);

  const restored = applyUndoDislikeToQueue({
    queue: plan.queue,
    index: plan.index,
    autoFrom: plan.autoFrom,
    repeat: "off",
    target: plan.target,
    wasAuto: plan.wasAuto,
    prevNeighbor: plan.prevNeighbor,
    nextNeighbor: plan.nextNeighbor,
    originalIndex: plan.originalIndex,
    playable,
  });
  assert.deepEqual(
    restored.queue.map((t) => t.id),
    sevenUpcoming.map((t) => t.id),
  );
  assert.equal(restored.autoFrom, 1);

  // Calling undo a second time is an idempotent no-op.
  const restoredTwice = applyUndoDislikeToQueue({
    queue: restored.queue,
    index: restored.index,
    autoFrom: restored.autoFrom,
    repeat: "off",
    target: plan.target,
    wasAuto: plan.wasAuto,
    prevNeighbor: plan.prevNeighbor,
    nextNeighbor: plan.nextNeighbor,
    originalIndex: plan.originalIndex,
    playable,
  });
  assert.deepEqual(restoredTwice.queue.map((t) => t.id), sevenUpcoming.map((t) => t.id));
});

test("Disliking last of 12 station tracks preserves the other 11, manual insertions, and Fortuna seed weight", async () => {
  const fortuna = makeTrack(1000, "Fortuna812", "Start", 1000);
  const manualTrack = makeTrack(1099, "Manual Guest", "Manual Track", 1099);
  const stationTracks = Array.from({ length: 12 }, (_, i) =>
    makeTrack(1100 + i, i === 5 ? "Guest" : "Fortuna812", `Track ${i}`, i === 5 ? 2000 : 1000),
  );
  // Queue: [seed, manualTrack, ...12 station tracks], autoFrom = 2
  const queue = [fortuna, manualTrack, ...stationTracks];
  const playable = (t: Track | undefined) => !!t && (t.playability === "ok" || t.playability === "preview");

  // Dislike the last of the 12 station tracks.
  const lastPlan = planDislikeQueueTrack({
    queue,
    index: 0,
    autoFrom: 2,
    repeat: "off",
    dislikeIndex: queue.length - 1,
    playable,
  });
  assert.ok(lastPlan);
  assert.equal(lastPlan.queue.length, 13, "only the 12th station track should be removed");
  assert.equal(lastPlan.queue[1]?.id, manualTrack.id, "manual insertion stays put");
  assert.equal(lastPlan.autoFrom, 2, "autoFrom preserved when removing after autoFrom");

  // Removing manual track before autoFrom shifts autoFrom cleanly from 2 -> 1.
  const removeManual = removeQueueTrackAt({
    queue: lastPlan.queue,
    index: 0,
    autoFrom: lastPlan.autoFrom,
    repeat: "off",
    removeIndex: 1,
    playable,
  });
  assert.ok(removeManual);
  assert.equal(removeManual.autoFrom, 1);

  // Removing the first autopilot track at index 1 keeps autoFrom = 1 when more auto tracks follow, else -1.
  const removeFirstAuto = removeQueueTrackAt({
    queue: removeManual.queue,
    index: 0,
    autoFrom: removeManual.autoFrom,
    repeat: "off",
    removeIndex: 1,
    playable,
  });
  assert.ok(removeFirstAuto);
  assert.equal(removeFirstAuto.autoFrom, 1);

  const tinyTail = removeQueueTrackAt({
    queue: [fortuna, stationTracks[0]!],
    index: 0,
    autoFrom: 1,
    repeat: "off",
    removeIndex: 1,
    playable,
  });
  assert.equal(tinyTail?.autoFrom, -1);
});

test("Late/parallel topUp never re-inserts a track rejected while async lookups were in flight", async () => {
  const seed = makeTrack(1, "Fortuna812", "Seed", 10);
  const dislikedInFlight = makeTrack(201, "madk1d", "Rejected Mid-Flight", 20);
  const cleanPick = makeTrack(202, "Юпи", "Clean Pick", 30);

  let releaseRelated!: () => void;
  const gate = new Promise<void>((r) => {
    releaseRelated = r;
  });

  const h = createHarness(
    {
      fetchRelated: async () => {
        await gate;
        return [dislikedInFlight, cleanPick];
      },
      rankAutopilotCandidatesDetailed,
      decaySoftArtistPenalties,
    },
    { queue: [seed], index: 0 },
    { anchorTrack: seed, recentPlayedIds: [seed.id] },
  );

  const pendingTopUp = h.controller.topUp(true);
  // While fetchRelated is in flight, user rejects track 201 (without even needing rebuildGen to cancel).
  h.signals.rejectedIds.add(dislikedInFlight.id);
  releaseRelated();
  const outcome = await pendingTopUp;

  assert.deepEqual(outcome, { kind: "filled" });
  assert.equal(h.state.queue.some((t) => t.id === dislikedInFlight.id), false, "rejected track must never enter queue");
  assert.equal(h.state.queue.some((t) => t.id === cleanPick.id), true);

  // Also verify rebuildGen bump drops late response completely.
  let releaseSecond!: () => void;
  const gate2 = new Promise<void>((r) => {
    releaseSecond = r;
  });
  const h2 = createHarness(
    {
      fetchRelated: async () => {
        await gate2;
        return [makeTrack(203, "Late Artist", "Late Track", 40)];
      },
    },
    { queue: [seed], index: 0 },
  );
  const p2 = h2.controller.topUp(true);
  h2.bumpRebuild();
  releaseSecond();
  assert.deepEqual(await p2, { kind: "stopped", reason: "rebuilt" });
  assert.equal(h2.state.queue.length, 1);
});

test("fallback3 (likes) uses rankFallbackCandidatesDetailed so madk1d does not immediately take the freed slot", async () => {
  const seed = { ...makeTrack(1, "Fortuna812", "Glitter", 10), genre: "Hyperpop", tags: ["hyperpop", "indie"], plays: 20_000 };
  const madk1dOther = { ...makeTrack(501, "madk1d", "Другая песня", 50), genre: "Hip-Hop & Rap", tags: ["rap"], plays: 5_000_000 };
  const alt1 = { ...makeTrack(502, "nyx812", "Stars", 51), genre: "Pop", tags: ["hyperpop"], plays: 22_000 };
  const alt2 = { ...makeTrack(503, "юпи", "Осколки", 52), genre: "Pop", tags: ["indie"], plays: 18_000 };
  const alt3 = { ...makeTrack(504, "кристалл", "Холод", 53), genre: "Electronic", tags: ["hyperpop"], plays: 21_000 };
  const alt4 = { ...makeTrack(505, "тени лета", "Стекло", 54), genre: "Pop", tags: ["indie"], plays: 19_000 };

  const softPenalties = new Map<string, number>();
  applySoftArtistPenalty(softPenalties, "madk1d", SOFT_ARTIST_PENALTY_DURATION);

  const h = createHarness(
    {
      fetchRelated: async () => [],
      fetchUserTracks: async () => emptyPage(),
      // Even though shuffled puts madk1dOther FIRST in fallback likes, ranking must push it down!
      fetchLikes: async () => ({ items: [madk1dOther, alt1, alt2, alt3, alt4], next: null }),
      shuffled: (list) => [...list],
      rankAutopilotCandidatesDetailed,
      rankFallbackCandidatesDetailed,
      decaySoftArtistPenalties,
    },
    { queue: [seed], index: 0 },
    {
      anchorTrack: seed,
      recentPlayedIds: [seed.id],
      softPenalizedArtists: softPenalties,
    },
  );

  const prevRandom = Math.random;
  Math.random = () => 0;
  let outcome;
  try {
    outcome = await h.controller.topUp(true);
  } finally {
    Math.random = prevRandom;
  }
  assert.deepEqual(outcome, { kind: "filled" });
  const pickedIds = h.state.queue.slice(1).map((t) => t.id);
  assert.equal(pickedIds[0] !== madk1dOther.id, true, "another madk1d track must NOT immediately take the freed slot");
  assert.equal(pickedIds.includes(madk1dOther.id), false, "with 4 suitable alternatives, madk1d is pushed out of the 4-track refill");
  // Decay reduced soft penalty from 5 -> 1 after appending 4 tracks.
  assert.equal(softPenalties.get("madk1d"), 1);
});

test("100 paired topUp runs (Fortuna812 + madk1d): madk1d appears strictly less in first 5 picks after dislike and returns after decay", async () => {
  const seed = { ...makeTrack(1, "Fortuna812", "Glitter", 10), genre: "Hyperpop", tags: ["hyperpop", "underground"], plays: 20_000 };
  const madk1d1 = { ...makeTrack(2, "madk1d", "Трек 1", 20), genre: "Hyperpop", tags: ["hyperpop", "underground"], plays: 25_000 };
  const madk1d2 = { ...makeTrack(3, "madk1d", "Трек 2", 20), genre: "Hyperpop", tags: ["hyperpop", "underground"], plays: 24_000 };
  const madk1d3 = { ...makeTrack(4, "madk1d", "Трек 3", 20), genre: "Hyperpop", tags: ["hyperpop", "underground"], plays: 23_000 };
  const alts = Array.from({ length: 8 }, (_, i) => ({
    ...makeTrack(10 + i, `AltArtist${i}`, `AltSong ${i}`, 100 + i),
    genre: "Hyperpop",
    tags: ["hyperpop", "underground"],
    plays: 20_000 + i * 500,
  }));
  const pool = [madk1d1, madk1d2, madk1d3, ...alts];

  const countMadk1dInFirstFive = async (withDislike: boolean, runSeed: number): Promise<{ first5: number; afterDecay: number }> => {
    let rngState = runSeed + 1;
    const rng = () => {
      rngState = (rngState * 1664525 + 1013904223) >>> 0;
      return rngState / 0x1_0000_0000;
    };
    const soft = new Map<string, number>();
    if (withDislike) applySoftArtistPenalty(soft, "madk1d", SOFT_ARTIST_PENALTY_DURATION);
    const rejected = new Set<number>(withDislike ? [madk1d1.id] : []);

    const h = createHarness(
      {
        ahead: 3,
        aheadAuto: 5,
        fetchRelated: async () => pool,
        rankAutopilotCandidatesDetailed: (lists, opts) => rankAutopilotCandidatesDetailed(lists, { ...opts, rng }),
        decaySoftArtistPenalties,
      },
      { queue: [seed], index: 0, autoFrom: 1 },
      {
        anchorTrack: seed,
        recentPlayedIds: [seed.id],
        rejectedIds: rejected,
        softPenalizedArtists: soft,
      },
    );

    // Fill first batch (4 tracks), advance index, fill next batch (4 tracks) -> first 5 picks = slice(1, 6).
    await h.controller.topUp(true);
    h.state.index = h.state.queue.length - 3;
    await h.controller.topUp(true);
    const first5 = h.state.queue.slice(1, 6).filter((t) => primaryArtistKey(t) === "madk1d").length;
    assert.equal(soft.has("madk1d"), false, "after 5+ new picks soft penalty decays completely");

    // Advance further so another refill runs after decay.
    h.state.index = h.state.queue.length - 1;
    await h.controller.topUp(true);
    const afterDecay = h.state.queue.slice(9).filter((t) => primaryArtistKey(t) === "madk1d").length;
    return { first5, afterDecay };
  };

  let baselineTotal = 0;
  let dislikedTotal = 0;
  let restoredTotal = 0;
  for (let i = 0; i < 100; i++) {
    const base = await countMadk1dInFirstFive(false, i);
    const penal = await countMadk1dInFirstFive(true, i);
    baselineTotal += base.first5;
    dislikedTotal += penal.first5;
    restoredTotal += penal.afterDecay;
  }

  assert.ok(
    dislikedTotal < baselineTotal,
    `madk1d should appear strictly less in first 5 picks after dislike (${dislikedTotal} vs baseline ${baselineTotal})`,
  );
  assert.ok(restoredTotal > 0, `madk1d should become available again after 5-pick decay (got ${restoredTotal})`);
});

test("recomputeStationPacingFromQueue tracks lastGuestGlobalSlot accurately across removals and manual tracks", () => {
  const seed = makeTrack(1, "Fortuna812", "Seed", 10);
  const manual0 = makeTrack(2, "ManualGuest", "Manual 0", 20);
  const p0 = makeTrack(3, "Fortuna812", "P0", 10);
  const p1 = makeTrack(4, "Fortuna812", "P1", 10);
  const p2 = makeTrack(5, "Fortuna812", "P2", 10);
  const guest3 = makeTrack(6, "GuestArtist", "Guest 3", 30);
  const manual1 = makeTrack(7, "ManualGuest2", "Manual 1", 40);
  const p4 = makeTrack(8, "Fortuna812", "P4", 10);
  const manualSet = new WeakSet<Track>([manual0, manual1]);

  const queue = [seed, manual0, p0, p1, p2, guest3, manual1, p4];
  const pacing = recomputeStationPacingFromQueue(
    queue,
    2,
    queue.length,
    "fortuna812",
    10,
    (t) => manualSet.has(t),
    isArtistMatch,
  );
  assert.deepEqual(pacing, {
    autoCount: 5,
    primaryCount: 4,
    lastPickedWasGuest: false,
    lastGuestGlobalSlot: 3,
  });

  // Removing primary p1 shifts guest3 from slot 3 to slot 2.
  const withoutP1 = queue.filter((t) => t.id !== p1.id);
  const afterRemovePrimary = recomputeStationPacingFromQueue(
    withoutP1,
    2,
    withoutP1.length,
    "fortuna812",
    10,
    (t) => manualSet.has(t),
    isArtistMatch,
  );
  assert.deepEqual(afterRemovePrimary, {
    autoCount: 4,
    primaryCount: 3,
    lastPickedWasGuest: false,
    lastGuestGlobalSlot: 2,
  });

  // Removing guest3 clears lastGuestGlobalSlot back to null.
  const withoutGuest = withoutP1.filter((t) => t.id !== guest3.id);
  const afterRemoveGuest = recomputeStationPacingFromQueue(
    withoutGuest,
    2,
    withoutGuest.length,
    "fortuna812",
    10,
    (t) => manualSet.has(t),
    isArtistMatch,
  );
  assert.deepEqual(afterRemoveGuest, {
    autoCount: 3,
    primaryCount: 3,
    lastPickedWasGuest: false,
    lastGuestGlobalSlot: null,
  });
});

test("station start with repeat === 'all' populates initial 12 tracks while non-station repeat === 'all' stops", async () => {
  const seed = makeTrack(1, "Fortuna812", "Glitter", 10);
  const catalog = Array.from({ length: 15 }, (_, i) =>
    makeTrack(100 + i, "Fortuna812", `Fortuna ${i}`, 10),
  );
  const related = Array.from({ length: 6 }, (_, i) =>
    makeTrack(200 + i, `Guest ${i}`, `Guest Song ${i}`, 200 + i),
  );

  const station = {
    seed,
    artistKey: "fortuna812",
    userId: 10,
    artistName: "Fortuna812",
    catalogTracks: [] as Track[],
    catalogCursor: null,
    catalogSearchCursor: null,
    catalogLoaded: false,
    catalogExhausted: false,
    catalogMode: "userTracks" as const,
    seenCatalogCursors: [],
    autoCount: 0,
    primaryCount: 0,
    lastPickedWasGuest: false,
    lastGuestGlobalSlot: null,
  };

  const hStation = createHarness(
    {
      ahead: 3,
      aheadAuto: 5,
      fetchUserTracks: async () => ({ items: catalog, next: null }),
      fetchRelated: async () => related,
      isArtistMatch,
      rankAutopilotCandidatesDetailed,
      updateStation: (patch) => Object.assign(station, patch),
    },
    {
      queue: [seed],
      index: 0,
      source: { kind: "station", seedId: seed.id },
      autoFrom: -1,
      repeat: "all",
    },
    {
      anchorTrack: seed,
      sessionProfile: [seed],
      recentPlayedIds: [seed.id],
      station,
    },
  );

  const out = await hStation.controller.topUp(true);
  assert.deepEqual(out, { kind: "filled" });
  assert.equal(hStation.state.queue.length, 13, "initial station batch must populate 12 tracks under repeat === 'all'");
  assert.equal(hStation.state.autoFrom, 1);

  // Subsequent top-up after autoFrom >= 0 stops cleanly under repeat === 'all'.
  hStation.state.index = hStation.state.queue.length - 2;
  assert.deepEqual(await hStation.controller.topUp(true), { kind: "stopped", reason: "repeatAllInOrder" });

  // Non-station queue with repeat === 'all' still stops immediately.
  const hNormal = createHarness(
    { ahead: 3, aheadAuto: 5 },
    { queue: [seed], index: 0, source: { kind: "static" }, autoFrom: -1, repeat: "all" },
  );
  assert.deepEqual(await hNormal.controller.topUp(true), { kind: "stopped", reason: "repeatAllInOrder" });
});

test("manual insertions after index preserve autoFrom and station pacing, and rebuild cancels in-flight station topUp", async () => {
  const seed = makeTrack(1, "Fortuna812", "Seed", 10);
  const p0 = makeTrack(2, "Fortuna812", "P0", 10);
  const p1 = makeTrack(3, "Fortuna812", "P1", 10);
  const manualAfterPlaying = makeTrack(4, "ManualArtist", "Play Next", 40);
  const p2 = makeTrack(5, "Fortuna812", "P2", 10);
  const guest3 = makeTrack(6, "GuestArtist", "Guest 3", 30);
  const manualSet = new WeakSet<Track>([manualAfterPlaying]);

  // Preserving autoFrom=1 when playing p1 (index=2) and inserting manualAfterPlaying at index 3
  // retains played station tracks [1..2] so primaryCount=3 and guest3 is slot 3 (not reset to 0).
  const queueWithManual = [seed, p0, p1, manualAfterPlaying, p2, guest3];
  const pacing = recomputeStationPacingFromQueue(
    queueWithManual,
    1,
    queueWithManual.length,
    "fortuna812",
    10,
    (t) => manualSet.has(t),
    isArtistMatch,
  );
  assert.deepEqual(pacing, {
    autoCount: 4,
    primaryCount: 3,
    lastPickedWasGuest: true,
    lastGuestGlobalSlot: 3,
  });

  // Simulates removeAt() bumping rebuild while a station topUp is in flight: stale pacing and removed track are dropped.
  const removedTrack = makeTrack(50, "Fortuna812", "Removed While In Flight", 10);
  const station = {
    seed,
    artistKey: "fortuna812",
    userId: 10,
    artistName: "Fortuna812",
    catalogTracks: [] as Track[],
    catalogCursor: null,
    catalogSearchCursor: null,
    catalogLoaded: false,
    catalogExhausted: false,
    catalogMode: "userTracks" as const,
    seenCatalogCursors: [],
    autoCount: 1,
    primaryCount: 1,
    lastPickedWasGuest: false,
    lastGuestGlobalSlot: null as number | null,
  };
  let releaseFetch!: () => void;
  const gate = new Promise<void>((r) => {
    releaseFetch = r;
  });
  let stationUpdated = false;

  const h = createHarness(
    {
      fetchUserTracks: async () => {
        await gate;
        return { items: [removedTrack], next: null };
      },
      fetchRelated: async () => [],
      isArtistMatch,
      rankAutopilotCandidatesDetailed,
      updateStation: (patch) => {
        stationUpdated = true;
        Object.assign(station, patch);
      },
    },
    {
      queue: [seed, p0],
      index: 0,
      source: { kind: "station", seedId: seed.id },
      autoFrom: 1,
    },
    {
      anchorTrack: seed,
      sessionProfile: [seed],
      recentPlayedIds: [seed.id, p0.id],
      station,
    },
  );

  const pending = h.controller.topUp(true);
  // removeAt() removes p0, bumps rebuild, cancels retry, and recomputes pacing before async fetch resolves.
  h.state.queue = [seed];
  h.state.autoFrom = -1;
  h.bumpRebuild();
  releaseFetch();

  const out = await pending;
  assert.deepEqual(out, { kind: "stopped", reason: "rebuilt" });
  assert.equal(stationUpdated, false, "cancelled in-flight topUp must not overwrite recomputed station pacing");
  assert.deepEqual(
    h.state.queue.map((t) => t.id),
    [seed.id],
  );
});
