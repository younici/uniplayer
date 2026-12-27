import type { OfflineOverview, OfflinePlaylistStatus, Playlist } from "@shared/types";

export type PlaylistFilter = "all" | "mine" | "liked" | "albums" | "downloaded";

export interface OfflineSnapshot {
  ready: boolean;
  playlists: OfflinePlaylistStatus[];
  byPlaylistId: Record<string, OfflinePlaylistStatus>;
  trackIds: Set<number>;
  activeTrackIds: Set<number>;
  totalBytes: number;
  trackCount: number;
}

/** Converts a wire `OfflineOverview` payload into indexed Zustand state with O(1) lookup sets. */
export function applyOverview(overview: OfflineOverview): OfflineSnapshot {
  const byPlaylistId: Record<string, OfflinePlaylistStatus> = {};
  for (const entry of overview.playlists) {
    byPlaylistId[entry.playlistId] = entry;
  }
  return {
    ready: true,
    playlists: overview.playlists,
    byPlaylistId,
    trackIds: new Set(overview.trackIds),
    activeTrackIds: new Set(overview.activeTrackIds),
    totalBytes: overview.totalBytes,
    trackCount: overview.trackCount,
  };
}

/** Formats byte counts into compact human-readable storage sizes (`0 B`, `840 KB`, `42.8 MB`, `1.24 GB`). */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${Math.round(kb)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  const gb = mb / 1024;
  return `${gb.toFixed(2)} GB`;
}

/** Clamped download completion ratio in `[0, 1]` for circular SVG progress rings. */
export function progressRatio(completed: number, total: number): number {
  if (!Number.isFinite(total) || total <= 0 || !Number.isFinite(completed) || completed <= 0) return 0;
  return Math.min(1, completed / total);
}

/** Merges remote/local library playlists with offline-cached playlists, deduplicated by playlist id. */
export function mergePlaylistsWithOffline(remote: Playlist[], offline: OfflinePlaylistStatus[]): Playlist[] {
  if (!offline.length) return remote;
  const seen = new Set<string>();
  const merged: Playlist[] = [];
  for (const p of remote) {
    if (seen.has(p.id)) continue;
    seen.add(p.id);
    merged.push(p);
  }
  for (const entry of offline) {
    const p = entry.playlist;
    if (seen.has(p.id)) continue;
    seen.add(p.id);
    merged.push(p);
  }
  return merged;
}

/** Filters a merged playlist array by library tab, including the `downloaded` tab. */
export function filterPlaylists(
  playlists: Playlist[],
  filter: PlaylistFilter,
  byPlaylistId: Record<string, OfflinePlaylistStatus>,
): Playlist[] {
  switch (filter) {
    case "all":
      return playlists;
    case "mine":
      return playlists.filter((p) => p.relation === "own");
    case "liked":
      return playlists.filter((p) => p.relation === "liked");
    case "albums":
      return playlists.filter((p) => p.isAlbum);
    case "downloaded":
      return playlists.filter((p) => byPlaylistId[p.id]?.status === "downloaded");
  }
}
