import type { RepeatMode } from "@shared/ipc";
import type { ConnectCommand, ConnectPlayback, ConnectState, QueueSource, Track } from "@shared/types";

/** Minimal playback status values needed for transport target selection. */
export type TransportLocalStatus = "idle" | "loading" | "playing" | "paused" | "error";

/** Playback input context evaluated when choosing which target receives a user transport action. */
export interface TransportContext {
  inRoom: boolean;
  isRoomHost: boolean;
  localStatus: TransportLocalStatus;
  localHasTrack: boolean;
  localDuration: number;
  localPosition: number;
  connectState: ConnectState;
  receivedAt: number;
}

/** Resolved destination for user-initiated transport actions. */
export type TransportTarget =
  | {
      kind: "room";
      isHost: boolean;
      canControlPlayback: true;
      canControlTrack: boolean;
      canToggleShuffle: false;
      canCycleRepeat: false;
    }
  | {
      kind: "connect";
      deviceId: number;
      playback: ConnectPlayback | null;
      canControlPlayback: true;
      canControlTrack: true;
      canToggleShuffle: true;
      canCycleRepeat: true;
    }
  | {
      kind: "local";
      canControlPlayback: true;
      canControlTrack: true;
      canToggleShuffle: true;
      canCycleRepeat: true;
    }
  | {
      kind: "none";
      canControlPlayback: false;
      canControlTrack: false;
      canToggleShuffle: false;
      canCycleRepeat: false;
    };

/** Room control surface used when the user is inside a listening room. */
export interface RoomTransportHandlers {
  toggle(): void;
  play(): void;
  pause(): void;
  next(): void;
  prev(): void;
  seek(seconds: number): void;
}

/** Strictly local player operations that never forward commands back out to Connect. */
export interface LocalTransportHandlers {
  toggle(): void;
  play(): void;
  pause(): void;
  next(): void;
  prev(): void;
  seek(seconds: number): void;
  toggleShuffle(): void;
  cycleRepeat(): void;
  setVolume(volume: number): void;
  toggleMute(): void;
}

/** Full local command executor used when applying an incoming `connect:command` from another device. */
export interface LocalCommandExecutor extends LocalTransportHandlers {
  setMuted(muted: boolean): void;
  setRepeat(repeat: RepeatMode): void;
  playFrom(tracks: Track[], index: number, source: QueueSource): void;
  playNext(track: Track): void;
  addToQueue(track: Track): void;
  applyTransfer(
    queue: Track[],
    index: number,
    opts: { position: number; playing: boolean; volume: number; muted: boolean; shuffle: boolean; repeat: RepeatMode },
  ): void;
}

/** Dependencies required to create a unified user-initiated transport dispatcher. */
export interface TransportDispatcherDeps {
  getContext(): TransportContext;
  room: RoomTransportHandlers;
  local: LocalTransportHandlers;
  sendConnectCommand(cmd: ConnectCommand, targetDevice: number): void;
  onRoomGuestBlocked?: (action: "next" | "prev" | "seek") => void;
  nowMs?: () => number;
}

/** Unified transport controls shared across UI buttons, global hotkeys, Web Media Session, and Android Media3. */
export interface TransportDispatcher {
  resolve(): TransportTarget;
  toggle(): void;
  play(): void;
  pause(): void;
  next(): void;
  prev(): void;
  seek(seconds: number): void;
  seekBy(delta: number): void;
  toggleShuffle(): void;
  cycleRepeat(): void;
  setVolume(volume: number, muted?: boolean): void;
  toggleMute(currentVolume: number, currentMuted: boolean): void;
}

/** Snapshot needed to mirror the active playback target into the OS/browser Media Session. */
export interface MediaSessionView {
  targetKind: TransportTarget["kind"];
  track: Track | null;
  playbackState: "none" | "playing" | "paused";
  duration: number;
  position: number;
}

const REPEAT_ORDER: readonly RepeatMode[] = ["off", "all", "one"];

/** Returns true when the Connect state names an active remote device that is currently online. */
export function isActiveDeviceOnline(state: ConnectState): boolean {
  if (state.activeDevice === null) return false;
  const active = state.devices.find((d) => d.id === state.activeDevice);
  return !!active && active.online;
}

