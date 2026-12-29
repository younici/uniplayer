import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { afterEach, beforeEach, test } from "node:test";
import { create } from "zustand";
import type { StreamInfo, Track } from "../../../shared/types.ts";

// ---- Minimal DOM / Tauri / Sky test environment -------------------------------------------------------------------

class StubAudio {
  preload = "auto";
  crossOrigin: string | null = null;
  volume = 1;
  playbackRate = 1;
  preservesPitch = true;
  paused = true;
  ended = false;
  readyState = 0;
  currentTime = 0;
  duration = Number.NaN;
  addEventListener() {}
  removeAttribute() {}
  load() {}
  pause() {
    this.paused = true;
  }
  play() {
    this.paused = false;
    return Promise.resolve();
  }
  setSinkId() {
    return Promise.resolve();
  }
}

const g = globalThis as Record<string, unknown>;
let docHidden = false;
const docListeners = new Map<string, Set<() => void>>();

g.Audio = StubAudio;
g.window = {
  __TAURI_INTERNALS__: { invoke: async () => undefined },
  setTimeout: globalThis.setTimeout.bind(globalThis),
  clearTimeout: globalThis.clearTimeout.bind(globalThis),
  setInterval: globalThis.setInterval.bind(globalThis),
  clearInterval: globalThis.clearInterval.bind(globalThis),
};
g.document = {
  get hidden() {
    return docHidden;
  },
  get visibilityState() {
    return docHidden ? "hidden" : "visible";
  },
  documentElement: { dataset: {} },
  hasFocus: () => true,
  addEventListener(ev: string, cb: () => void) {
    let set = docListeners.get(ev);
    if (!set) {
      set = new Set();
      docListeners.set(ev, set);
    }
    set.add(cb);
  },
};

let currentUserAgent = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)";
Object.defineProperty(globalThis, "navigator", {
  configurable: true,
  value: {
    get userAgent() {
      return currentUserAgent;
    },
  },
});

const sentCommands: unknown[] = [];
const nativeEventListeners = new Set<(payload: unknown) => void>();
let streamHandler: (id: number) => Promise<StreamInfo> = async (id) => ({
  url: `https://stream.test/${id}.mp3`,
  protocol: "progressive",
  snipped: false,
});
const skyCalls: Array<{ channel: string; args: unknown[] }> = [];

g.__crossfadeTestBridge = {
  call: async (channel: string, ...args: unknown[]) => {
    skyCalls.push({ channel, args });
    if (channel === "data:stream") return streamHandler(args[0] as number);
    if (channel === "data:likes" || channel === "data:userLikes" || channel === "data:userTracks" || channel === "data:playlistTracks" || channel === "data:feed" || channel === "data:search") {
      return { items: [], nextCursor: null };
    }
    if (
      channel === "data:tracks" ||
      channel === "data:related" ||
      channel === "data:trackStation" ||
      channel === "data:alternatives" ||
      channel === "data:sourceIds" ||
      channel === "offline:tracks"
    ) {
      return [];
    }
    return undefined;
  },
  invokeRaw: async (channel: string, ...args: unknown[]) => {
    if (channel === "audio:command") {
      sentCommands.push(args[0]);
      return undefined;
    }
    if (channel === "audio:position") return null;
    return undefined;
  },
  onRaw: (eventName: string, listener: (payload: unknown) => void) => {
    if (eventName === "audio:event") nativeEventListeners.add(listener);
    return () => {
      if (eventName === "audio:event") nativeEventListeners.delete(listener);
    };
  },
  on: () => () => {},
  errorCode: () => "unknown",
  useLikes: create(() => ({ ids: new Set<number>(), ready: false })),
  useConnect: create(() => ({
    state: { connected: false, selfId: null, activeDevice: null, devices: [], playback: null, now: 0 },
    receivedAt: 0,
  })),
  connectActions: { isRemoteControlling: () => false, command: async () => {} },
  notifySeek: () => {},
  useUi: create(() => ({ showToast: () => {}, noteSkipped: () => {} })),
};

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "@shared/ipc") return nextResolve(new URL("../../../shared/ipc.ts", import.meta.url).href, context);
    if (specifier === "@shared/platform") return nextResolve(new URL("../../../shared/platform.ts", import.meta.url).href, context);
    if (specifier === "@shared/types") return nextResolve(new URL("../../../shared/types.ts", import.meta.url).href, context);
    if (specifier === "@/audio/engine") return nextResolve(new URL("./engine.ts", import.meta.url).href, context);
    if (specifier === "@/lib/sky" || specifier === "./sky") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,const b = globalThis.__crossfadeTestBridge; export const call = b.call; export const invokeRaw = b.invokeRaw; export const onRaw = b.onRaw; export const on = b.on; export const errorCode = b.errorCode;",
      };
    }
    if (specifier === "@/lib/activity") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const getActivity = () => 'active'; export const subscribeActivity = () => () => {};",
      };
    }
    if (specifier === "@/i18n") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const tr = { connectFailed: 'connectFailed' };",
      };
    }
    if (specifier === "@/lib/hidden") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const isHidden = () => false;",
      };
    }
    if (specifier === "./likes") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const useLikes = globalThis.__crossfadeTestBridge.useLikes;",
      };
    }
    if (specifier === "./connect") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,const b = globalThis.__crossfadeTestBridge; export const useConnect = b.useConnect; export const connectActions = b.connectActions; export const notifySeek = b.notifySeek;",
      };
    }
    if (specifier === "./ui") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const useUi = globalThis.__crossfadeTestBridge.useUi;",
      };
    }
    if (specifier.startsWith("@/lib/")) {
      return nextResolve(new URL(`../lib/${specifier.slice("@/lib/".length)}.ts`, import.meta.url).href, context);
    }
    if (specifier.startsWith("./") && (context.parentURL.includes("/state/") || context.parentURL.includes("/lib/")) && !specifier.endsWith(".ts")) {
      return nextResolve(`${specifier}.ts`, context);
    }
    return nextResolve(specifier, context);
  },
});

