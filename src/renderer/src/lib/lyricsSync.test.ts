import assert from "node:assert/strict";
import { test } from "node:test";
import type { LyricsSyncBefore } from "../../../shared/ipc.ts";
import type { Lyrics, SyncRequest, SyncResult } from "../../../shared/types.ts";
import {
  applySyncOutcome,
  buildSyncRequest,
  runLyricsSync,
  type SyncLyricsDeps,
} from "./lyricsSync.ts";

function makeReq(overrides: Partial<SyncRequest> = {}): SyncRequest {
  return {
    trackId: 1001,
    source: "lrclib",
    lyricsId: 55,
    plain: "first line\nsecond line",
    ...overrides,
  };
}

function makePlainLyrics(overrides: Partial<Lyrics> = {}): Lyrics {
  return {
    id: 55,
    artist: "Artist",
    title: "Song",
    synced: null,
    plain: "first line\nsecond line",
    instrumental: false,
    source: "lrclib",
    ...overrides,
  };
}

test("lyricsSync:before state machine covers miss, ready, noMatch, and unavailable reasons", async () => {
  const req = makeReq();
  const aligned: SyncResult = {
    lines: [
      { t: 1.0, text: "first line" },
      { t: 3.5, text: "second line" },
    ],
  };

  // 1. ready: returns cached result without decoding or calling run
  {
    let decoded = 0;
    let ran = 0;
    const beforePayload = JSON.parse(JSON.stringify({ state: "ready", result: aligned })) as LyricsSyncBefore;
    const deps: SyncLyricsDeps = {
      before: async () => beforePayload,
      decode: async () => {
        decoded += 1;
        return new Float32Array([0.1]);
      },
      run: async () => {
        ran += 1;
        return aligned;
      },
      cancel: async () => undefined,
    };
    const outcome = await runLyricsSync(req, new AbortController().signal, deps);
    assert.deepEqual(outcome, { state: "ready", result: aligned });
    assert.equal(decoded, 0);
    assert.equal(ran, 0);
  }

  // 2. miss: decodes once and runs alignment once
  {
    let decoded = 0;
    let ran = 0;
    const beforePayload = JSON.parse(JSON.stringify({ state: "miss" })) as LyricsSyncBefore;
    const deps: SyncLyricsDeps = {
      before: async () => beforePayload,
      decode: async () => {
        decoded += 1;
        return new Float32Array(1600);
      },
      run: async (_q, _pcm, force) => {
        ran += 1;
        assert.equal(force, undefined);
        return aligned;
      },
      cancel: async () => undefined,
    };
    const outcome = await runLyricsSync(req, new AbortController().signal, deps);
    assert.deepEqual(outcome, { state: "ready", result: aligned });
    assert.equal(decoded, 1);
    assert.equal(ran, 1);
  }

  // 3. noMatch: preserves plain lyrics across reopens without decoding/running; manual force retries
  {
    let decoded = 0;
    let ran = 0;
    const beforePayload = JSON.parse(JSON.stringify({ state: "noMatch" })) as LyricsSyncBefore;
    const deps: SyncLyricsDeps = {
      before: async () => beforePayload,
      decode: async () => {
        decoded += 1;
        return new Float32Array(1600);
      },
      run: async (_q, _pcm, force) => {
        ran += 1;
        assert.equal(force, true);
        return aligned;
      },
      cancel: async () => undefined,
    };

    // Reopening panel multiple times does not trigger automatic retries.
    for (let i = 0; i < 3; i++) {
      const outcome = await runLyricsSync(req, new AbortController().signal, deps);
      assert.deepEqual(outcome, { state: "noMatch" });
    }
    assert.equal(decoded, 0);
    assert.equal(ran, 0);

    // Explicit manual retry passes force=true and runs alignment.
    const retried = await runLyricsSync(req, new AbortController().signal, deps, { force: true });
    assert.deepEqual(retried, { state: "ready", result: aligned });
    assert.equal(decoded, 1);
    assert.equal(ran, 1);
  }

  // 4. unavailable: distinguishes disabled, missingModel, and unsupported without running even with force
  for (const reason of ["disabled", "missingModel", "unsupported"] as const) {
    let decoded = 0;
    let ran = 0;
    const beforePayload = JSON.parse(JSON.stringify({ state: "unavailable", reason })) as LyricsSyncBefore;
    const deps: SyncLyricsDeps = {
      before: async () => beforePayload,
      decode: async () => {
        decoded += 1;
        return new Float32Array(1600);
      },
      run: async () => {
        ran += 1;
        return aligned;
      },
      cancel: async () => undefined,
    };
    const outcome = await runLyricsSync(req, new AbortController().signal, deps, { force: true });
    assert.deepEqual(outcome, { state: "unavailable", reason });
    assert.equal(decoded, 0);
    assert.equal(ran, 0);
  }
});

