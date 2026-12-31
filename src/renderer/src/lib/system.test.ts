import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { test } from "node:test";
import { create } from "zustand";
import type { PlayerInfo } from "../../../shared/ipc.ts";
import type { ConnectState, Track } from "../../../shared/types.ts";
import { resolveTransportTarget, type TransportLocalStatus } from "./transport.ts";

// Exercise the real subscriptions and transport selection without a WebView, a Discord session or any network.
const player = create(() => ({ queue: [] as Track[], index: -1, status: "idle" as TransportLocalStatus, duration: 0 }));
const position = create(() => ({ position: 0 }));
const connect = create(() => ({
  state: { connected: false, selfId: null, activeDevice: null, devices: [], playback: null, now: 0 } as ConnectState,
  receivedAt: 0,
}));
const reports: PlayerInfo[] = [];
const bridge = {
  player,
  position,
  connect,
  send: async (channel: string, info: PlayerInfo) => {
    if (channel === "player:state") reports.push(info);
  },
  transport: {
    resolve: () => resolveTransportTarget({
      inRoom: false, isRoomHost: false, localStatus: player.getState().status,
      localHasTrack: player.getState().index >= 0, localDuration: player.getState().duration,
      localPosition: position.getState().position, connectState: connect.getState().state,
      receivedAt: connect.getState().receivedAt,
    }),
  },
};
const mocks = new Map([
  ["@/audio/engine", "export const currentTime = () => b.position.getState().position;"],
  ["@/state/player", "export const usePlayer=b.player, usePosition=b.position, transport=b.transport;"],
  ["@/state/connect", "export const useConnect=b.connect;"],
  ["@/i18n", 'export const tr={appName:"UniPlayer",openOnSoundCloud:"Open on SoundCloud"};'],
  ["./sky", "export const call=b.send, on=()=>{};"],
]);

test("desktop player:state follows actual playback, late artwork, seeks and Connect handoffs", async () => {
  const originalWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const globals = globalThis as Record<string, unknown>;
  globals.window = { addEventListener() {} };
  globals.__testSystemBridge = bridge;
  const hooks = registerHooks({
    resolve(name, context, next) {
      if (name === "@shared/platform") return next(new URL("../../../shared/platform.ts", import.meta.url).href, context);
      if (name === "./transport") return next(new URL("./transport.ts", import.meta.url).href, context);
      const mock = mocks.get(name);
      if (mock) return { shortCircuit: true, url: "data:text/javascript," + encodeURIComponent("const b=globalThis.__testSystemBridge;" + mock) };
      return next(name, context);
    },
  });
  const flush = () => new Promise<void>((done) => setImmediate(done));
  const local = { id: 1, title: "Local", artist: "Artist", artworkUrl: "data:image/png;base64,AAAA", durationMs: 120_000, permalinkUrl: "file:///track" } as Track;
  const phone = { ...local, id: 2, title: "Remote", durationMs: 180_000 };
  try {
    const { initSystemBridge } = await import("./system.ts");
    initSystemBridge();
    player.setState({ queue: [local], index: 0, status: "loading", duration: 120 });
    await flush();
    assert.equal(reports.some((r) => r.playing), false, "loading must not announce a playing track");
    player.setState({ status: "playing" });
    await flush();
    assert.equal(reports.at(-1)?.track?.id, 1);
    assert.equal(reports.at(-1)?.playing, true);
    assert.equal(reports.at(-1)?.track?.artworkUrl, null);
    assert.equal(reports.at(-1)?.track?.permalinkUrl, undefined);
    const before = reports.length;
    position.setState({ position: 0.25 });
    await flush();
    assert.equal(reports.length, before, "normal progress should not flood IPC");
    player.setState({ queue: [{ ...local, artworkUrl: "https://i1.sndcdn.com/cover-large.jpg" }] });
    await flush();
    assert.equal(reports.at(-1)?.track?.artworkUrl, "https://i1.sndcdn.com/cover-large.jpg");
    position.setState({ position: 42 });
    await flush();
    assert.ok(Math.abs(Date.now() - reports.at(-1)!.startedAt! - 42_000) < 1000);
    const beforeSeek = reports.length;
    position.setState({ position: 43.5 });
    await flush();
    assert.equal(reports.length, beforeSeek + 1, "a short seek must move Discord's clock");
    assert.ok(Math.abs(Date.now() - reports.at(-1)!.startedAt! - 43_500) < 1000);
    player.setState({ status: "paused" });
    await flush();
    assert.equal(reports.at(-1)?.playing, false);
    const state: ConnectState = {
      connected: true, selfId: 1, activeDevice: 2, now: 12_000,
      devices: [{ id: 2, name: "Phone", platform: "android", online: true, lastSeen: 12_000 }],
      playback: { track: phone, queue: [phone], index: 0, playing: true, at: 10_000, position: 8, volume: 1, muted: false, shuffle: false, repeat: "off" },
    };
    connect.setState({ state, receivedAt: performance.now() });
    await flush();
    assert.equal(reports.at(-1)?.track?.id, 2);
    assert.equal(reports.at(-1)?.durationMs, 180_000);
    assert.ok(Math.abs(Date.now() - reports.at(-1)!.startedAt! - 10_000) < 1000);
    player.setState({ status: "playing" });
    await flush();
    assert.equal(reports.at(-1)?.track?.id, 1, "local playback takes over even before the next Connect snapshot");
    player.setState({ status: "paused" });
    await flush();
    assert.equal(reports.at(-1)?.track?.id, 2);
    connect.setState({ state: { ...state, playback: { ...state.playback!, playing: false } } });
    await flush();
    assert.equal(reports.at(-1)?.playing, false, "pausing the online phone clears its status");
    const tablet = { ...phone, id: 3, title: "Tablet" };
    const switched = {
      ...state, activeDevice: 3, devices: [...state.devices, { ...state.devices[0]!, id: 3, name: "Tablet" }],
      playback: { ...state.playback!, track: tablet, queue: [tablet] },
    };
    connect.setState({ state, receivedAt: performance.now() });
    await flush();
    assert.equal(reports.at(-1)?.playing, true);
    connect.setState({ state: switched, receivedAt: performance.now() });
    await flush();
    assert.equal(reports.at(-1)?.track?.id, 3, "a second device replaces the phone");
    connect.setState({ state: { ...switched, activeDevice: null } });
    await flush();
    assert.equal(reports.at(-1)?.playing, false, "an unclaimed session ignores its last snapshot");
    connect.setState({ state, receivedAt: performance.now() });
    await flush();
    connect.setState({ state: { ...state, devices: [{ ...state.devices[0]!, online: false }] } });
    await flush();
    assert.equal(reports.at(-1)?.playing, false, "offline devices must not leave a playing status");
    player.setState({ queue: [], index: -1, status: "idle" });
    connect.setState({ state });
    await flush();
    assert.equal(reports.at(-1)?.playing, true, "remote playback does not need a local queue");
    connect.setState({ state: { ...state, connected: false } });
    await flush();
    assert.equal(reports.at(-1)?.playing, false);
    assert.equal(reports.at(-1)?.track, null);
  } finally {
    hooks.deregister();
    delete globals.__testSystemBridge;
    if (originalWindow) Object.defineProperty(globalThis, "window", originalWindow);
    else delete globals.window;
  }
});

