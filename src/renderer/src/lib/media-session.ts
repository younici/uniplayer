import { artwork } from "@shared/types";
import { getMediaSessionView } from "@/lib/transport";
import { useConnect } from "@/state/connect";
import { transport, usePlayer, usePosition } from "@/state/player";
import { useRoom } from "@/state/room";

/**
 * The keyboard's media keys and Windows' media flyout (cover, title, ⏮ ⏯ ⏭, the seek bar) through the Media Session
 * API: Chromium hands it to Windows' System Media Transport Controls. Updated only when something changes.
 */
export function initMediaSession() {
  const ms = navigator.mediaSession;
  if (!ms) return;
  const handlers: [MediaSessionAction, MediaSessionActionHandler][] = [
    ["play", () => transport.play()],
    ["pause", () => transport.pause()],
    ["previoustrack", () => transport.prev()],
    ["nexttrack", () => transport.next()],
    ["seekbackward", (d) => transport.seekBy(-(d.seekOffset ?? 10))],
    ["seekforward", (d) => transport.seekBy(d.seekOffset ?? 10)],
    ["seekto", (d) => d.seekTime !== undefined && transport.seek(d.seekTime)],
    ["stop", () => transport.pause()],
  ];
  for (const [action, fn] of handlers) {
    try {
      ms.setActionHandler(action, fn);
    } catch {
      /* not supported here */
    }
  }

  let trackId: number | null = null;
  let state = "";
  let positionAt = 0;
  let lastDuration = 0;
  let lastTargetKind = "";
  let lastRemoteAt = 0;
  let lastRemotePos = -1;

  const currentView = () => {
    const p = usePlayer.getState();
    const pos = usePosition.getState().position;
    const c = useConnect.getState();
    const r = useRoom.getState();
    return getMediaSessionView({
      inRoom: !!r.room,
      isRoomHost: !!r.room && r.room.host === r.me,
      localStatus: p.status,
      localHasTrack: p.index >= 0,
      localDuration: p.duration,
      localPosition: pos,
      localTrack: p.queue[p.index] ?? null,
      connectState: c.state,
      receivedAt: c.receivedAt,
    });
  };

  const applyPosition = (duration: number, position: number) => {
    if (!(duration > 0)) return;
    try {
      ms.setPositionState({ duration, position: Math.min(duration, Math.max(0, position)), playbackRate: 1 });
    } catch {
      /* a position past the end while the next track loads */
    }
  };

  const sync = () => {
    const view = currentView();
    const t = view.track;
    if ((t?.id ?? null) !== trackId) {
      trackId = t?.id ?? null;
      ms.metadata = t
        ? new MediaMetadata({
            title: t.title,
            artist: t.artist,
            artwork: t.artworkUrl ? [{ src: artwork(t.artworkUrl, "t500x500") ?? t.artworkUrl, sizes: "500x500", type: "image/jpeg" }] : [],
          })
        : null;
    }

    const remoteSnap = view.targetKind === "connect" ? useConnect.getState().state.playback : null;
    const remoteChanged =
      view.targetKind === "connect" &&
      (lastTargetKind !== "connect" ||
        (remoteSnap?.at ?? 0) !== lastRemoteAt ||
        (remoteSnap?.position ?? -1) !== lastRemotePos);

    if (view.playbackState !== state) {
      state = view.playbackState;
      ms.playbackState = view.playbackState as MediaSessionPlaybackState;
      applyPosition(view.duration, view.position);
    } else if (view.duration !== lastDuration || remoteChanged) {
      applyPosition(view.duration, view.position);
    }

    lastDuration = view.duration;
    lastTargetKind = view.targetKind;
    lastRemoteAt = remoteSnap?.at ?? 0;
    lastRemotePos = remoteSnap?.position ?? -1;
  };

  sync();
  usePlayer.subscribe(sync);
  useConnect.subscribe(sync);
  useRoom.subscribe(sync);
  // the flyout's seek bar: after local jumps (it runs on its own between them)
  usePosition.subscribe(({ position: p }) => {
    const view = currentView();
    if (view.targetKind !== "connect" && (Math.abs(p - positionAt) > 2 || p < positionAt)) {
      applyPosition(view.duration, p);
    }
    positionAt = p;
  });
}