const engine = await import("./engine.ts");
const { holdTrack, player, roomPlayer, stopAfterTrack, usePlayer, usePosition, useSubs } = await import("../state/player.ts");
const { useSettings } = await import("../state/settings.ts");
const playerEvents = engine.bindEngine({
  loading: () => {},
  playing: () => {},
  paused: () => {},
  ended: () => {},
  duration: () => {},
  time: () => {},
  error: () => {},
  peekNext: () => null,
  snippet: () => {},
  advanced: () => {},
})!;
engine.bindEngine(playerEvents);

function makeTrack(id: number, durationMs = 24_000, overrides: Partial<Track> = {}): Track {
  return {
    id,
    title: `Track ${id}`,
    artist: `Artist ${id}`,
    user: { id: 10 + id, username: `Artist ${id}`, permalinkUrl: `https://soundcloud.com/u/${id}` },
    durationMs,
    artworkUrl: `https://i1.sndcdn.com/art-${id}.jpg`,
    waveformUrl: null,
    permalinkUrl: `https://soundcloud.com/t/${id}`,
    playability: "ok",
    ...overrides,
  };
}

function emitNativeEvent(ev: unknown) {
  for (const fn of nativeEventListeners) fn(ev);
}

function flushMicrotasks() {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

beforeEach(() => {
  currentUserAgent = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)";
  docHidden = false;
  sentCommands.length = 0;
  skyCalls.length = 0;
  streamHandler = async (id) => ({
    url: `https://stream.test/${id}.mp3`,
    protocol: "progressive",
    snipped: false,
  });
  engine.resetEngineForTest();
});

afterEach(() => {
  stopAfterTrack(false);
  useSubs.setState({ byTrack: {} });
  useSettings.setState({ history: [] });
});

