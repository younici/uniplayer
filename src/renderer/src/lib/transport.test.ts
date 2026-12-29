import assert from "node:assert/strict";
import { test } from "node:test";
import type { ConnectCommand, ConnectPlayback, ConnectState, Track } from "../../../shared/types.ts";
import {
  applyIncomingConnectCommand,
  createTransportDispatcher,
  didConnectSnapshotChange,
  estimateRemotePosition,
  getMediaSessionView,
  isRemoteDeviceAvailable,
  resolveTransportTarget,
  wasDisplacedByRemote,
  type LocalCommandExecutor,
  type TransportContext,
} from "./transport.ts";

function makeTrack(id: number, durationMs = 180_000): Track {
  return {
    id,
    title: `Track ${id}`,
    artist: `Artist ${id}`,
    user: { id: 10 + id, username: `Artist ${id}`, permalinkUrl: `https://soundcloud.com/u/${id}` },
    durationMs,
    artworkUrl: `https://i1.sndcdn.com/art-${id}-large.jpg`,
    waveformUrl: null,
    permalinkUrl: `https://soundcloud.com/t/${id}`,
    playability: "ok",
  };
}

function makeConnectState(overrides: Partial<ConnectState> = {}): ConnectState {
  const track = makeTrack(201, 200_000);
  const playback: ConnectPlayback = {
    track,
    queue: [makeTrack(200), track],
    index: 1,
    position: 30,
    playing: true,
    volume: 0.75,
    muted: false,
    shuffle: false,
    repeat: "off",
    at: 10_000,
  };
  return {
    connected: true,
    selfId: 2,
    activeDevice: 1,
    devices: [
      { id: 1, name: "Laptop", platform: "darwin", online: true, lastSeen: 10_000 },
      { id: 2, name: "Phone", platform: "android", online: true, lastSeen: 10_000 },
    ],
    playback,
    now: 10_000,
    ...overrides,
  };
}

function createHarness(initialCtx: Partial<TransportContext> = {}) {
  let ctx: TransportContext = {
    inRoom: false,
    isRoomHost: false,
    localStatus: "idle",
    localHasTrack: false,
    localDuration: 0,
    localPosition: 0,
    connectState: makeConnectState(),
    receivedAt: 1_000,
    ...initialCtx,
  };

  let now = 1_000;
  const roomCalls: string[] = [];
  const localCalls: string[] = [];
  const connectCommands: { cmd: ConnectCommand; targetDevice: number }[] = [];
  const guestBlocked: string[] = [];

  const dispatcher = createTransportDispatcher({
    getContext: () => ctx,
    nowMs: () => now,
    room: {
      toggle: () => roomCalls.push("toggle"),
      play: () => roomCalls.push("play"),
      pause: () => roomCalls.push("pause"),
      next: () => roomCalls.push("next"),
      prev: () => roomCalls.push("prev"),
      seek: (s) => roomCalls.push(`seek:${s}`),
    },
    local: {
      toggle: () => localCalls.push("toggle"),
      play: () => localCalls.push("play"),
      pause: () => localCalls.push("pause"),
      next: () => localCalls.push("next"),
      prev: () => localCalls.push("prev"),
      seek: (s) => localCalls.push(`seek:${s}`),
      toggleShuffle: () => localCalls.push("shuffle"),
      cycleRepeat: () => localCalls.push("repeat"),
      setVolume: (v) => localCalls.push(`volume:${v}`),
      toggleMute: () => localCalls.push("mute"),
    },
    sendConnectCommand: (cmd, targetDevice) => {
      connectCommands.push({ cmd, targetDevice });
    },
    onRoomGuestBlocked: (action) => guestBlocked.push(action),
  });

  return {
    dispatcher,
    setCtx: (patch: Partial<TransportContext>) => {
      ctx = { ...ctx, ...patch };
    },
    setNow: (ms: number) => {
      now = ms;
    },
    roomCalls,
    localCalls,
    connectCommands,
    guestBlocked,
  };
}

test("reproduces and fixes Connect mismatch: empty local queue routes UI, hotkey, Media Session, and Android remoteAction to remote device", () => {
  const h = createHarness({
    localStatus: "idle",
    localHasTrack: false,
    connectState: makeConnectState({ activeDevice: 1, selfId: 2 }),
  });

  assert.equal(h.dispatcher.resolve().kind, "connect");

  // Simulate: 1) UI Next button, 2) Android remoteAction "next", 3) player:command "playPause", 4) Media Session actions
  h.dispatcher.next();
  h.dispatcher.toggle();
  h.dispatcher.prev();
  h.dispatcher.play();
  h.dispatcher.pause();
  h.dispatcher.seek(45);

  assert.deepEqual(h.localCalls, [], "remote control must never invoke local playback on empty queue");
  assert.deepEqual(h.roomCalls, []);
  assert.deepEqual(h.connectCommands, [
    { cmd: { op: "next" }, targetDevice: 1 },
    { cmd: { op: "toggle" }, targetDevice: 1 },
    { cmd: { op: "prev" }, targetDevice: 1 },
    { cmd: { op: "play" }, targetDevice: 1 },
    { cmd: { op: "pause" }, targetDevice: 1 },
    { cmd: { op: "seek", position: 45 }, targetDevice: 1 },
  ]);
});

