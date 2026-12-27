import { memo, useState } from "react";
import type { Playlist } from "@shared/types";
import { useT } from "@/i18n";
import { useNav } from "@/state/nav";
import { progressRatio, useOffline } from "@/state/offline";
import { OfflineBadge, OfflineProgressRing } from "./OfflineDownloadButton";
import PlaylistCover from "./PlaylistCover";

const TILTS = [-1.6, 1.2, -0.8, 1.8, -1.2, 0.6];

/**
 * Paper card with a thick uneven outline, a slight alternating tilt and tape on some corners (site: Work cards).
 * Hovering plays a short grainy glitch on the frame; the cover itself stays clean.
 */
function PlaylistCard({ playlist, index }: { playlist: Playlist; index: number }) {
  const t = useT();
  const go = useNav((s) => s.go);
  const offline = useOffline((s) => s.byPlaylistId[playlist.id]);
  const [glitch, setGlitch] = useState(0);
  const tape = index % 3 === 0 ? "tape" : index % 5 === 2 ? "tape tape-right" : "";
  const active = offline?.status === "downloading" || offline?.status === "queued";
  const total = offline && offline.total > 0 ? offline.total : playlist.trackCount;

  return (
    <button
      type="button"
      onClick={() => go({ name: "playlist", id: playlist.id })}
      onMouseEnter={() => setGlitch((g) => g + 1)}
      className={`paper-fill relative flex flex-col gap-2 rounded-md p-2.5 pb-3 text-left transition-transform duration-200 hover:-translate-y-0.5 hover:rotate-0 ${tape}`}
      style={{ rotate: `${TILTS[index % TILTS.length]}deg` }}
    >
      <div key={glitch} className={`card-frame ${glitch ? "rgb-glitch" : ""}`} aria-hidden="true" />
      <div className="relative aspect-square w-full overflow-hidden rounded-sm bg-[var(--sky)]">
        <PlaylistCover playlist={playlist} size="t300x300" />
        {offline?.status === "downloaded" && (
          <span
            className="pointer-events-none absolute bottom-1.5 right-1.5 inline-flex rounded-full ring-2 ring-black/60"
            title={t.offlineDownloaded}
            aria-label={t.offlineDownloaded}
          >
            <OfflineBadge size={20} />
          </span>
        )}
        {active && offline && (
          <span
            className="pointer-events-none absolute bottom-1.5 right-1.5 inline-flex items-center gap-1 rounded-full border border-white/15 bg-black/80 px-1.5 py-0.5 text-[10.5px] font-semibold text-white tabular-nums"
            title={t.offlineProgress(offline.completed, total)}
          >
            <OfflineProgressRing
              ratio={offline.status === "queued" && offline.completed === 0 ? 0.08 : progressRatio(offline.completed, total)}
              size={13}
              showStop={false}
            />
            <span>{offline.completed}/{total}</span>
          </span>
        )}
      </div>
      <div className="min-w-0 px-0.5">
        <div className="line-clamp-2 text-[0.95rem] font-medium leading-snug text-text">{playlist.title}</div>
        <div className="mt-1 truncate font-type text-xs text-muted">
          {playlist.isAlbum ? `${t.album} · ` : ""}
          {playlist.user.username} · {t.tracks(playlist.trackCount)}
        </div>
      </div>
    </button>
  );
}

export default memo(PlaylistCard);
