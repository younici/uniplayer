import type { ReactNode } from "react";
import { errorText, useT } from "@/i18n";
import { errorCode } from "@/lib/sky";
import { PaperButton } from "./Buttons";
import Icon from "./Icon";

/** A readable error and a retry button; SoundCloud being down or changing its API never crashes a screen. */
export function ErrorState({ error, onRetry, compact = false }: { error: unknown; onRetry: () => void; compact?: boolean }) {
  const t = useT();
  const text = errorText(t, errorCode(error));
  return (
    <div role="alert" className={`flex flex-col items-center gap-3 text-center ${compact ? "py-4" : "py-16"}`}>
      <p className="max-w-md text-sm text-text">
        <span className="mr-1.5 text-blood" aria-hidden="true">
          <Icon name="close" size={14} className="inline -translate-y-px" />
        </span>
        {text}
      </p>
      <PaperButton onClick={onRetry}>{t.retry}</PaperButton>
    </div>
  );
}

/** Empty screens and sign-in prompts: a quiet Studio disc icon, short caption, and optional starter action. */
export function EmptyState({ caption, action, children }: { caption: string; action?: ReactNode; children?: ReactNode }) {
  return (
    <div className="flex flex-col items-center gap-4 py-12 text-center">
      <Icon name="disc" size={28} className="text-[var(--s-dim)] opacity-60" />
      <p className="text-sm text-muted">{caption}</p>
      {action}
      {children}
    </div>
  );
}

export function Loading() {
  const t = useT();
  return <p className="py-10 text-center text-sm text-muted">{t.loadingMore}</p>;
}

const TITLE_WIDTHS = ["56%", "72%", "44%", "64%", "52%", "68%"];
const ARTIST_WIDTHS = ["34%", "42%", "28%", "38%", "30%", "40%"];

/** Studio skeleton rows for loading track lists. */
export function TrackListSkeleton({ rows = 8 }: { rows?: number }) {
  return (
    <div aria-busy="true" aria-label="Loading" className="flex flex-col gap-1">
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="flex h-12 items-center gap-3 rounded-md px-2">
          <div className="np-skel h-9 w-9 shrink-0 rounded" />
          <div className="flex min-w-0 flex-1 flex-col gap-1.5">
            <div className="np-skel h-3 rounded" style={{ width: TITLE_WIDTHS[i % TITLE_WIDTHS.length] }} />
            <div className="np-skel h-2.5 rounded" style={{ width: ARTIST_WIDTHS[i % ARTIST_WIDTHS.length] }} />
          </div>
          <div className="np-skel h-2.5 w-9 shrink-0 rounded" />
        </div>
      ))}
    </div>
  );
}

/** Studio skeleton grid for loading album, playlist, or profile cards. */
export function CardGridSkeleton({ count = 6 }: { count?: number }) {
  return (
    <div aria-busy="true" aria-label="Loading" className="grid grid-cols-[repeat(auto-fill,minmax(164px,1fr))] gap-4">
      {Array.from({ length: count }, (_, i) => (
        <div key={i} className="flex flex-col gap-2.5">
          <div className="np-skel aspect-square w-full rounded-lg" />
          <div className="np-skel h-3 rounded" style={{ width: TITLE_WIDTHS[i % TITLE_WIDTHS.length] }} />
          <div className="np-skel h-2.5 rounded" style={{ width: ARTIST_WIDTHS[i % ARTIST_WIDTHS.length] }} />
        </div>
      ))}
    </div>
  );
}
