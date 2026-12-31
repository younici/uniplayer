import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { registerBackHandler } from "@/lib/androidBack";
import { useIsMobile } from "@/lib/useMobile";
import Modal from "../ui/Modal";
import type { AutopilotMode, Playlist, QueueSource, Track } from "@shared/types";
import { artwork } from "@shared/types";
import { queryClient } from "@/api/queries";
import { useT, dateLocale } from "@/i18n";
import { getAutopilotTrackDebugSummary } from "@/lib/autopilot-telemetry";
import { duration } from "@/lib/format";
import { connectActions, useConnect } from "@/state/connect";
import { isManualQueueTrack, player, usePlayer } from "@/state/player";
import { useRoom } from "@/state/room";
import { useSettings } from "@/state/settings";
import { useUi } from "@/state/ui";
import { savePlaylistParts } from "@/lib/playlists";
import RoomPanel from "../room/RoomPanel";
import Icon from "../ui/Icon";

const SHOWN = 200;

/** "Playing from …": the list the queue came from, in words. */
export function useSourceLabel(): string | null {
  const t = useT();
  const source = usePlayer((s) => s.source);
  return sourceLabel(source, t);
}

export function sourceLabel(source: QueueSource, t: ReturnType<typeof useT>): string | null {
  switch (source.kind) {
    case "likes":
      return source.userId === "me" ? t.sourceLikes : t.likes;
    case "playlist":
      return queryClient.getQueryData<Playlist>(["playlist", source.playlistId])?.title ?? useSettings.getState().pinnedPlaylists.find((p) => p.id === source.playlistId)?.title ?? t.playlist;
    case "feed":
      return t.sourceFeed;
    case "search":
      return t.sourceSearch(source.query);
    case "userTracks":
      return t.tracksTab;
    default:
      return null;
  }
}

function Cover({ url, size, onPlay, playLabel }: { url: string | null; size: number; onPlay?: () => void; playLabel?: string }) {
  return (
    <span className="relative block shrink-0 overflow-hidden rounded-[4px] bg-white/[0.06]" style={{ width: size, height: size }}>
      {url && <img src={artwork(url, size > 40 ? "t300x300" : "large") ?? undefined} alt="" loading="lazy" className="h-full w-full object-cover" draggable={false} />}
      {onPlay && (
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            onPlay();
          }}
          aria-label={playLabel}
          title={playLabel}
          className="absolute inset-0 grid place-items-center bg-black/55 text-white opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100"
        >
          <Icon name="play" size={12} />
        </button>
      )}
    </span>
  );
}

const EDGE_SCROLL_PX = 44;

function rowAtPoint(clientX: number, clientY: number, scroller: HTMLElement | null): number | null {
  const direct = document.elementFromPoint(clientX, clientY)?.closest<HTMLElement>("[data-queue-index]");
  if (direct) return Number(direct.dataset.queueIndex);
  // Fall back to the nearest rendered row when dragging over section headings or past the end.
  const rows = (scroller ?? document).querySelectorAll<HTMLElement>("[data-queue-index]");
  let best: HTMLElement | null = null;
  let bestDist = Infinity;
  for (const row of rows) {
    const r = row.getBoundingClientRect();
    const dist = clientY < r.top ? r.top - clientY : clientY > r.bottom ? clientY - r.bottom : 0;
    if (dist < bestDist) {
      bestDist = dist;
      best = row;
    }
  }
  return best ? Number(best.dataset.queueIndex) : null;
}