test("shouldNativePrefetch enforces Desktop and Android lead times including short tracks", () => {
  // Desktop, crossfade = 0, 180s track -> [0.5, 20]s remaining
  assert.equal(
    engine.shouldNativePrefetch({
      paused: false,
      durationSec: 180,
      positionSec: 159,
      crossfadeSec: 0,
      android: false,
      hidden: false,
      backgroundEager: false,
    }),
    false,
  );
  assert.equal(
    engine.shouldNativePrefetch({
      paused: false,
      durationSec: 180,
      positionSec: 160,
      crossfadeSec: 0,
      android: false,
      hidden: false,
      backgroundEager: false,
    }),
    true,
  );
  assert.equal(
    engine.shouldNativePrefetch({
      paused: false,
      durationSec: 180,
      positionSec: 179.6,
      crossfadeSec: 0,
      android: false,
      hidden: false,
      backgroundEager: false,
    }),
    false,
  );

  // Desktop, crossfade = 12, 24s track -> [12.5, 20]s remaining
  assert.equal(
    engine.shouldNativePrefetch({
      paused: false,
      durationSec: 24,
      positionSec: 4,
      crossfadeSec: 12,
      android: false,
      hidden: false,
      backgroundEager: false,
    }),
    true,
  );
  assert.equal(
    engine.shouldNativePrefetch({
      paused: false,
      durationSec: 24,
      positionSec: 11.6,
      crossfadeSec: 12,
      android: false,
      hidden: false,
      backgroundEager: false,
    }),
    false,
  );

  // Desktop short track (< crossfade + 8): 15s track with 12s crossfade still prefetches while remaining > 1s
  assert.equal(
    engine.shouldNativePrefetch({
      paused: false,
      durationSec: 15,
      positionSec: 2,
      crossfadeSec: 12,
      android: false,
      hidden: false,
      backgroundEager: false,
    }),
    true,
  );
  assert.equal(
    engine.shouldNativePrefetch({
      paused: false,
      durationSec: 15,
      positionSec: 14.2,
      crossfadeSec: 12,
      android: false,
      hidden: false,
      backgroundEager: false,
    }),
    false,
  );

  // Android foreground vs backgrounded
  assert.equal(
    engine.shouldNativePrefetch({
      paused: false,
      durationSec: 200,
      positionSec: 150,
      crossfadeSec: 4,
      android: true,
      hidden: false,
      backgroundEager: false,
    }),
    false,
  );
  assert.equal(
    engine.shouldNativePrefetch({
      paused: false,
      durationSec: 200,
      positionSec: 155,
      crossfadeSec: 4,
      android: true,
      hidden: false,
      backgroundEager: false,
    }),
    true,
  );
  assert.equal(
    engine.shouldNativePrefetch({
      paused: false,
      durationSec: 500,
      positionSec: 10,
      crossfadeSec: 4,
      android: true,
      hidden: true,
      backgroundEager: false,
    }),
    true,
  );
});

test("Desktop native prefetch sends meta and monotonic transitionId, and handles Advanced with positionSec", async () => {
  const trackA = makeTrack(101, 24_000);
  const trackB = makeTrack(202, 24_000);
  const advancedCalls: Array<{ track: Track; opts?: { queueIndex?: number; positionSec?: number } }> = [];

  engine.bindEngine({
    loading: () => {},
    playing: () => {},
    paused: () => {},
    ended: () => {},
    duration: () => {},
    time: () => {},
    error: () => {},
    peekNext: () => ({ track: trackB, streamId: trackB.id, queueIndex: 1 }),
    snippet: () => {},
    advanced: (track, opts) => advancedCalls.push({ track, opts }),
  });

  engine.setCrossfade(4.4);
  assert.deepEqual(sentCommands.at(-1), { setCrossfade: { seconds: 4 } });
  engine.setCrossfade(99);
  assert.deepEqual(sentCommands.at(-1), { setCrossfade: { seconds: 12 } });
  engine.setCrossfade(Number.NaN);
  assert.deepEqual(sentCommands.at(-1), { setCrossfade: { seconds: 0 } });
  engine.setCrossfade(4);

  await engine.load(trackA, { autoplay: true });
  emitNativeEvent("playing");
  emitNativeEvent({ duration: { durationSec: 24 } });
  emitNativeEvent({ time: { positionSec: 10 } });
  await flushMicrotasks();

  const prefetchCmd = sentCommands.find((c) => typeof c === "object" && c !== null && "prefetch" in c) as
    | { prefetch: { url: string; protocol: string; meta?: { id: number; title: string }; transitionId?: number } }
    | undefined;
  assert.ok(prefetchCmd, "expected Desktop to send prefetch with meta and transitionId");
  assert.equal(prefetchCmd.prefetch.url, "https://stream.test/202.mp3");
  assert.equal(prefetchCmd.prefetch.meta?.id, 202);
  assert.equal(prefetchCmd.prefetch.meta?.title, "Track 202");
  assert.equal(prefetchCmd.prefetch.transitionId, 1);

  // Stale transitionId is ignored.
  emitNativeEvent({ advanced: { trackId: 202, transitionId: 999, positionSec: 2.5 } });
  assert.equal(advancedCalls.length, 0);

  // Matching transitionId advances and preserves positionSec.
  emitNativeEvent({ advanced: { trackId: 202, transitionId: 1, positionSec: 3.75 } });
  assert.equal(advancedCalls.length, 1);
  assert.equal(advancedCalls[0]?.track.id, 202);
  assert.deepEqual(advancedCalls[0]?.opts, { queueIndex: 1, positionSec: 3.75 });
  assert.ok(engine.currentTime() >= 3.75);

  // Duplicate event with the same transitionId is ignored once consumed.
  emitNativeEvent({ advanced: { trackId: 202, transitionId: 1, positionSec: 4.0 } });
  assert.equal(advancedCalls.length, 1);
});

