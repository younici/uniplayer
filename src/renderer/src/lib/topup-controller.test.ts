import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page, Track } from "../../../shared/types.ts";
import {
  isAlteredVersion,
  normalizeTrackKey,
  pickWeightedAutopilotSeeds,
  primaryArtistKey,
  rankAutopilotCandidates,
} from "./autopilot.ts";
import { artistKey, spaceBatch } from "./smart-shuffle.ts";
import {
  createTopUpController,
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