// Only the handle captures a drag. A swipe over the title still scrolls a long queue.
function MoveHandle({ track, index, open, mark, onTouchDrag }: {
  track: Track;
  index: number;
  open(): void;
  mark(target: number | null): void;
  onTouchDrag(active: boolean): void;
}) {
  const t = useT();
  const startY = useRef<number | null>(null);
  const moved = useRef(false);
  const scrollerRef = useRef<HTMLElement | null>(null);
  const pointerRef = useRef<{ x: number; y: number } | null>(null);
  const rafRef = useRef(0);
  const onTouchDragRef = useRef(onTouchDrag);
  const markRef = useRef(mark);

  useEffect(() => {
    onTouchDragRef.current = onTouchDrag;
    markRef.current = mark;
  }, [onTouchDrag, mark]);

  const stopScroll = () => {
    if (rafRef.current) {
      cancelAnimationFrame(rafRef.current);
      rafRef.current = 0;
    }
  };

  const reset = () => {
    stopScroll();
    startY.current = null;
    pointerRef.current = null;
    scrollerRef.current = null;
    onTouchDrag(false);
    mark(null);
  };

  useEffect(() => () => {
    if (rafRef.current) cancelAnimationFrame(rafRef.current);
    if (moved.current && startY.current !== null) {
      onTouchDragRef.current(false);
      markRef.current(null);
    }
  }, []);

  const stepScroll = () => {
    rafRef.current = 0;
    const scroller = scrollerRef.current;
    const pt = pointerRef.current;
    if (!scroller || !pt || !moved.current || startY.current === null) return;
    const rect = scroller.getBoundingClientRect();
    let delta = 0;
    if (pt.y < rect.top + EDGE_SCROLL_PX) {
      const ratio = Math.min(1, (rect.top + EDGE_SCROLL_PX - pt.y) / EDGE_SCROLL_PX);
      delta = -Math.ceil(2 + ratio * 10);
    } else if (pt.y > rect.bottom - EDGE_SCROLL_PX) {
      const ratio = Math.min(1, (pt.y - (rect.bottom - EDGE_SCROLL_PX)) / EDGE_SCROLL_PX);
      delta = Math.ceil(2 + ratio * 10);
    }
    if (delta !== 0) {
      const before = scroller.scrollTop;
      scroller.scrollTop += delta;
      if (scroller.scrollTop !== before) {
        mark(rowAtPoint(pt.x, pt.y, scroller));
      }
      rafRef.current = requestAnimationFrame(stepScroll);
    }
  };

  return (
    <button
      type="button"
      className="m-move grid shrink-0 touch-none place-items-center text-muted"
      aria-label={`${t.queueMove}: ${track.title}`}
      onPointerDown={(e) => {
        if (!e.isPrimary) return;
        moved.current = false;
        startY.current = e.clientY;
        pointerRef.current = { x: e.clientX, y: e.clientY };
        scrollerRef.current = e.currentTarget.closest<HTMLElement>(".m-queue");
        e.currentTarget.setPointerCapture(e.pointerId);
      }}
      onPointerMove={(e) => {
        if (startY.current === null || !e.isPrimary) return;
        pointerRef.current = { x: e.clientX, y: e.clientY };
        if (!moved.current && Math.abs(e.clientY - startY.current) > 6) {
          moved.current = true;
          onTouchDrag(true);
        }
        if (moved.current) {
          mark(rowAtPoint(e.clientX, e.clientY, scrollerRef.current));
          const scroller = scrollerRef.current;
          if (scroller) {
            const rect = scroller.getBoundingClientRect();
            const nearEdge = e.clientY < rect.top + EDGE_SCROLL_PX || e.clientY > rect.bottom - EDGE_SCROLL_PX;
            if (nearEdge && !rafRef.current) rafRef.current = requestAnimationFrame(stepScroll);
            else if (!nearEdge) stopScroll();
          }
        }
      }}
      onPointerUp={(e) => {
        if (!e.isPrimary || startY.current === null) return;
        const to = rowAtPoint(e.clientX, e.clientY, scrollerRef.current);
        if (moved.current && to !== null && to !== index && usePlayer.getState().queue[index] === track) {
          player.move(index, to);
        }
        reset();
      }}
      onPointerCancel={reset}
      onLostPointerCapture={reset}
      onClick={(e) => {
        e.stopPropagation();
        if (!moved.current || !e.detail) open();
      }}
    >
      <Icon name="grip" size={18} />
    </button>
  );
}