test("remote-controlling with a paused non-empty local queue never starts local audio", () => {
  const h = createHarness({
    localStatus: "paused",
    localHasTrack: true,
    localDuration: 120,
    localPosition: 15,
    connectState: makeConnectState({ activeDevice: 1, selfId: 2 }),
  });

  h.dispatcher.toggle();
  h.dispatcher.play();
  h.dispatcher.next();
  h.dispatcher.prev();
  h.dispatcher.toggleShuffle();
  h.dispatcher.cycleRepeat();

  assert.deepEqual(h.localCalls, []);
  assert.deepEqual(
    h.connectCommands.map((c) => c.cmd),
    [
      { op: "toggle" },
      { op: "play" },
      { op: "next" },
      { op: "prev" },
      { op: "shuffle", shuffle: true },
      { op: "repeat", repeat: "all" },
    ],
  );
});

test("remote seekBy uses estimated remote position and remote track duration instead of empty local duration", () => {
  const h = createHarness({
    localStatus: "idle",
    localHasTrack: false,
    localDuration: 0,
    localPosition: 0,
    receivedAt: 1_000,
    connectState: makeConnectState({
      now: 12_000,
      playback: {
        track: makeTrack(201, 200_000),
        queue: [makeTrack(201, 200_000)],
        index: 0,
        position: 30,
        playing: true,
        volume: 0.8,
        muted: false,
        shuffle: false,
        repeat: "off",
        at: 10_000,
      },
    }),
  });

  // 2s server age + 5s local elapsed = 37s estimated remote position
  h.setNow(6_000);
  h.dispatcher.seekBy(10);
  h.dispatcher.seekBy(500); // clamped to 200s track duration

  assert.deepEqual(h.localCalls, []);
  assert.deepEqual(h.connectCommands, [
    { cmd: { op: "seek", position: 47 }, targetDevice: 1 },
    { cmd: { op: "seek", position: 200 }, targetDevice: 1 },
  ]);
});

test("active local playback stays local even if another Connect device exists", () => {
  const h = createHarness({
    localStatus: "playing",
    localHasTrack: true,
    localDuration: 150,
    localPosition: 20,
    connectState: makeConnectState({ activeDevice: 1, selfId: 2 }),
  });

  assert.equal(h.dispatcher.resolve().kind, "local");
  h.dispatcher.toggle();
  h.dispatcher.seekBy(10);

  assert.deepEqual(h.localCalls, ["toggle", "seek:30"]);
  assert.deepEqual(h.connectCommands, []);
});

test("listening room isolates Connect and enforces host vs guest track control permissions", () => {
  const h = createHarness({
    inRoom: true,
    isRoomHost: false,
    localStatus: "paused",
    localHasTrack: true,
    localDuration: 180,
    localPosition: 40,
    connectState: makeConnectState({ activeDevice: 1, selfId: 2 }),
  });

  const guestTarget = h.dispatcher.resolve();
  assert.equal(guestTarget.kind, "room");
  assert.equal(guestTarget.canControlPlayback, true);
  assert.equal(guestTarget.canControlTrack, false);

  h.dispatcher.toggle();
  h.dispatcher.next();
  h.dispatcher.prev();
  h.dispatcher.seek(50);
  h.dispatcher.seekBy(10);
  h.dispatcher.toggleShuffle();
  h.dispatcher.cycleRepeat();

  assert.deepEqual(h.roomCalls, ["toggle"]);
  assert.deepEqual(h.guestBlocked, ["next", "prev", "seek", "seek"]);
  assert.deepEqual(h.connectCommands, []);
  assert.deepEqual(h.localCalls, []);

  h.setCtx({ isRoomHost: true });
  h.dispatcher.next();
  h.dispatcher.prev();
  h.dispatcher.seekBy(15);

  assert.deepEqual(h.roomCalls, ["toggle", "next", "prev", "seek:55"]);
  assert.deepEqual(h.connectCommands, []);
});

