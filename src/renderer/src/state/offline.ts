import { create } from "zustand";
import type { OfflineOverview, OfflinePlaylistStatus } from "@shared/types";
import { call, on } from "@/lib/sky";
import { applyOverview } from "./offline-helpers";

export { applyOverview, filterPlaylists, formatBytes, mergePlaylistsWithOffline, progressRatio } from "./offline-helpers";
export type { OfflineSnapshot, PlaylistFilter } from "./offline-helpers";

export interface OfflineStore {
  ready: boolean;
  playlists: OfflinePlaylistStatus[];
  byPlaylistId: Record<string, OfflinePlaylistStatus>;
  trackIds: Set<number>;
  activeTrackIds: Set<number>;
  totalBytes: number;
  trackCount: number;
  downloadPlaylist: (playlistId: string) => Promise<OfflineOverview>;
  cancelPlaylist: (playlistId: string) => Promise<OfflineOverview>;
  removePlaylist: (playlistId: string) => Promise<OfflineOverview>;
  clearAll: () => Promise<OfflineOverview>;
  refresh: () => Promise<void>;
}

/** Reactive cache of downloaded and in-progress offline playlists and tracks. */
export const useOffline = create<OfflineStore>((set) => {
  const apply = (overview: OfflineOverview) => {
    set(applyOverview(overview));
    return overview;
  };
  return {
    ready: false,
    playlists: [],
    byPlaylistId: {},
    trackIds: new Set(),
    activeTrackIds: new Set(),
    totalBytes: 0,
    trackCount: 0,
    downloadPlaylist: async (playlistId) => apply(await call("offline:downloadPlaylist", playlistId)),
    cancelPlaylist: async (playlistId) => apply(await call("offline:cancelPlaylist", playlistId)),
    removePlaylist: async (playlistId) => apply(await call("offline:removePlaylist", playlistId)),
    clearAll: async () => apply(await call("offline:clearAll")),
    refresh: async () => {
      try {
        apply(await call("offline:list"));
      } catch {
        /* offline IPC may be unavailable in pure-web dev previews */
      }
    },
  };
});

let initialized = false;

/** Hydrates offline download state once on boot and subscribes to live backend updates. */
export function initOffline() {
  if (initialized) return;
  initialized = true;
  on("offline:changed", (overview) => {
    useOffline.setState(applyOverview(overview));
  });
  void useOffline.getState().refresh();
}