/** Returns true when Connect is signed in and an online remote device (not this one) is currently active. */
export function isRemoteDeviceAvailable(state: ConnectState): boolean {
  return (
    state.connected &&
    state.selfId !== null &&
    state.activeDevice !== null &&
    state.activeDevice !== state.selfId &&
    isActiveDeviceOnline(state)
  );
}

/** Returns true when the local audio player is not actively playing or loading a track. */
export function isLocalIdle(status: TransportLocalStatus): boolean {
  return status !== "playing" && status !== "loading";
}

/**
 * Computes the estimated playback position (seconds) of a remote Connect snapshot at `nowMs`
 * without calling `Date.now()` or `performance.now()` implicitly.
 */
export function estimateRemotePosition(
  playback: ConnectPlayback | null,
  serverNow: number,
  receivedAt: number,
  nowMs = typeof performance !== "undefined" ? performance.now() : 0,
): number {
  if (!playback) return 0;
  const durationS = playback.track ? playback.track.durationMs / 1000 : 0;
  const age = playback.playing && serverNow > 0 ? Math.max(0, serverNow - playback.at) : 0;
  const elapsed = playback.playing ? Math.max(0, age + Math.max(0, nowMs - receivedAt)) / 1000 : 0;
  const raw = playback.position + elapsed;
  return durationS > 0 ? Math.min(durationS, Math.max(0, raw)) : Math.max(0, raw);
}

/**
 * Resolves which playback target should receive a user-initiated transport action.
 * Listening rooms always win over Connect; Connect wins over local when an online remote
 * device is active and local playback is idle/paused (including when the local queue is empty).
 */
export function resolveTransportTarget(ctx: TransportContext): TransportTarget {
  if (ctx.inRoom) {
    return {
      kind: "room",
      isHost: ctx.isRoomHost,
      canControlPlayback: true,
      canControlTrack: ctx.isRoomHost,
      canToggleShuffle: false,
      canCycleRepeat: false,
    };
  }

  if (isRemoteDeviceAvailable(ctx.connectState) && isLocalIdle(ctx.localStatus)) {
    return {
      kind: "connect",
      deviceId: ctx.connectState.activeDevice!,
      playback: ctx.connectState.playback,
      canControlPlayback: true,
      canControlTrack: true,
      canToggleShuffle: true,
      canCycleRepeat: true,
    };
  }

  if (ctx.localHasTrack || !isLocalIdle(ctx.localStatus)) {
    return {
      kind: "local",
      canControlPlayback: true,
      canControlTrack: true,
      canToggleShuffle: true,
      canCycleRepeat: true,
    };
  }

  return {
    kind: "none",
    canControlPlayback: false,
    canControlTrack: false,
    canToggleShuffle: false,
    canCycleRepeat: false,
  };
}

function clampSeekTarget(position: number, duration: number): number {
  const nonNeg = Math.max(0, Number.isFinite(position) ? position : 0);
  return duration > 0 ? Math.min(duration, nonNeg) : nonNeg;
}

/**
 * Builds the unified transport dispatcher used by player UI controls, global hotkeys,
 * Web Media Session handlers, and Android Media3 remote actions.
 */