test("currentPlayerInfo sanitizes negative, fractional, and NaN position and durationMs", async () => {
  const originalWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const globals = globalThis as Record<string, unknown>;
  globals.window = { addEventListener() {} };
  globals.__testSystemBridge = bridge;
  const hooks = registerHooks({
    resolve(name, context, next) {
      if (name === "@shared/platform") return next(new URL("../../../shared/platform.ts", import.meta.url).href, context);
      if (name === "./transport") return next(new URL("./transport.ts", import.meta.url).href, context);
      const mock = mocks.get(name);
      if (mock) return { shortCircuit: true, url: "data:text/javascript," + encodeURIComponent("const b=globalThis.__testSystemBridge;" + mock) };
      return next(name, context);
    },
  });
  try {
    const { currentPlayerInfo } = await import("./system.ts");
    const baseTrack = {
      id: 10,
      title: "Track",
      artist: "Artist",
      artworkUrl: null,
      durationMs: -500,
      permalinkUrl: "https://soundcloud.com/a/b",
    } as Track;

    // Negative / NaN position clamps to 0; negative durationMs is omitted rather than sent.
    connect.setState({
      state: { connected: false, selfId: null, activeDevice: null, devices: [], playback: null, now: 0 },
      receivedAt: 0,
    });
    player.setState({ queue: [baseTrack], index: 0, status: "playing", duration: -12 });
    position.setState({ position: -42.5 });
    const negInfo = currentPlayerInfo();
    assert.equal(Number.isInteger(negInfo.startedAt), true);
    assert.ok(negInfo.startedAt! >= 0);
    assert.ok(Math.abs(Date.now() - negInfo.startedAt!) < 1000);
    assert.equal(negInfo.durationMs, undefined);

    position.setState({ position: Number.NaN });
    player.setState({ queue: [{ ...baseTrack, durationMs: 12345.67 }], index: 0, status: "playing", duration: 0 });
    const nanPosFracDur = currentPlayerInfo();
    assert.equal(Number.isInteger(nanPosFracDur.startedAt), true);
    assert.ok(Math.abs(Date.now() - nanPosFracDur.startedAt!) < 1000);
    assert.equal(nanPosFracDur.durationMs, 12346);

    // Connect remote path also rounds fractional durationMs and omits NaN/negative durations.
    const remoteState: ConnectState = {
      connected: true,
      selfId: 1,
      activeDevice: 2,
      now: 50_000,
      devices: [{ id: 2, name: "Phone", platform: "android", online: true, lastSeen: 50_000 }],
      playback: {
        track: { ...baseTrack, id: 11, durationMs: Number.NaN },
        queue: [{ ...baseTrack, id: 11, durationMs: Number.NaN }],
        index: 0,
        playing: true,
        at: 100_000,
        position: -15,
        volume: 1,
        muted: false,
        shuffle: false,
        repeat: "off",
      },
    };
    player.setState({ queue: [], index: -1, status: "idle", duration: 0 });
    connect.setState({ state: remoteState, receivedAt: performance.now() });
    const remoteNan = currentPlayerInfo();
    assert.equal(Number.isInteger(remoteNan.startedAt), true);
    assert.ok(remoteNan.startedAt! >= 0);
    assert.equal(remoteNan.durationMs, undefined);
  } finally {
    hooks.deregister();
    delete globals.__testSystemBridge;
    if (originalWindow) Object.defineProperty(globalThis, "window", originalWindow);
    else delete globals.window;
  }
});