function Item({ track, index, alt, isAuto, dragging, over, drag, touch, openMove, mark, onTouchDrag }: { touch: boolean; openMove(): void; mark(target: number | null): void; onTouchDrag(active: boolean): void; track: Track; index: number; alt: boolean; isAuto: boolean; dragging: boolean; over: boolean; drag: { start: () => void; over: () => void; drop: () => void; end: () => void } }) {
  const t = useT();
  const toast = useUi((s) => s.showToast);
  const onKey = (e: KeyboardEvent) => {
    if (e.target !== e.currentTarget) return;
    if (e.key === "Enter") player.jumpTo(index);
    else if (e.key === "Delete") player.removeAt(index);
    else if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
      e.preventDefault();
      player.move(index, index + (e.key === "ArrowUp" ? -1 : 1));
    }
  };
  return (
    <li
      draggable={!touch}
      data-queue-index={index}
      tabIndex={0}
      onDragStart={(e) => {
        e.dataTransfer.effectAllowed = "move";
        drag.start();
      }}
      onDragOver={(e) => {
        e.preventDefault();
        drag.over();
      }}
      onDrop={(e) => {
        e.preventDefault();
        drag.drop();
      }}
      onDragEnd={drag.end}
      onClick={() => touch && player.jumpTo(index)}
      onDoubleClick={() => !touch && player.jumpTo(index)}
      onKeyDown={onKey}
      title={import.meta.env.DEV && isAuto ? (getAutopilotTrackDebugSummary(track.id) ?? undefined) : undefined}
      className={`s-qi group relative ${touch ? "cursor-pointer" : "cursor-default"} ${dragging ? "opacity-40" : ""}`}
    >
      {over && <span aria-hidden="true" className="absolute inset-x-2 -top-px h-0.5 rounded bg-[var(--accent)]" />}
      {touch && <MoveHandle index={index} track={track} open={openMove} mark={mark} onTouchDrag={onTouchDrag} />}
      <Cover url={track.artworkUrl} size={touch ? 36 : 28} onPlay={() => player.jumpTo(index)} playLabel={`${t.play}: ${track.title}`} />
      <span className="min-w-0 flex-1">
        <span className="t flex items-center">
          <span className="truncate">{track.title}</span>
          {alt && <span className="s-tag shrink-0">ALT</span>}
        </span>
        <span className="s block">{track.artist}</span>
      </span>
      <span className="d max-md:hidden group-hover:hidden group-focus-within:hidden">{duration(track.durationMs)}</span>
      <span className="queue-actions ml-auto hidden shrink-0 items-center gap-0.5 max-md:flex group-focus-within:flex group-hover:flex">
        {isAuto && (
          <button
            type="button"
            data-queue-action="dislike"
            aria-label={`${t.autopilotDislike}: ${track.title}`}
            title={t.autopilotDislike}
            onClick={(e) => {
              e.stopPropagation();
              const undo: (() => void) | null | void = player.dislikeAutopilotTrack(index);
              if (typeof undo === "function") {
                toast(t.autopilotDislikedToast, { label: t.undo, onClick: undo });
              }
            }}
            className="grid h-6 w-6 place-items-center rounded-md text-[var(--s-dim)] hover:text-text max-md:h-8 max-md:w-8"
          >
            <Icon name="block" size={12} />
          </button>
        )}
        <button
          type="button"
          data-queue-action="remove"
          aria-label={`${t.remove}: ${track.title}`}
          title={t.remove}
          onClick={(e) => {
            e.stopPropagation();
            player.removeAt(index);
          }}
          className="grid h-6 w-6 place-items-center rounded-md text-[var(--s-dim)] hover:text-text max-md:h-8 max-md:w-8"
        >
          <Icon name="close" size={12} />
        </button>
      </span>
    </li>
  );
}