test("aborted or snipped runs cancel cleanly without reporting noMatch", async () => {
  const req = makeReq();

  // Snipped preview (null PCM) yields unavailable without calling run.
  {
    let ran = 0;
    const deps: SyncLyricsDeps = {
      before: async () => ({ state: "miss" }),
      decode: async () => null,
      run: async () => {
        ran += 1;
        return null;
      },
      cancel: async () => undefined,
    };
    const outcome = await runLyricsSync(req, new AbortController().signal, deps);
    assert.deepEqual(outcome, { state: "unavailable", reason: "unsupported" });
    assert.equal(ran, 0);
  }

  // Aborting while run is in flight invokes cancel() and returns cancelled (not noMatch).
  {
    const ctrl = new AbortController();
    let cancelCalled = 0;
    const deps: SyncLyricsDeps = {
      before: async () => ({ state: "miss" }),
      decode: async () => new Float32Array(1600),
      run: async () => {
        ctrl.abort();
        return null;
      },
      cancel: async () => {
        cancelCalled += 1;
      },
    };
    const outcome = await runLyricsSync(req, ctrl.signal, deps);
    assert.deepEqual(outcome, { state: "cancelled" });
    assert.equal(cancelCalled, 1);
  }

  // Aborting inside decode throws AbortError -> treated as cancelled, never calls run.
  {
    const ctrl = new AbortController();
    let ran = 0;
    const deps: SyncLyricsDeps = {
      before: async () => ({ state: "miss" }),
      decode: async () => {
        ctrl.abort();
        throw new Error("aborted");
      },
      run: async () => {
        ran += 1;
        return null;
      },
      cancel: async () => undefined,
    };
    const outcome = await runLyricsSync(req, ctrl.signal, deps);
    assert.deepEqual(outcome, { state: "cancelled" });
    assert.equal(ran, 0);
  }
});

test("buildSyncRequest and applySyncOutcome preserve manual and community timings", () => {
  const manualOwn = makePlainLyrics({
    source: "own",
    id: 0,
    synced: [{ t: 1.2, text: "my timed line" }],
  });
  const manualCommunity = makePlainLyrics({
    source: "community",
    id: 0,
    synced: [{ t: 2.0, text: "community line" }],
  });

  assert.equal(buildSyncRequest(manualOwn, 999), null);
  assert.equal(buildSyncRequest(manualCommunity, 999), null);

  const syncedByWhisper = {
    state: "ready" as const,
    result: { lines: [{ t: 9.0, text: "overwritten?" }] },
  };
  assert.equal(applySyncOutcome(manualOwn, syncedByWhisper, 180_000), manualOwn);
  assert.equal(applySyncOutcome(manualCommunity, syncedByWhisper, 180_000), manualCommunity);

  // Plain LRCLIB lyrics receive aligned lines on ready and remain plain on noMatch.
  const plain = makePlainLyrics();
  const req = buildSyncRequest(plain, 1001);
  assert.ok(req);
  assert.equal(req.trackId, 1001);

  const applied = applySyncOutcome(plain, syncedByWhisper, 180_000);
  assert.equal(applied?.aligned, true);
  assert.deepEqual(applied?.synced, [{ t: 9.0, text: "overwritten?" }]);
  assert.equal(applySyncOutcome(plain, { state: "noMatch" }, 180_000), plain);

  // Source-timed LRCLIB lyrics get fitted when largestMove >= 1s.
  const lrclibTimed = makePlainLyrics({
    source: "lrclib",
    synced: [
      { t: 10, text: "first line" },
      { t: 20, text: "second line" },
    ],
  });
  const fittedOutcome = { state: "ready" as const, result: { scale: 1, shift: 2.5 } };
  const fitted = applySyncOutcome(lrclibTimed, fittedOutcome, 180_000);
  assert.deepEqual(fitted?.fitted, { scale: 1, shift: 2.5 });
  assert.deepEqual(fitted?.synced?.map((l) => l.t), [12.5, 22.5]);
});
