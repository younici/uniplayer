import { create } from "zustand";
import { artwork, setOfflineArtwork, type OfflineOverview, type OfflinePlaylistStatus } from "@shared/types";
import { call, localAssetUrl, on } from "@/lib/sky";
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
let coverRevision = 0;
let repairing = false;

async function refreshCovers(repair = false): Promise<void> {
  const revision = ++coverRevision;
  const covers = await call("offline:covers", repair).catch(() => null);
  if (!covers || revision !== coverRevision) return;
  const entries = new Map<string, string>();
  let missing = false;
  for (const [original, path] of Object.entries(covers)) {
    if (!path) {
      missing = true;
      continue;
    }
    const asset = localAssetUrl(path);
    if (asset) entries.set(original, asset);
  }
  setOfflineArtwork(entries);
  // Visible rows may have tried to load before the offline index arrived.
  for (const img of document.querySelectorAll<HTMLImageElement>("img[data-missing-cover]")) {
    const local = artwork(img.src, "large");
    if (local && local !== img.src) {
      delete img.dataset.missingCover;
      img.src = local;
    }
  }
  if (!repair && missing && navigator.onLine && !repairing) {
    repairing = true;
    void refreshCovers(true).finally(() => { repairing = false; });
  }
}

// Some covers have only the original 100 px variant in the WebView HTTP cache.
function retryCover(event: Event) {
  const img = event.target;
  if (!(img instanceof HTMLImageElement) || !/^https:\/\/[\w.-]+\.sndcdn\.com\//i.test(img.src)) return;
  const fallback = artwork(img.src, "large");
  if (fallback && fallback !== img.src) img.src = fallback;
  else img.dataset.missingCover = "";
}

/** Hydrates offline download state once on boot and subscribes to live backend updates. */
export function initOffline() {
  if (initialized) return;
  initialized = true;
  document.addEventListener("error", retryCover, true);
  window.addEventListener("online", () => void refreshCovers());
  useOffline.subscribe((state, previous) => {
    // Never scan the whole library for each progress tick.
    if (state.activeTrackIds.size || state.playlists.some((p) => p.status === "downloading" || p.status === "queued")) return;
    if (!previous.ready || state.trackCount !== previous.trackCount || previous.activeTrackIds.size ||
        previous.playlists.some((p) => p.status === "downloading" || p.status === "queued")) {
      void refreshCovers();
    }
  });
  on("offline:changed", (overview) => {
    useOffline.setState(applyOverview(overview));
  });
  void useOffline.getState().refresh();
}