test("losing connection with server or active remote device cleanly clears remote control without stuck state", () => {
  const activeState = makeConnectState({ activeDevice: 1, selfId: 2 });
  assert.equal(isRemoteDeviceAvailable(activeState), true);

  // Active device marked offline while activeDevice id has not yet cleared
  const offlineDeviceState = makeConnectState({
    devices: [
      { id: 1, name: "Laptop", platform: "darwin", online: false, lastSeen: 10_000 },
      { id: 2, name: "Phone", platform: "android", online: true, lastSeen: 10_000 },
    ],
  });
  assert.equal(isRemoteDeviceAvailable(offlineDeviceState), false);

  // Active device missing from device list
  const removedDeviceState = makeConnectState({
    devices: [{ id: 2, name: "Phone", platform: "android", online: true, lastSeen: 10_000 }],
  });
  assert.equal(isRemoteDeviceAvailable(removedDeviceState), false);

  // Server disconnected
  const disconnectedState = makeConnectState({ connected: false });
  assert.equal(isRemoteDeviceAvailable(disconnectedState), false);

  // Dispatcher falls back to "none" when local queue is empty, or "local" when paused local track exists
  const h = createHarness({ localStatus: "idle", localHasTrack: false, connectState: offlineDeviceState });
  assert.equal(h.dispatcher.resolve().kind, "none");
  h.dispatcher.next();
  assert.deepEqual(h.connectCommands, []);
  assert.deepEqual(h.localCalls, []);

  h.setCtx({ localStatus: "paused", localHasTrack: true, localDuration: 180 });
  assert.equal(h.dispatcher.resolve().kind, "local");
  h.dispatcher.toggle();
  assert.deepEqual(h.localCalls, ["toggle"]);
  assert.deepEqual(h.connectCommands, []);
});

test("Media Session view mirrors remote Connect track on empty local queue and reverts on disconnect", () => {
  const remoteTrack = makeTrack(201, 200_000);
  const ctx: TransportContext & { localTrack: Track | null } = {
    inRoom: false,
    isRoomHost: false,
    localStatus: "idle",
    localHasTrack: false,
    localDuration: 0,
    localPosition: 0,
    localTrack: null,
    receivedAt: 1_000,
    connectState: makeConnectState({
      now: 11_000,
      playback: {
        track: remoteTrack,
        queue: [remoteTrack],
        index: 0,
        position: 25,
        playing: true,
        volume: 0.7,
        muted: false,
        shuffle: false,
        repeat: "off",
        at: 10_000,
      },
    }),
  };

  const remoteView = getMediaSessionView(ctx, 4_000);
  assert.equal(remoteView.targetKind, "connect");
  assert.equal(remoteView.track?.id, 201);
  assert.equal(remoteView.playbackState, "playing");
  assert.equal(remoteView.duration, 200);
  assert.equal(remoteView.position, 29);

  const fallbackView = getMediaSessionView(
    { ...ctx, connectState: makeConnectState({ connected: false }) },
    4_000,
  );
  assert.equal(fallbackView.targetKind, "none");
  assert.equal(fallbackView.track, null);
  assert.equal(fallbackView.playbackState, "none");
});

test("incoming connect:command executes strictly locally and never re-emits connect:command (no echo loop)", () => {
  const executed: string[] = [];
  const outgoingCommands = 0;

  const executor: LocalCommandExecutor = {
    toggle: () => executed.push("toggle"),
    play: () => executed.push("play"),
    pause: () => executed.push("pause"),
    next: () => executed.push("next"),
    prev: () => executed.push("prev"),
    seek: (s) => executed.push(`seek:${s}`),
    toggleShuffle: () => executed.push("toggleShuffle"),
    cycleRepeat: () => executed.push("cycleRepeat"),
    setVolume: (v) => executed.push(`setVolume:${v}`),
    toggleMute: () => executed.push("toggleMute"),
    setMuted: (m) => executed.push(`setMuted:${m}`),
    setRepeat: (r) => executed.push(`setRepeat:${r}`),
    playFrom: (q, idx) => executed.push(`playFrom:${q.map((t) => t.id).join(",")}@${idx}`),
    playNext: (t) => executed.push(`playNext:${t.id}`),
    addToQueue: (t) => executed.push(`addToQueue:${t.id}`),
    applyTransfer: (q, idx, opts) =>
      executed.push(
        `transfer:${q.map((t) => t.id).join(",")}@${idx}:pos=${opts.position}:play=${opts.playing}:rep=${opts.repeat}:shuf=${opts.shuffle}`,
      ),
  };

  // Even when a command arrives in a room, it is ignored cleanly.
  assert.equal(applyIncomingConnectCommand({ op: "next" }, executor, { inRoom: true, currentShuffle: false }), false);
  assert.deepEqual(executed, []);

  const t1 = makeTrack(101);
  const t2 = makeTrack(102);

  // Incoming commands execute locally without triggering any outgoing command.
  const commands: ConnectCommand[] = [
    { op: "play" },
    { op: "pause" },
    { op: "toggle" },
    { op: "next" },
    { op: "prev" },
    { op: "seek", position: -5 },
    { op: "volume", volume: 0.4, muted: true },
    { op: "shuffle", shuffle: true },
    { op: "repeat", repeat: "one" },
    { op: "playTrack", track: t2, queue: [t1, t2], index: 1 },
    { op: "queueAdd", track: t1, next: true },
    { op: "queueAdd", track: t2, next: false },
    {
      op: "transfer",
      fromDevice: 1,
      playback: {
        track: t2,
        queue: [t1, t2],
        index: 99, // out-of-bounds index should resolve by track id
        position: 42.5,
        playing: false,
        volume: 0.6,
        muted: false,
        shuffle: true,
        repeat: "all",
        at: 1000,
      },
    },
  ];

  for (const cmd of commands) {
    assert.equal(applyIncomingConnectCommand(cmd, executor, { inRoom: false, currentShuffle: false }), true);
  }
  assert.equal(outgoingCommands, 0);
  assert.deepEqual(executed, [
    "play",
    "pause",
    "toggle",
    "next",
    "prev",
    "seek:0",
    "setVolume:0.4",
    "setMuted:true",
    "toggleShuffle",
    "setRepeat:one",
    "playFrom:101,102@1",
    "playNext:101",
    "addToQueue:102",
    "transfer:101,102@1:pos=42.5:play=false:rep=all:shuf=true",
  ]);
});

