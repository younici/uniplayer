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

export interface CoverSyncDeps {
  fetchCovers: (repair: boolean) => Promise<Record<string, string | null> | null>;
  isOnline: () => boolean;
  applyCovers: (covers: Record<string, string | null>) => boolean;
}

export interface CoverSyncController {
  sync: (forceRepair?: boolean) => Promise<void>;
  resumeIfPending: () => Promise<void>;
  hasPendingRepair: () => boolean;
}

/**
 * Serializes cover cache hydration and background repair passes so concurrent `offline:changed`
 * or `online` events never discard an in-flight repair result and pending missing covers resume
 * cleanly once connectivity returns.
 */
export function createCoverSyncController(deps: CoverSyncDeps): CoverSyncController {
  let inFlight: Promise<void> | null = null;
  let pendingRepair = false;
  let queuedMode: "none" | "check" | "repair" = "none";

  async function runLoop(initialMode: "check" | "repair"): Promise<void> {
    let mode: "check" | "repair" = initialMode;
    while (true) {
      if (mode === "check") {
        const covers = await deps.fetchCovers(false).catch(() => null);
        if (covers) {
          pendingRepair = deps.applyCovers(covers);
        }
        if (pendingRepair && deps.isOnline()) {
          if (queuedMode === "check") queuedMode = "none";
          mode = "repair";
          continue;
        }
      } else if (deps.isOnline()) {
        const covers = await deps.fetchCovers(true).catch(() => null);
        if (covers) {
          pendingRepair = deps.applyCovers(covers);
        }
      } else {
        const covers = await deps.fetchCovers(false).catch(() => null);
        if (covers) {
          pendingRepair = deps.applyCovers(covers);
        }
      }

      if (queuedMode === "none") break;
      mode = queuedMode;
      queuedMode = "none";
    }
  }

  function sync(forceRepair = false): Promise<void> {
    if (inFlight) {
      if (forceRepair) {
        queuedMode = "repair";
      } else if (queuedMode === "none") {
        queuedMode = "check";
      }
      return inFlight;
    }

    const mode = forceRepair ? "repair" : "check";
    inFlight = runLoop(mode).finally(() => {
      inFlight = null;
    });
    return inFlight;
  }

  function resumeIfPending(): Promise<void> {
    if (!pendingRepair || !deps.isOnline()) {
      return inFlight ?? Promise.resolve();
    }
    return sync(true);
  }

  return {
    sync,
    resumeIfPending,
    hasPendingRepair: () => pendingRepair,
  };
}

let initialized = false;

const coverSync = createCoverSyncController({
  fetchCovers: (repair) => call("offline:covers", repair),
  isOnline: () => navigator.onLine,
  applyCovers: (covers) => {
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
    return missing;
  },
});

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
  window.addEventListener("online", () => void coverSync.sync(coverSync.hasPendingRepair()));
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") {
      void coverSync.resumeIfPending();
    }
  });
  useOffline.subscribe((state, previous) => {
    // Never scan the whole library for each progress tick.
    if (state.activeTrackIds.size || state.playlists.some((p) => p.status === "downloading" || p.status === "queued")) return;
    if (
      !previous.ready ||
      state.trackCount !== previous.trackCount ||
      state.playlists.length !== previous.playlists.length ||
      previous.activeTrackIds.size ||
      previous.playlists.some((p) => p.status === "downloading" || p.status === "queued") ||
      (coverSync.hasPendingRepair() && navigator.onLine)
    ) {
      void coverSync.sync(false);
    }
  });
  on("offline:changed", (overview) => {
    useOffline.setState(applyOverview(overview));
  });
  void useOffline.getState().refresh();
}
