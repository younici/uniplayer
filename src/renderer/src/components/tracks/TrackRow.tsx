import { memo, type KeyboardEvent } from "react";
import { isMobile } from "@shared/platform";
import { artwork, type Track } from "@shared/types";
import { useT } from "@/i18n";
import { duration } from "@/lib/format";
import { call } from "@/lib/sky";
import { useNav } from "@/state/nav";
import { useOffline } from "@/state/offline";
import { player, useSubs } from "@/state/player";
import { useSettings } from "@/state/settings";
import { useUi } from "@/state/ui";
import { OfflineBadge } from "../playlists/OfflineDownloadButton";
import Icon from "../ui/Icon";

export const ROW_HEIGHT = 56;

interface Props {
  track: Track;
  index: number;
  current: boolean;
  playing: boolean;
  onPlay: (index: number) => void;
}

/**
 * One track row. The active playing track uses a subtle surface tint with an accent title and equalizer indicator.
 * Single-click play works via the hover/focus play control on the index or cover; double-click or Enter plays too,
 * and ↑/↓ move between rows while title and artist links remain Tab-reachable.
 */
function TrackRow({ track, index, current, playing, onPlay }: Props) {
  const t = useT();
  const go = useNav((s) => s.go);
  const openMenu = useUi((s) => s.openMenu);
  const offlineDone = useOffline((s) => s.trackIds.has(track.id));
  const offlineBusy = useOffline((s) => s.activeTrackIds.has(track.id));
  // a protected track plays through another upload when substitution is on (and one exists)
  const subOn = useSettings((s) => track.playability !== "ok" && s.prefs.substitute && !s.prefs.noSubstitute.includes(track.id));
  const sub = useSubs((s) => (track.playability === "ok" ? undefined : s.byTrack[track.id]));
  const alt = subOn && sub?.state === "found" ? sub.candidates[sub.pick] : undefined;
  const unplayable = (track.playability === "blocked" || track.playability === "drm") && (!subOn || sub?.state === "none");
  const badge = track.playability === "ok" ? null : alt ? t.alt : unplayable ? t.soundcloudOnly : t[track.playability];
  const preview = track.playability === "preview";
  const hint = unplayable
    ? t.unplayable
    : alt
      ? t.altHint(alt.user.username)
      : preview && (!subOn || (sub?.state === "none" && !sub.failed))
        ? t.previewOnly
        : subOn
          ? preview
            ? t.willSubstitutePreview
            : t.willSubstitute
          : undefined;

  const onKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.target !== e.currentTarget) return;
    if (e.key === "Enter") onPlay(index);
    else if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) {
      e.preventDefault();
      const r = e.currentTarget.getBoundingClientRect();
      openMenu(r.left + 48, r.top + r.height / 2, track);
    } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const row = e.currentTarget.parentElement?.[e.key === "ArrowDown" ? "nextElementSibling" : "previousElementSibling"];
      (row?.firstElementChild as HTMLElement | null)?.focus();
    }
  };

  const playLabel = current && playing ? `${t.pause}: ${track.title}` : `${t.play}: ${track.title}`;

  return (
    <div
      role="listitem"
      tabIndex={0}
      aria-current={current || undefined}
      aria-disabled={unplayable || undefined}
      title={hint}
      onDoubleClick={() => onPlay(index)}
      onContextMenu={(e) => {
        e.preventDefault();
        openMenu(e.clientX, e.clientY, track);
      }}
      onKeyDown={onKey}
      className={`group relative grid h-full grid-cols-[2.5rem_minmax(0,1fr)_auto_2.5rem] items-center gap-2.5 rounded-md pl-2 pr-2 transition-colors focus-visible:outline-2 focus-visible:outline-[var(--accent)] focus-visible:outline-offset-[-2px] sm:grid-cols-[2.25rem_2.75rem_minmax(0,1fr)_auto_3.5rem] sm:gap-3 ${current ? "bg-[var(--s-sel)]" : "hover:bg-[var(--row-hover)]"} ${unplayable ? "opacity-45" : ""}`}
    >
      <button
        type="button"
        tabIndex={-1}
        aria-label={playLabel}
        onClick={() => onPlay(index)}
        className="hidden h-8 w-8 place-items-center rounded-md font-type text-xs text-muted hover:text-text sm:grid"
      >
        {current ? (
          <>
            <Icon name={playing ? "wave" : "play"} size={15} className={`text-[var(--accent)] group-focus-within:hidden group-hover:hidden ${playing ? "" : "opacity-80"}`} />
            <Icon name={playing ? "pause" : "play"} size={15} className="hidden text-[var(--accent)] group-focus-within:block group-hover:block" />
          </>
        ) : (
          <>
            <span className="tabular-nums group-focus-within:hidden group-hover:hidden">{index + 1}</span>
            <Icon name="play" size={15} className="hidden text-text group-focus-within:block group-hover:block" />
          </>
        )}
      </button>
      <div className="relative h-10 w-10 overflow-hidden rounded-sm bg-[var(--paper)]">
        {track.artworkUrl && <img src={artwork(track.artworkUrl, "large") ?? undefined} alt="" loading="lazy" decoding="async" className="h-full w-full object-cover" draggable={false} />}
        {current && (
          <span aria-hidden="true" className="pointer-events-none absolute inset-0 grid place-items-center bg-black/55 text-[var(--accent)] sm:hidden">
            <Icon name={playing ? "wave" : "play"} size={16} />
          </span>
        )}
        <button
          type="button"
          tabIndex={-1}
          aria-label={playLabel}
          onClick={() => onPlay(index)}
          className="absolute inset-0 grid place-items-center bg-black/55 text-white opacity-0 transition-opacity hover:bg-black/65 group-focus-within:opacity-100 group-hover:opacity-100"
        >
          <Icon name={current && playing ? "pause" : "play"} size={16} />
        </button>
      </div>
      <div className="min-w-0">
        <button
          type="button"
          onClick={() => (isMobile() ? onPlay(index) : go({ name: "track", id: track.id }))}
          className={`block max-w-full truncate rounded-sm text-left text-[0.95rem] font-medium hover:underline focus-visible:outline-2 focus-visible:outline-[var(--accent)] focus-visible:outline-offset-2 ${current ? "text-[var(--accent)]" : "text-text"}`}
        >
          {track.title}
        </button>
        <div className="flex min-w-0 items-center gap-1.5 text-sm text-muted">
          {offlineDone ? (
            <span className="inline-flex shrink-0 items-center" title={t.offlineTrackHint} aria-label={t.offlineTrackHint}>
              <OfflineBadge size={14} />
            </span>
          ) : offlineBusy ? (
            <span
              className="inline-block h-3.5 w-3.5 shrink-0 animate-pulse rounded-full border-[1.75px] border-[var(--accent)] border-t-transparent"
              title={t.offlineTrackDownloading}
              aria-label={t.offlineTrackDownloading}
            />
          ) : null}
          <button
            type="button"
            className="truncate rounded-sm hover:text-text hover:underline focus-visible:outline-2 focus-visible:outline-[var(--accent)] focus-visible:outline-offset-2"
            onClick={() => go({ name: "profile", userId: track.user.id })}
          >
            {track.artist}
          </button>
          {badge && <span className={`shrink-0 rounded-sm border border-current px-1 font-type text-[0.65rem] uppercase leading-4 ${alt ? "text-[var(--accent)]" : ""}`}>{badge}</span>}
        </div>
      </div>
      <div className="hidden items-center gap-0.5 opacity-0 transition-opacity group-focus-within:opacity-100 group-hover:opacity-100 sm:flex">
        {unplayable && (
          <button
            type="button"
            aria-label={t.openOnSoundCloud}
            title={t.openOnSoundCloud}
            className="grid h-8 w-8 place-items-center rounded-full text-muted hover:text-text focus-visible:outline-2 focus-visible:outline-[var(--accent)]"
            onClick={() => void call("shell:open", track.permalinkUrl)}
          >
            <Icon name="external" size={17} />
          </button>
        )}
        <button
          type="button"
          aria-label={t.playNext}
          title={t.playNext}
          className="grid h-8 w-8 place-items-center rounded-full text-muted hover:text-text focus-visible:outline-2 focus-visible:outline-[var(--accent)]"
          onClick={() => player.playNext(track)}
        >
          <Icon name="playNext" size={18} />
        </button>
        <button
          type="button"
          aria-label={t.addToQueue}
          title={t.addToQueue}
          className="grid h-8 w-8 place-items-center rounded-full text-muted hover:text-text focus-visible:outline-2 focus-visible:outline-[var(--accent)]"
          onClick={() => player.addToQueue(track)}
        >
          <Icon name="queue" size={18} />
        </button>
      </div>
      <div className="text-right font-type text-xs text-muted tabular-nums">{duration(track.durationMs)}</div>
      <button
        type="button"
        aria-label={track.title}
        onClick={(e) => {
          const rect = e.currentTarget.getBoundingClientRect();
          openMenu(rect.right, rect.bottom, track);
        }}
        className="grid h-9 w-9 place-items-center rounded-full text-muted active:bg-[var(--row-hover)] sm:hidden"
      >
        <Icon name="more" size={18} />
      </button>
    </div>
  );
}

export default memo(TrackRow);