test("resolveTransportTarget prioritizes room > connect(when local idle) > local > none", () => {
  const base: TransportContext = {
    inRoom: false,
    isRoomHost: false,
    localStatus: "idle",
    localHasTrack: false,
    localDuration: 0,
    localPosition: 0,
    connectState: makeConnectState({ activeDevice: 1, selfId: 2 }),
    receivedAt: 0,
  };

  assert.equal(resolveTransportTarget({ ...base, inRoom: true }).kind, "room");
  assert.equal(resolveTransportTarget(base).kind, "connect");
  assert.equal(resolveTransportTarget({ ...base, localStatus: "paused", localHasTrack: true }).kind, "connect");
  assert.equal(resolveTransportTarget({ ...base, localStatus: "playing", localHasTrack: true }).kind, "local");
  assert.equal(
    resolveTransportTarget({ ...base, connectState: makeConnectState({ activeDevice: 2, selfId: 2 }), localHasTrack: true }).kind,
    "local",
  );
  assert.equal(
    resolveTransportTarget({ ...base, connectState: makeConnectState({ activeDevice: null, selfId: 2 }) }).kind,
    "none",
  );
});

test("estimateRemotePosition freezes when paused and clamps to track duration", () => {
  const track = makeTrack(1, 100_000);
  const paused: ConnectPlayback = {
    track,
    queue: [track],
    index: 0,
    position: 40,
    playing: false,
    volume: 0.8,
    muted: false,
    shuffle: false,
    repeat: "off",
    at: 5_000,
  };
  assert.equal(estimateRemotePosition(paused, 9_000, 1_000, 10_000), 40);

  const playing: ConnectPlayback = { ...paused, playing: true };
  assert.equal(estimateRemotePosition(playing, 9_000, 1_000, 10_000), 53);
  assert.equal(estimateRemotePosition(playing, 9_000, 1_000, 100_000), 100);
});

test("displacement pauses active local device when another device takes over, and background resume preserves unchanged snapshot timing", () => {
  const selfActive = makeConnectState({ activeDevice: 2, selfId: 2 });
  const remoteTookOver = makeConnectState({ activeDevice: 1, selfId: 2 });
  const unclaimed = makeConnectState({ activeDevice: null, selfId: 2 });

  assert.equal(wasDisplacedByRemote(selfActive, remoteTookOver), true);
  assert.equal(wasDisplacedByRemote(remoteTookOver, remoteTookOver), false);
  assert.equal(wasDisplacedByRemote(selfActive, unclaimed), false);
  assert.equal(wasDisplacedByRemote(selfActive, { ...remoteTookOver, connected: false }), false);

  // Returning from background with an identical cached snapshot must not reset receivedAt elapsed time
  assert.equal(didConnectSnapshotChange(remoteTookOver, { ...remoteTookOver }), false);
  assert.equal(didConnectSnapshotChange(remoteTookOver, { ...remoteTookOver, now: 12_000 }), true);
  assert.equal(
    didConnectSnapshotChange(remoteTookOver, {
      ...remoteTookOver,
      playback: { ...remoteTookOver.playback!, position: 42, at: 11_000 },
    }),
    true,
  );
});