function RemoteQueueList() {
  const t = useT();
  const state = useConnect((s) => s.state);
  const toast = useUi((s) => s.showToast);
  const playback = state.playback;
  const remoteDevice = state.devices.find((d) => d.id === state.activeDevice) ?? null;
  const remoteQueue = playback?.queue ?? [];

  let activeIdx = playback ? playback.index : -1;
  if (activeIdx < 0 || activeIdx >= remoteQueue.length) {
    activeIdx = playback?.track ? remoteQueue.findIndex((x) => x.id === playback.track!.id) : -1;
  }
  const current = playback?.track ?? (activeIdx >= 0 ? remoteQueue[activeIdx] : undefined);

  const playRemoteTrack = (track: Track, index: number) => {
    void connectActions
      .command({ op: "playTrack", track, queue: remoteQueue, index }, state.activeDevice ?? undefined)
      .catch(() => toast(t.connectFailed));
  };

  return (
    <>
      {current && (
        <div className="s-np">
          <Cover url={current.artworkUrl} size={44} />
          <div className="min-w-0">
            {remoteDevice && <div className="s-lbl mb-[3px] truncate text-[var(--accent)]">{t.connectPlayingOn(remoteDevice.name)}</div>}
            <div className="truncate text-[13px] font-semibold text-text">{current.title}</div>
            <div className="truncate text-[11.5px] text-[var(--s-dim)]">{current.artist}</div>
          </div>
        </div>
      )}
      <div className="s-lbl mx-1.5 mb-1 mt-4 flex">
        {t.queue}
        {remoteQueue.length > 0 && <span className="ml-auto normal-case tracking-normal text-[11px]">{remoteQueue.length}</span>}
      </div>
      {remoteQueue.length ? (
        <ol>
          {remoteQueue.map((track, i) => {
            const isCurrent = i === activeIdx;
            return (
              <li
                key={`${track.id}-${i}`}
                tabIndex={0}
                onClick={() => playRemoteTrack(track, i)}
                onKeyDown={(e) => {
                  if (e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) {
                    e.preventDefault();
                    playRemoteTrack(track, i);
                  }
                }}
                aria-current={isCurrent ? "true" : undefined}
                className={`s-qi group cursor-pointer ${isCurrent ? "bg-[var(--s-sel)]" : ""}`}
              >
                <Cover url={track.artworkUrl} size={28} onPlay={() => playRemoteTrack(track, i)} playLabel={`${t.play}: ${track.title}`} />
                <span className="min-w-0 flex-1">
                  <span className={`t block truncate ${isCurrent ? "text-[var(--accent)]" : ""}`}>{track.title}</span>
                  <span className="s block">{track.artist}</span>
                </span>
                {isCurrent ? (
                  <Icon name="wave" size={14} className="shrink-0 text-[var(--accent)]" />
                ) : (
                  <span className="d">{duration(track.durationMs)}</span>
                )}
              </li>
            );
          })}
        </ol>
      ) : (
        <p className="px-1.5 py-2 text-[12px] text-[var(--s-dim)]">{t.queueEmpty}</p>
      )}
    </>
  );
}

/** Clear-queue (with Undo toast) and Save-as-playlist buttons when upcoming tracks exist. */
export function QueueClearSaveActions({ className = "ml-3" }: { className?: string }) {
  const t = useT();
  const hasUpcoming = usePlayer((s) => s.queue.length > s.index + 1 || s.pending.length > 0);
  const [saving, setSaving] = useState(false);
  const inRoom = useRoom((s) => !!s.room);
  const isRemote = useConnect(
    (s) => s.state.connected && s.state.activeDevice !== null && s.state.selfId !== null && s.state.activeDevice !== s.state.selfId,
  ) && !inRoom;
  const toast = useUi((s) => s.showToast);

  if (isRemote || inRoom || !hasUpcoming) return null;

  const clearQueue = () => {
    const { queue, index, pending, source, autoFrom } = usePlayer.getState();
    const upcoming = queue.slice(index + 1);
    const snapPending = [...pending];
    player.clearUpcoming();
    toast(t.queueCleared, {
      label: t.undo,
      onClick: () => player.restoreUpcoming(upcoming, snapPending, source, autoFrom),
    });
  };
  // Save the current track and the upcoming tracks in their play order.
  const saveQueue = async () => {
    if (saving) return;
    const { queue, index, pending } = usePlayer.getState();
    const date = new Date().toLocaleDateString(dateLocale(), { day: "numeric", month: "short" });
    const ids = [...queue.slice(Math.max(index, 0)).map((track) => track.id), ...pending];
    setSaving(true);
    try {
      const { playlists, saved, skipped } = await savePlaylistParts(t.queuePlaylistTitle(date), ids);
      toast(playlists.length ? t.playlistSaveSummary(saved, playlists.length, skipped) : t.playlistFailed);
    } catch {
      toast(t.playlistFailed);
    } finally {
      setSaving(false);
    }
  };

  return (
    <>
      <button type="button" onClick={clearQueue} className={`${className} text-[11px] text-[var(--s-dim)] hover:text-text`}>
        {t.clearQueue}
      </button>
      <button type="button" onClick={() => void saveQueue()} disabled={saving} title={t.saveQueueHint} className={`${className} text-[11px] text-[var(--s-dim)] hover:text-text`}>
        {t.saveQueue}
      </button>
    </>
  );
}