test("clearPrefetch and play-after-TTL-expiry cancel native preparation on Desktop and drop late events", async () => {
  const trackA = makeTrack(101, 24_000);
  const trackB = makeTrack(202, 24_000);
  const advancedCalls: Track[] = [];

  engine.bindEngine({
    loading: () => {},
    playing: () => {},
    paused: () => {},
    ended: () => {},
    duration: () => {},
    time: () => {},
    error: () => {},
    peekNext: () => ({ track: trackB, streamId: trackB.id, queueIndex: 1 }),
    snippet: () => {},
    advanced: (track) => advancedCalls.push(track),
  });

  engine.setCrossfade(4);
  await engine.load(trackA, { autoplay: true });
  emitNativeEvent("playing");
  emitNativeEvent({ duration: { durationSec: 24 } });
  emitNativeEvent({ time: { positionSec: 10 } });
  await flushMicrotasks();

  const firstPrefetch = sentCommands.find((c) => typeof c === "object" && c !== null && "prefetch" in c) as {
    prefetch: { transitionId?: number };
  };
  const tid = firstPrefetch.prefetch.transitionId!;

  // Queue mutation clears prefetch on Desktop too!
  sentCommands.length = 0;
  engine.clearPrefetch();
  assert.deepEqual(sentCommands, [{ prefetch: { url: "", protocol: "progressive" } }]);

  // Late Advanced event for cancelled transitionId is ignored.
  emitNativeEvent({ advanced: { trackId: 202, transitionId: tid, positionSec: 1.5 } });
  assert.equal(advancedCalls.length, 0);

  // Re-prefetch, pause past PREFETCH_TTL, and resume -> Desktop clears stale signed URL.
  emitNativeEvent({ time: { positionSec: 12 } });
  await flushMicrotasks();
  const realNow = Date.now;
  try {
    const base = realNow();
    Date.now = () => base;
    engine.pause();
    sentCommands.length = 0;
    Date.now = () => base + 95_000;
    engine.play();
    assert.deepEqual(sentCommands, [{ prefetch: { url: "", protocol: "progressive" } }, "play"]);
  } finally {
    Date.now = realNow;
  }
});

test("in-flight data:stream response after queue mutation does not send cancelled prefetch", async () => {
  const trackA = makeTrack(1, 24_000);
  const trackB = makeTrack(2, 24_000);
  const trackC = makeTrack(3, 24_000);
  let currentNext = { track: trackB, streamId: trackB.id, queueIndex: 1 };

  let resolveStream!: (info: StreamInfo) => void;
  streamHandler = () =>
    new Promise<StreamInfo>((resolve) => {
      resolveStream = resolve;
    });

  engine.bindEngine({
    loading: () => {},
    playing: () => {},
    paused: () => {},
    ended: () => {},
    duration: () => {},
    time: () => {},
    error: () => {},
    peekNext: () => currentNext,
    snippet: () => {},
    advanced: () => {},
  });

  // Load track A synchronously using cached/resolved stream first.
  streamHandler = async (id) => ({ url: `https://stream.test/${id}.mp3`, protocol: "progressive", snipped: false });
  await engine.load(trackA, { autoplay: true });
  emitNativeEvent("playing");
  emitNativeEvent({ duration: { durationSec: 24 } });

  // Now make next track's data:stream async so we can mutate queue while it's in flight.
  streamHandler = () =>
    new Promise<StreamInfo>((resolve) => {
      resolveStream = resolve;
    });

  sentCommands.length = 0;
  emitNativeEvent({ time: { positionSec: 12 } });
  // Mutate queue before data:stream resolves (e.g., user inserted C ahead of B, or re-ordered duplicate).
  currentNext = { track: trackC, streamId: trackC.id, queueIndex: 1 };
  resolveStream({ url: "https://stream.test/2.mp3", protocol: "progressive", snipped: false });
  await flushMicrotasks();

  const prefetches = sentCommands.filter((c) => typeof c === "object" && c !== null && "prefetch" in c);
  assert.equal(prefetches.length, 0, "stale in-flight stream response must never queue cancelled track");
});

