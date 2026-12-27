import { useState } from "react";
import type { Playlist } from "@shared/types";
import { PaperButton } from "@/components/ui/Buttons";
import Icon from "@/components/ui/Icon";
import { useT } from "@/i18n";
import { ask } from "@/state/dialog";
import { formatBytes, progressRatio, useOffline } from "@/state/offline";
import { useUi } from "@/state/ui";

const RING_RADIUS = 7.5;
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;
const BTN_CLASS = "!px-3";

/** Spotify-style filled accent circle with a crisp dark downward arrow for downloaded items. */
export function OfflineBadge({ size = 14, className = "" }: { size?: number; className?: string }) {
  return (
    <svg viewBox="0 0 20 20" width={size} height={size} aria-hidden="true" focusable="false" className={className}>
      <circle cx="10" cy="10" r="9" fill="var(--accent, var(--glow))" />
      <path
        d="M10 5.5v7.5M6.75 10.25 10 13.5l3.25-3.25"
        fill="none"
        stroke="var(--on-accent, #0b0b0d)"
        strokeWidth="1.9"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

/** Circular SVG progress ring with smooth stroke-dashoffset transitions and optional center stop square. */
export function OfflineProgressRing({
  ratio,
  size = 20,
  showStop = true,
  stroke = "var(--accent, var(--glow))",
  className = "",
}: {
  ratio: number;
  size?: number;
  showStop?: boolean;
  stroke?: string;
  className?: string;
}) {
  const clamped = Math.max(0, Math.min(1, ratio));
  const offset = RING_CIRCUMFERENCE * (1 - clamped);
  return (
    <svg viewBox="0 0 20 20" width={size} height={size} aria-hidden="true" focusable="false" className={className}>
      <circle cx="10" cy="10" r={RING_RADIUS} fill="none" stroke="currentColor" strokeOpacity={0.2} strokeWidth="2" />
      <circle
        cx="10"
        cy="10"
        r={RING_RADIUS}
        fill="none"
        stroke={stroke}
        strokeWidth="2"
        strokeLinecap="round"
        strokeDasharray={RING_CIRCUMFERENCE}
        strokeDashoffset={offset}
        transform="rotate(-90 10 10)"
        style={{ transition: "stroke-dashoffset 220ms ease-out" }}
      />
      {showStop && <rect x="7" y="7" width="6" height="6" rx="1" fill="currentColor" />}
    </svg>
  );
}

/**
 * Tactile Spotify-style playlist download control supporting not-downloaded, queued/downloading, downloaded,
 * and partial/failed states across Desktop and Android.
 */
export default function OfflineDownloadButton({ playlist, trackCount }: { playlist: Playlist; trackCount: number }) {
  const t = useT();
  const entry = useOffline((s) => s.byPlaylistId[playlist.id]);
  const toast = useUi((s) => s.showToast);
  const [busy, setBusy] = useState(false);

  const total = entry && entry.total > 0 ? entry.total : trackCount;
  const done = entry ? entry.completed : 0;

  const start = async () => {
    if (busy) return;
    setBusy(true);
    try {
      await useOffline.getState().downloadPlaylist(playlist.id);
      toast(t.offlineStarted);
    } catch {
      toast(t.offlineFailed);
    } finally {
      setBusy(false);
    }
  };

  const cancel = async () => {
    if (busy) return;
    setBusy(true);
    try {
      await useOffline.getState().cancelPlaylist(playlist.id);
      toast(t.offlineCancelled);
    } catch {
      toast(t.offlineFailed);
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    if (busy || !entry) return;
    const sizeText = formatBytes(entry.bytes);
    if (!(await ask(t.offlineRemoveConfirm(playlist.title, sizeText), t.offlineRemoveAction, true))) return;
    setBusy(true);
    try {
      await useOffline.getState().removePlaylist(playlist.id);
      toast(t.offlineRemoved);
    } catch {
      toast(t.offlineFailed);
    } finally {
      setBusy(false);
    }
  };

  if (entry?.status === "queued" || entry?.status === "downloading") {
    const ratio = progressRatio(done, total);
    const queued = entry.status === "queued";
    return (
      <PaperButton
        disabled={busy}
        onClick={() => void cancel()}
        title={t.cancel}
        aria-label={`${t.cancel} (${t.offlineProgress(done, total)})`}
        className={`${BTN_CLASS} !border-[rgba(var(--accent-rgb),0.45)]`}
      >
        <OfflineProgressRing ratio={queued && ratio === 0 ? 0.08 : ratio} size={16} showStop className={queued ? "animate-pulse" : ""} />
        <span className="tabular-nums">{t.offlineProgress(done, total)}</span>
      </PaperButton>
    );
  }

  if (entry?.status === "downloaded") {
    const sizeText = formatBytes(entry.bytes);
    return (
      <PaperButton
        aria-pressed={true}
        disabled={busy}
        onClick={() => void remove()}
        title={entry.bytes > 0 ? sizeText : t.offlineDownloaded}
        className={`${BTN_CLASS} !border-[rgba(var(--accent-rgb),0.5)] !bg-[rgba(var(--accent-rgb),0.14)] hover:!bg-[rgba(var(--accent-rgb),0.22)]`}
      >
        <OfflineBadge size={16} />
        <span>{t.offlineDownloaded}</span>
      </PaperButton>
    );
  }

  if (entry?.status === "partial" || entry?.status === "failed") {
    const ratio = progressRatio(done, total);
    return (
      <div className="inline-flex items-center gap-1.5">
        <PaperButton
          disabled={busy}
          onClick={() => void start()}
          title={t.offlineRetryHint}
          className={`${BTN_CLASS} !border-amber-400/45 !text-amber-200 hover:!bg-amber-400/10`}
        >
          <OfflineProgressRing ratio={ratio} size={16} showStop={false} stroke="currentColor" />
          <span className="tabular-nums">{t.offlinePartial(done, total)}</span>
        </PaperButton>
        <PaperButton
          disabled={busy}
          onClick={() => void remove()}
          aria-label={t.offlineRemoveAction}
          title={t.offlineRemoveAction}
          className="!px-2"
        >
          <Icon name="close" size={14} />
        </PaperButton>
      </div>
    );
  }

  return (
    <PaperButton disabled={busy || trackCount === 0} onClick={() => void start()} className={BTN_CLASS}>
      <Icon name="downloadCircle" size={16} />
      <span>{t.offlineDownload}</span>
    </PaperButton>
  );
}