/** Autopilot on/off switch and recommendation mode selector (Similar / Discovery / Familiar). */
export function AutopilotControls() {
  const t = useT();
  const autopilot = useSettings((s) => s.prefs.autopilot);
  const autopilotMode = useSettings((s) => s.prefs.autopilotMode);
  const setPref = useSettings((s) => s.setPref);

  return (
    <>
      <button type="button" role="switch" aria-checked={autopilot} onClick={() => setPref("autopilot", !autopilot)} className="s-row mt-2 w-full text-left">
        <Icon name="radio" size={17} className="text-muted" />
        <span>
          <span className="t block">{t.autopilot}</span>
          <span className="s block">{t.autopilotShort}</span>
        </span>
        <span className={`s-sw ${autopilot ? "on" : ""}`} />
      </button>
      {autopilot && (
        <div className="s-seg mt-1.5 flex w-full" role="radiogroup" aria-label={t.autopilotMode}>
          {(
            [
              ["similar", t.autopilotModeSimilar],
              ["discovery", t.autopilotModeDiscovery],
              ["familiar", t.autopilotModeFamiliar],
            ] as const satisfies readonly (readonly [AutopilotMode, string])[]
          ).map(([mode, label]) => (
            <button
              key={mode}
              type="button"
              role="radio"
              aria-checked={autopilotMode === mode}
              className={`flex-1 whitespace-nowrap !px-1.5 ${autopilotMode === mode ? "on" : ""}`}
              onClick={() => setPref("autopilotMode", mode)}
            >
              {label}
            </button>
          ))}
        </div>
      )}
    </>
  );
}