test("snipped stream is skipped for prefetch on both Desktop and Android", async () => {
  const trackA = makeTrack(1, 24_000);
  const trackB = makeTrack(2, 24_000, { playability: "ok" });

  for (const ua of [
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
    "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36",
  ]) {
    engine.resetEngineForTest();
    sentCommands.length = 0;
    currentUserAgent = ua;

    engine.bindEngine({
      loading: () => {},
      playing: () => {},
      paused: () => {},
      ended: () => {},
      duration: () => {},
      time: () => {},
      error: () => {},
      peekNext: () => ({ track: trackB, streamId: trackB.id, queueIndex: 1 }),
      snippet: () => {},
      advanced: () => {},
    });

    streamHandler = async (id) => ({
      url: `https://stream.test/${id}.mp3`,
      protocol: "progressive",
      snipped: id === trackB.id,
    });

    await engine.load(trackA, { autoplay: true });
    emitNativeEvent("playing");
    emitNativeEvent({ duration: { durationSec: 24 } });
    emitNativeEvent({ time: { positionSec: 12 } });
    await flushMicrotasks();

    const prefetches = sentCommands.filter((c) => typeof c === "object" && c !== null && "prefetch" in c);
    assert.equal(prefetches.length, 0, `snipped stream should not prefetch on ${ua}`);
  }
});

test("duplicate tracks and substitute uploads resolve exact queueIndex and streamId across engine and player store", async () => {
  const t1 = makeTrack(501, 24_000);
  const t1Dup = makeTrack(501, 24_000);
  const t2 = makeTrack(502, 24_000, { playability: "blocked" });
  const t2Sub = makeTrack(999, 26_000);

  useSubs.setState({
    byTrack: {
      502: { state: "found", candidates: [t2Sub], pick: 0 },
    },
  });

  // Start playing queue [t1, t1Dup, t2] at index 0.
  engine.bindEngine(playerEvents);
  player.playFrom([t1, t1Dup, t2], 0, { kind: "static" });
  await flushMicrotasks();
  emitNativeEvent("playing");
  emitNativeEvent({ duration: { durationSec: 24 } });
  sentCommands.length = 0;

  // Trigger prefetch of index 1 (duplicate of 501).
  emitNativeEvent({ time: { positionSec: 10 } });
  await flushMicrotasks();

  const p1 = sentCommands.find((c) => typeof c === "object" && c !== null && "prefetch" in c) as {
    prefetch: { transitionId?: number; meta?: { id: number } };
  };
  assert.ok(p1);
  assert.equal(p1.prefetch.meta?.id, 501);

  // Advance to index 1 with elapsed positionSec = 4.0.
  emitNativeEvent({ advanced: { trackId: 501, transitionId: p1.prefetch.transitionId, positionSec: 4.0 } });
  await flushMicrotasks();

  assert.equal(usePlayer.getState().index, 1, "must advance to queueIndex 1, not stay at 0");
  assert.equal(usePlayer.getState().status, "playing");
  assert.equal(usePosition.getState().position, 4.0);
  assert.equal(useSettings.getState().history.filter((t) => t.id === 501).length, 1);

  // Now index 1 is active; prefetch should queue index 2 (t2 via substitute streamId 999, logical meta.id 502).
  const p2 = sentCommands.find(
    (c) => typeof c === "object" && c !== null && "prefetch" in c && (c as { prefetch: { transitionId?: number } }).prefetch.transitionId !== p1.prefetch.transitionId,
  ) as { prefetch: { url: string; transitionId?: number; meta?: { id: number } } } | undefined;
  assert.ok(p2, "expected substitute track prefetch right after advancing");
  assert.equal(p2.prefetch.url, "https://stream.test/999.mp3");
  assert.equal(p2.prefetch.meta?.id, 502);

  emitNativeEvent({ advanced: { trackId: 502, transitionId: p2.prefetch.transitionId, positionSec: 2.5 } });
  assert.equal(usePlayer.getState().index, 2);
  assert.equal(engine.activeStreamId(), 999);
  assert.equal(usePosition.getState().position, 2.5);
  assert.equal(usePlayer.getState().duration, 26);

  // Fallback without transitionId still works cleanly.
  player.setRepeat("all");
  emitNativeEvent({ advanced: { trackId: 501, positionSec: 1.25 } });
  assert.equal(usePlayer.getState().index, 0);
  assert.equal(usePosition.getState().position, 1.25);
});