export function createTransportDispatcher(deps: TransportDispatcherDeps): TransportDispatcher {
  const now = () => deps.nowMs?.() ?? (typeof performance !== "undefined" ? performance.now() : 0);
  const resolve = () => resolveTransportTarget(deps.getContext());

  const seekTo = (seconds: number) => {
    if (!Number.isFinite(seconds)) return;
    const ctx = deps.getContext();
    const target = resolveTransportTarget(ctx);
    const pos = Math.max(0, seconds);
    switch (target.kind) {
      case "room":
        if (target.canControlTrack) deps.room.seek(pos);
        else deps.onRoomGuestBlocked?.("seek");
        break;
      case "connect":
        deps.sendConnectCommand({ op: "seek", position: pos }, target.deviceId);
        break;
      case "local":
        deps.local.seek(pos);
        break;
      case "none":
        break;
    }
  };

  return {
    resolve,
    toggle() {
      const target = resolve();
      switch (target.kind) {
        case "room":
          deps.room.toggle();
          break;
        case "connect":
          deps.sendConnectCommand({ op: "toggle" }, target.deviceId);
          break;
        case "local":
          deps.local.toggle();
          break;
        case "none":
          break;
      }
    },
    play() {
      const target = resolve();
      switch (target.kind) {
        case "room":
          deps.room.play();
          break;
        case "connect":
          deps.sendConnectCommand({ op: "play" }, target.deviceId);
          break;
        case "local":
          deps.local.play();
          break;
        case "none":
          break;
      }
    },
    pause() {
      const target = resolve();
      switch (target.kind) {
        case "room":
          deps.room.pause();
          break;
        case "connect":
          deps.sendConnectCommand({ op: "pause" }, target.deviceId);
          break;
        case "local":
          deps.local.pause();
          break;
        case "none":
          break;
      }
    },
    next() {
      const target = resolve();
      switch (target.kind) {
        case "room":
          if (target.canControlTrack) deps.room.next();
          else deps.onRoomGuestBlocked?.("next");
          break;
        case "connect":
          deps.sendConnectCommand({ op: "next" }, target.deviceId);
          break;
        case "local":
          deps.local.next();
          break;
        case "none":
          break;
      }
    },
    prev() {
      const target = resolve();
      switch (target.kind) {
        case "room":
          if (target.canControlTrack) deps.room.prev();
          else deps.onRoomGuestBlocked?.("prev");
          break;
        case "connect":
          deps.sendConnectCommand({ op: "prev" }, target.deviceId);
          break;
        case "local":
          deps.local.prev();
          break;
        case "none":
          break;
      }
    },
    seek: seekTo,
    seekBy(delta: number) {
      if (!Number.isFinite(delta)) return;
      const ctx = deps.getContext();
      const target = resolveTransportTarget(ctx);
      switch (target.kind) {
        case "room": {
          if (!target.canControlTrack) {
            deps.onRoomGuestBlocked?.("seek");
            return;
          }
          deps.room.seek(clampSeekTarget(ctx.localPosition + delta, ctx.localDuration));
          break;
        }
        case "connect": {
          const cur = estimateRemotePosition(target.playback, ctx.connectState.now, ctx.receivedAt, now());
          const duration = target.playback?.track ? target.playback.track.durationMs / 1000 : 0;
          deps.sendConnectCommand({ op: "seek", position: clampSeekTarget(cur + delta, duration) }, target.deviceId);
          break;
        }
        case "local":
          deps.local.seek(clampSeekTarget(ctx.localPosition + delta, ctx.localDuration));
          break;
        case "none":
          break;
      }
    },
    toggleShuffle() {
      const target = resolve();
      if (target.kind === "room") return;
      if (target.kind === "connect") {
        deps.sendConnectCommand({ op: "shuffle", shuffle: !(target.playback?.shuffle ?? false) }, target.deviceId);
        return;
      }
      // Allow toggling local shuffle preference even before a track is queued.
      deps.local.toggleShuffle();
    },
    cycleRepeat() {
      const target = resolve();
      if (target.kind === "room") return;
      if (target.kind === "connect") {
        const cur = target.playback?.repeat ?? "off";
        const next = REPEAT_ORDER[(REPEAT_ORDER.indexOf(cur) + 1) % REPEAT_ORDER.length] ?? "off";
        deps.sendConnectCommand({ op: "repeat", repeat: next }, target.deviceId);
        return;
      }
      // Allow cycling local repeat preference even before a track is queued.
      deps.local.cycleRepeat();
    },
    setVolume(volume: number, muted = false) {
      const clamped = Math.max(0, Math.min(1, Number.isFinite(volume) ? volume : 0.8));
      const target = resolve();
      if (target.kind === "connect") {
        deps.sendConnectCommand({ op: "volume", volume: clamped, muted }, target.deviceId);
        return;
      }
      deps.local.setVolume(clamped);
    },
    toggleMute(currentVolume: number, currentMuted: boolean) {
      const target = resolve();
      if (target.kind === "connect") {
        const vol = target.playback?.volume ?? currentVolume;
        const muted = !(target.playback?.muted ?? currentMuted);
        deps.sendConnectCommand({ op: "volume", volume: vol, muted }, target.deviceId);
        return;
      }
      deps.local.toggleMute();
    },
  };
}

/**
 * Resolves the metadata, playback state, and position that Web Media Session should expose
 * so OS media keys and flyouts match either the active Connect remote device or local/room playback.
 */