/** What is playing and what comes next; drag to reorder (or Alt+↑/↓), Delete removes, double-click plays. */
export function QueueList({ showActions = false }: { showActions?: boolean }) {
  const t = useT();
  const inRoom = useRoom((s) => !!s.room);
  const isRemote = useConnect(
    (s) => s.state.connected && s.state.activeDevice !== null && s.state.selfId !== null && s.state.activeDevice !== s.state.selfId,
  ) && !inRoom;
  const queue = usePlayer((s) => s.queue);
  const index = usePlayer((s) => s.index);
  const pending = usePlayer((s) => s.pending.length);
  const autoFrom = usePlayer((s) => s.autoFrom);
  const substitute = useSettings((s) => s.prefs.substitute);
  const from = useSourceLabel();
  const [drag, setDrag] = useState<number | null>(null);
  const [touchDrag, setTouchDrag] = useState<{ index: number; track: Track; currentIndex: number } | null>(null);
  const [over, setOver] = useState<number | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const touch = useIsMobile();
  const fullOpen = useUi((s) => s.fullOpen);
  const [move, setMove] = useState<{ track: Track; index: number } | null>(null);
  const [filter, setFilter] = useState<string | null>(null);
  const [limit, setLimit] = useState(SHOWN);
  const filterOpen = filter !== null;
  const activeTouchDrag = touchDrag && queue[touchDrag.index] === touchDrag.track && index === touchDrag.currentIndex ? touchDrag.index : null;
  const activeOver = touchDrag !== null && activeTouchDrag === null ? null : over;

  // Clear stale drag indicators if the queue or active track changes mid-drag.
  if (touchDrag !== null && activeTouchDrag === null) {
    setTouchDrag(null);
    if (over !== null) setOver(null);
  }

  useLayoutEffect(() => {
    if (!filterOpen || isRemote || (touch && !fullOpen)) return;
    const unregister = registerBackHandler(50, () => {
      unregister();
      setFilter(null);
      return true;
    });
    return unregister;
  }, [filterOpen, isRemote, touch, fullOpen]);
  const query = filter?.trim().toLocaleLowerCase();
  // Keep real indices through filtering so repeated tracks can still be moved individually.
  const upcoming = useMemo(() => {
    const matches: number[] = [];
    for (let i = index + 1; i < queue.length && matches.length <= limit; i++) {
      const track = queue[i]!;
      if (!query || (track.title + " " + track.artist).toLocaleLowerCase().includes(query)) matches.push(i);
    }
    return matches;
  }, [index, queue, query, limit]);

  if (isRemote) return <RemoteQueueList />;
  const refreshAutopilot = async () => {
    if (refreshing) return;
    setRefreshing(true);
    try {
      await player.refreshAutopilot();
    } finally {
      setRefreshing(false);
    }
  };
  const current = queue[index];

  const more = queue.length - (index + 1) + pending;
  const autoHeaderAt = autoFrom >= 0 ? upcoming.find((i) => i >= autoFrom && !isManualQueueTrack(queue[i]!)) : -1;
  const moveTo = (to: number) => {
    if (move && queue[move.index] === move.track) player.move(move.index, to);
    setMove(null);
  };

  return (
    <>
      {!touch && current && (
        <div className="s-np">
          <Cover url={current.artworkUrl} size={44} />
          <div className="min-w-0">
            {from && <div className="s-lbl mb-[3px] truncate">{from}</div>}
            <div className="truncate text-[13px] font-semibold text-text">{current.title}</div>
            <div className="truncate text-[11.5px] text-[var(--s-dim)]">{current.artist}</div>
          </div>
        </div>
      )}
      <div className="s-lbl mx-1.5 mb-1 mt-4 flex items-center gap-2">
        <span>{t.upNext}</span>
        {showActions && <QueueClearSaveActions className="ml-1 font-normal normal-case tracking-normal" />}
        {more > 0 && <span className="ml-auto normal-case tracking-normal text-[11px]">{t.moreCount(more)}</span>}
        {(more > 1 || filter !== null) && (
          <button type="button" className="queue-filter grid place-items-center hover:text-text" aria-expanded={filter !== null}
            aria-label={t.queueSearch} onClick={() => setFilter(filter === null ? "" : null)}>
            <Icon name={filter === null ? "search" : "close"} size={16} />
          </button>
        )}
      </div>
      {filter !== null && (
        <input
          type="search"
          autoFocus
          value={filter}
          onChange={(event) => {
            setFilter(event.target.value);
            setLimit(SHOWN);
          }}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              event.stopPropagation();
              setFilter(null);
            }
          }}
          className="mb-2 min-h-11 w-full rounded-lg bg-white/5 px-3 text-sm"
          aria-label={t.queueSearch}
          placeholder={t.queueSearch}
          data-keys-own
        />
      )}
      {upcoming.length ? (
        <ol>
          {upcoming.slice(0, limit).map((qi) => {
            const track = queue[qi]!;
            return (
              <Fragment key={`${track.id}-${qi}`}>
                {qi === autoHeaderAt && (
                  <li role="presentation" className="mx-1.5 mb-1 mt-3 flex items-center gap-2">
                    <span className="s-lbl truncate">{t.autopilotHeading}</span>
                    <button type="button" disabled={refreshing} onClick={() => void refreshAutopilot()} title={t.autopilotRefresh} className="ml-auto shrink-0 text-[11px] text-[var(--s-dim)] hover:text-text disabled:opacity-50">
                      {t.autopilotRefresh}
                    </button>
                  </li>
                )}
                <Item
                  track={track}
                  index={qi}
                  alt={substitute && track.playability !== "ok"}
                  isAuto={autoFrom >= 0 && qi >= autoFrom && !isManualQueueTrack(track)}
                  dragging={drag === qi || activeTouchDrag === qi}
                  touch={touch}
                  openMove={() => setMove({ track, index: qi })}
                  mark={setOver}
                  onTouchDrag={(active) =>
                    setTouchDrag((cur) => (active ? { index: qi, track, currentIndex: index } : cur?.index === qi && cur.track === track ? null : cur))
                  }
                  over={activeOver === qi && (touch ? activeTouchDrag !== null && activeOver !== activeTouchDrag : drag !== null && drag !== qi)}
                  drag={{
                    start: () => setDrag(qi),
                    over: () => setOver(qi),
                    drop: () => {
                      if (drag !== null) player.move(drag, qi);
                      setDrag(null);
                      setOver(null);
                    },
                    end: () => {
                      setDrag(null);
                      setOver(null);
                    },
                  }}
                />
              </Fragment>
            );
          })}
        </ol>
      ) : (
        <p className="px-1.5 py-2 text-[12px] text-[var(--s-dim)]">{query ? t.nothingFound : t.queueEmpty}</p>
      )}
      {upcoming.length > limit && (
        <button type="button" className="min-h-11 w-full text-sm text-muted hover:text-text" onClick={() => setLimit(limit + SHOWN)}>{t.showMore}</button>
      )}
      <Modal open={!!move && move.index > index && queue[move.index] === move.track} onClose={() => setMove(null)} label={t.queueMove} className="w-80 p-3">
        {move && (
          <>
            <p className="truncate px-2 py-2 text-sm font-semibold">{move.track.title}</p>
            {([[index + 1, t.playNext], [move.index - 1, t.moveUp], [move.index + 1, t.moveDown]] as const).map(([to, label]) => (
              <button type="button" key={label} className="s-row min-h-11 w-full disabled:opacity-40" disabled={to <= index || to === move.index || to >= queue.length} onClick={() => moveTo(to)}>{label}</button>
            ))}
            <button type="button" className="s-row min-h-11 w-full" onClick={() => setMove(null)}>{t.cancel}</button>
          </>
        )}
      </Modal>
    </>
  );
}

