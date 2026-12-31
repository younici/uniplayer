import { create } from "zustand";
import type { HotkeyAction, PlayerInfo, UpdateStatus } from "@shared/ipc";
import { isMobile } from "@shared/platform";
import * as engine from "@/audio/engine";
import { tr } from "@/i18n";
import { useConnect } from "@/state/connect";
import { transport, usePlayer, usePosition } from "@/state/player";
import { call, on } from "./sky";
import { estimateRemotePosition } from "./transport";

/** What main reports back: updates, global shortcuts that another app holds. */
export const useSystem = create<{ update: UpdateStatus; hotkeysFailed: HotkeyAction[] }>(() => ({
  update: { state: "idle" },
  hotkeysFailed: [],
}));

/**
 * The page's side of the tray, global shortcuts and notifications: commands from main drive the player, and main
 * hears about the current track and play state (only when they change).
 */
export function initSystemBridge() {
  on("player:command", (c) => {
    if (c === "playPause") transport.toggle();
    else if (c === "next") transport.next();
    else transport.prev();
  });
  on("hotkeys:failed", (failed) => useSystem.setState({ hotkeysFailed: failed }));
  on("update:status", (update) => useSystem.setState({ update }));

  if (!isMobile()) initPlayerReports();

  // page errors go to the log file (Settings → Diagnostics)
  window.addEventListener("error", (e) => void call("log:write", `${e.message} @ ${e.filename}:${e.lineno}`).catch(() => undefined));
  window.addEventListener("unhandledrejection", (e) => void call("log:write", `unhandled: ${String(e.reason)}`).catch(() => undefined));
}

/** Mirror the same target as the playback controls, including a phone playing while this PC is idle. */
export function currentPlayerInfo(): PlayerInfo {
  const s = usePlayer.getState();
  const target = transport.resolve();
  const remote = target.kind === "connect";
  const t = remote ? target.playback?.track : s.queue[s.index];
  if (!t) return { track: null, playing: false };
  // Embedded covers and local file paths have no use outside the WebView.
  const track = {
    id: t.id, title: t.title, artist: t.artist,
    artworkUrl: t.artworkUrl?.startsWith("https://") ? t.artworkUrl : null,
    permalinkUrl: t.permalinkUrl?.startsWith("https://") ? t.permalinkUrl : undefined,
  };
  const playing = remote ? target.playback?.playing === true : s.status === "playing";
  if (!playing) return { track, playing };

  const { state, receivedAt } = useConnect.getState();
  const rawPos = remote ? estimateRemotePosition(target.playback, state.now, receivedAt) : engine.currentTime();
  const position = Number.isFinite(rawPos) ? Math.max(0, rawPos) : 0;
  const startedAt = Math.max(0, Math.round(Date.now() - position * 1000));
  const localDur = Number.isFinite(s.duration) && s.duration > 0 ? s.duration * 1000 : t.durationMs;
  const rawDur = remote ? t.durationMs : localDur;
  const durationMs = Number.isFinite(rawDur) && rawDur > 0 ? Math.round(rawDur) : undefined;
  return { track, playing, startedAt, ...(durationMs !== undefined ? { durationMs } : {}) };
}

/** Coalesce synchronous track/status changes and keep slower IPC calls in playback order. */
function initPlayerReports() {
  // Allow two 250 ms desktop position ticks of jitter without losing short seeks.
  const clockToleranceMs = 500;
  let last: PlayerInfo | undefined;
  let pending = false;
  let dirty = false;
  const report = async () => {
    const info = currentPlayerInfo();
    // Discord advances the clock itself. A seek or late artwork still needs an update.
    const prev = last?.track;
    const next = info.track;
    if (
      last?.playing === info.playing && last.durationMs === info.durationMs &&
      prev?.id === next?.id && prev?.title === next?.title && prev?.artist === next?.artist &&
      prev?.artworkUrl === next?.artworkUrl && prev?.permalinkUrl === next?.permalinkUrl &&
      Math.abs((info.startedAt ?? 0) - (last.startedAt ?? 0)) < clockToleranceMs
    ) return;
    try {
      await call("player:state", info, { appName: tr.appName, openOnSoundCloud: tr.openOnSoundCloud });
      last = info;
    } catch {
      // A later position or state update will retry after a transient bridge failure.
      last = undefined;
    }
  };
  const schedule = () => {
    if (pending) {
      dirty = true;
      return;
    }
    pending = true;
    queueMicrotask(async () => {
      try {
        do {
          dirty = false;
          await report();
        } while (dirty);
      } finally {
        pending = false;
      }
    });
  };
  usePlayer.subscribe(schedule);
  usePosition.subscribe(schedule);
  useConnect.subscribe(schedule);
  schedule();
}