export function getMediaSessionView(
  ctx: TransportContext & { localTrack: Track | null },
  nowMs = typeof performance !== "undefined" ? performance.now() : 0,
): MediaSessionView {
  const target = resolveTransportTarget(ctx);
  if (target.kind === "connect") {
    const track = target.playback?.track ?? null;
    const duration = track ? track.durationMs / 1000 : 0;
    return {
      targetKind: "connect",
      track,
      playbackState: !track ? "none" : target.playback?.playing ? "playing" : "paused",
      duration,
      position: estimateRemotePosition(target.playback, ctx.connectState.now, ctx.receivedAt, nowMs),
    };
  }

  const track = ctx.localTrack;
  return {
    targetKind: target.kind,
    track,
    playbackState: !track ? "none" : ctx.localStatus === "playing" || ctx.localStatus === "loading" ? "playing" : "paused",
    duration: ctx.localDuration,
    position: ctx.localPosition,
  };
}

/**
 * Returns true when an incoming Connect state carries a new playback or session snapshot
 * (so `receivedAt` should be refreshed; unchanged snapshots on background resume keep their timestamp).
 */
export function didConnectSnapshotChange(prev: ConnectState, next: ConnectState): boolean {
  return (
    next.connected !== prev.connected ||
    next.selfId !== prev.selfId ||
    next.activeDevice !== prev.activeDevice ||
    next.now !== prev.now ||
    next.playback?.at !== prev.playback?.at ||
    next.playback?.position !== prev.playback?.position ||
    next.playback?.playing !== prev.playback?.playing ||
    next.playback?.track?.id !== prev.playback?.track?.id
  );
}

/**
 * Returns true when this device was the active Connect player and another device just claimed
 * or received active playback, meaning local audio must pause so only one device plays at once.
 */
export function wasDisplacedByRemote(prev: ConnectState, next: ConnectState): boolean {
  return (
    prev.connected &&
    prev.selfId !== null &&
    prev.activeDevice === prev.selfId &&
    next.connected &&
    next.activeDevice !== null &&
    next.activeDevice !== next.selfId
  );
}

/**
 * Executes an incoming `connect:command` directly against `executor` (never re-emitting `connect:command`),
 * returning true when the command was applied and false when ignored (e.g. inside a listening room).
 */
export function applyIncomingConnectCommand(
  cmd: ConnectCommand,
  executor: LocalCommandExecutor,
  opts: { inRoom: boolean; currentShuffle: boolean },
): boolean {
  if (opts.inRoom) return false;
  if (cmd.op === "transfer" && !cmd.playback) return false;

  switch (cmd.op) {
    case "play":
      executor.play();
      return true;
    case "pause":
      executor.pause();
      return true;
    case "toggle":
      executor.toggle();
      return true;
    case "next":
      executor.next();
      return true;
    case "prev":
      executor.prev();
      return true;
    case "seek":
      executor.seek(Math.max(0, cmd.position));
      return true;
    case "volume":
      executor.setVolume(cmd.volume);
      if (cmd.muted !== undefined) executor.setMuted(cmd.muted);
      return true;
    case "shuffle":
      if (opts.currentShuffle !== cmd.shuffle) executor.toggleShuffle();
      return true;
    case "repeat":
      executor.setRepeat(cmd.repeat);
      return true;
    case "playTrack": {
      const queue = cmd.queue?.length ? cmd.queue : [cmd.track];
      const idx = cmd.index !== undefined && cmd.index >= 0 && cmd.index < queue.length ? cmd.index : 0;
      executor.playFrom(queue, idx, { kind: "static" });
      return true;
    }
    case "queueAdd":
      if (cmd.next) executor.playNext(cmd.track);
      else executor.addToQueue(cmd.track);
      return true;
    case "transfer": {
      const pb = cmd.playback;
      const queue = pb.queue.length ? pb.queue : pb.track ? [pb.track] : [];
      let index = pb.index;
      if (queue.length && (index < 0 || index >= queue.length || (pb.track && queue[index]?.id !== pb.track.id))) {
        const match = pb.track ? queue.findIndex((t) => t.id === pb.track!.id) : -1;
        index = match >= 0 ? match : 0;
      }
      executor.applyTransfer(queue, index, {
        position: Math.max(0, pb.position),
        playing: pb.playing,
        volume: pb.volume,
        muted: pb.muted,
        shuffle: pb.shuffle,
        repeat: pb.repeat,
      });
      return true;
    }
  }
}