test("player repeat modes, stopAfterTrack, holdTrack, room mode, and wrapped queue removal gate peekNext and prefetch", async () => {
  const a = makeTrack(1, 24_000);
  const b = makeTrack(2, 24_000);

  engine.bindEngine(playerEvents);
  player.playFrom([a, b], 1, { kind: "static" });
  await flushMicrotasks();

  // At last track with repeat = off -> no next track.
  player.setRepeat("off");
  emitNativeEvent("playing");
  emitNativeEvent({ duration: { durationSec: 24 } });
  sentCommands.length = 0;
  emitNativeEvent({ time: { positionSec: 12 } });
  await flushMicrotasks();
  assert.equal(sentCommands.filter((c) => typeof c === "object" && c !== null && "prefetch" in c).length, 0);

  // repeat = all wraps last track -> index 0.
  player.setRepeat("all");
  emitNativeEvent({ time: { positionSec: 14 } });
  await flushMicrotasks();
  const wrapPrefetch = sentCommands.find((c) => typeof c === "object" && c !== null && "prefetch" in c) as
    | { prefetch: { meta?: { id: number } } }
    | undefined;
  assert.equal(wrapPrefetch?.prefetch.meta?.id, 1);

  // Removing wrapped index 0 clears prefetch.
  sentCommands.length = 0;
  player.removeAt(0);
  assert.ok(sentCommands.some((c) => typeof c === "object" && c !== null && "prefetch" in c && (c as { prefetch: { url: string } }).prefetch.url === ""));

  // Re-establish two-track queue and check repeat = one, stopAfterTrack, holdTrack, roomPlayer.
  player.playFrom([a, b], 0, { kind: "static" });
  await flushMicrotasks();
  emitNativeEvent("playing");
  emitNativeEvent({ duration: { durationSec: 24 } });
  emitNativeEvent({ time: { positionSec: 12 } });
  await flushMicrotasks();

  // repeat = one clears prefetch and blocks new prefetch.
  sentCommands.length = 0;
  player.setRepeat("one");
  assert.ok(sentCommands.some((c) => typeof c === "object" && c !== null && "prefetch" in c && (c as { prefetch: { url: string } }).prefetch.url === ""));
  player.setRepeat("off");

  // stopAfterTrack clears prefetch.
  emitNativeEvent({ time: { positionSec: 13 } });
  await flushMicrotasks();
  sentCommands.length = 0;
  stopAfterTrack(true);
  assert.ok(sentCommands.some((c) => typeof c === "object" && c !== null && "prefetch" in c && (c as { prefetch: { url: string } }).prefetch.url === ""));
  stopAfterTrack(false);

  // holdTrack clears prefetch until released.
  emitNativeEvent({ time: { positionSec: 14 } });
  await flushMicrotasks();
  sentCommands.length = 0;
  const release = holdTrack();
  assert.ok(sentCommands.some((c) => typeof c === "object" && c !== null && "prefetch" in c && (c as { prefetch: { url: string } }).prefetch.url === ""));
  release();

  // Room mode disables peekNext / automatic prefetch.
  roomPlayer.enter({
    playFrom: () => {},
    toggle: () => {},
    play: () => {},
    pause: () => {},
    next: () => {},
    prev: () => {},
    seek: () => {},
    playNext: () => {},
    addToQueue: () => {},
    sleep: () => {},
  });
  sentCommands.length = 0;
  emitNativeEvent({ time: { positionSec: 15 } });
  await flushMicrotasks();
  assert.equal(sentCommands.filter((c) => typeof c === "object" && c !== null && "prefetch" in c).length, 0);
  roomPlayer.leave();
});