function History() {
  const t = useT();
  const history = useSettings((s) => s.history);
  if (!history.length) return <p className="px-1.5 py-2 text-[12px] text-[var(--s-dim)]">{t.emptyHistory}</p>;
  return (
    <ol>
      {history.slice(0, 100).map((track, i) => (
        <li
          key={`${track.id}-${i}`}
          tabIndex={0}
          onDoubleClick={() => player.playFrom(history, i, { kind: "static" })}
          onKeyDown={(e) => e.target === e.currentTarget && e.key === "Enter" && player.playFrom(history, i, { kind: "static" })}
          className="s-qi group cursor-default"
        >
          <Cover url={track.artworkUrl} size={28} onPlay={() => player.playFrom(history, i, { kind: "static" })} playLabel={`${t.play}: ${track.title}`} />
          <span className="min-w-0 flex-1">
            <span className="t block">{track.title}</span>
            <span className="s block">{track.artist}</span>
          </span>
          <span className="d">{duration(track.durationMs)}</span>
        </li>
      ))}
    </ol>
  );
}

/** Studio: the queue on the right of the window, next to the page. */
export default function StudioQueue() {
  const t = useT();
  const [tab, setTab] = useState<"next" | "history">("next");
  const inRoom = useRoom((s) => !!s.room);
  const isRemote = useConnect(
    (s) => s.state.connected && s.state.activeDevice !== null && s.state.selfId !== null && s.state.activeDevice !== s.state.selfId,
  ) && !inRoom;

  // in a listening room its panel takes the queue's place (the room's queue is in it)
  if (inRoom)
    return (
      <aside aria-label={t.listenTogether} className="s-queue s-glass">
        <RoomPanel />
      </aside>
    );

  return (
    <aside aria-label={t.queue} className="s-queue s-glass">
      <div className="mx-1 mb-2.5 flex items-center">
        <b className="text-[13px] font-semibold text-text">{t.queue}</b>
        {tab === "next" && <QueueClearSaveActions />}
        <div className="s-seg ml-auto" role="tablist">
          <button type="button" role="tab" aria-selected={tab === "next"} className={tab === "next" ? "on" : ""} onClick={() => setTab("next")}>
            {t.next}
          </button>
          <button type="button" role="tab" aria-selected={tab === "history"} className={tab === "history" ? "on" : ""} onClick={() => setTab("history")}>
            {t.history}
          </button>
        </div>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto">{tab === "next" ? <QueueList /> : <History />}</div>
      {!isRemote && <AutopilotControls />}
    </aside>
  );
}
