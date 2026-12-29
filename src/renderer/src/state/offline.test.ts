import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { test } from "node:test";
import type { OfflineOverview, OfflinePlaylistStatus, Playlist } from "../../../shared/types.ts";
import {
  applyOverview,
  filterPlaylists,
  formatBytes,
  mergePlaylistsWithOffline,
  progressRatio,
} from "./offline-helpers.ts";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "@shared/types") {
      return nextResolve("../../../shared/types.ts", context);
    }
    if (specifier === "./offline-helpers") {
      return nextResolve("./offline-helpers.ts", context);
    }
    if (specifier === "@/lib/sky") {
      return {
        shortCircuit: true,
        url: "data:text/javascript,export const call = async () => null; export const localAssetUrl = (p) => p; export const on = () => () => {};",
      };
    }
    return nextResolve(specifier, context);
  },
});

const { createCoverSyncController } = await import("./offline.ts");

function makePlaylist(id: string, overrides: Partial<Playlist> = {}): Playlist {
  return {
    id,
    title: `Playlist ${id}`,
    user: { id: 1, username: "Artist", permalinkUrl: `https://soundcloud.com/u/sets/${id}` },
    artworkUrl: null,
    trackCount: 10,
    durationMs: 1_800_000,
    permalinkUrl: `https://soundcloud.com/u/sets/${id}`,
    isAlbum: false,
    relation: "own",
    releaseDate: null,
    genre: null,
    ...overrides,
  };
}

function makeStatus(id: string, status: OfflinePlaylistStatus["status"], overrides: Partial<OfflinePlaylistStatus> = {}): OfflinePlaylistStatus {
  return {
    playlistId: id,
    playlist: makePlaylist(id),
    status,
    completed: status === "downloaded" ? 10 : 3,
    total: 10,
    failed: status === "failed" ? 2 : 0,
    bytes: 42_800_000,
    downloadedAt: 1_700_000_000,
    activeTrackId: status === "downloading" ? 101 : null,
    ...overrides,
  };
}

test("formatBytes formats zero, bytes, KB, MB, and GB cleanly", () => {
  assert.equal(formatBytes(0), "0 B");
  assert.equal(formatBytes(-50), "0 B");
  assert.equal(formatBytes(Number.NaN), "0 B");
  assert.equal(formatBytes(512), "512 B");
  assert.equal(formatBytes(840 * 1024), "840 KB");
  assert.equal(formatBytes(42.8 * 1024 * 1024), "42.8 MB");
  assert.equal(formatBytes(1.24 * 1024 * 1024 * 1024), "1.24 GB");
});

test("progressRatio clamps safely between 0 and 1", () => {
  assert.equal(progressRatio(0, 0), 0);
  assert.equal(progressRatio(3, 0), 0);
  assert.equal(progressRatio(-2, 10), 0);
  assert.equal(progressRatio(3, 24), 0.125);
  assert.equal(progressRatio(30, 24), 1);
  assert.equal(progressRatio(Number.NaN, 10), 0);
});

test("applyOverview indexes playlists and builds O(1) track id sets", () => {
  const s1 = makeStatus("p1", "downloaded");
  const s2 = makeStatus("p2", "downloading");
  const overview: OfflineOverview = {
    playlists: [s1, s2],
    trackIds: [11, 22, 33],
    activeTrackIds: [101],
    totalBytes: 42_800_000,
    trackCount: 3,
  };

  const snap = applyOverview(overview);
  assert.equal(snap.ready, true);
  assert.equal(snap.playlists.length, 2);
  assert.equal(snap.byPlaylistId.p1?.status, "downloaded");
  assert.equal(snap.byPlaylistId.p2?.status, "downloading");
  assert.equal(snap.trackIds.has(22), true);
  assert.equal(snap.trackIds.has(999), false);
  assert.equal(snap.activeTrackIds.has(101), true);
  assert.equal(snap.totalBytes, 42_800_000);
  assert.equal(snap.trackCount, 3);
});

test("mergePlaylistsWithOffline deduplicates by id and keeps offline entries available without remote", () => {
  const remote = [
    makePlaylist("p1", { relation: "own", title: "Remote P1" }),
    makePlaylist("p2", { relation: "liked", isAlbum: true }),
  ];
  const offline = [
    makeStatus("p1", "downloaded", { playlist: makePlaylist("p1", { title: "Offline P1" }) }),
    makeStatus("p3", "downloaded", { playlist: makePlaylist("p3", { relation: "liked" }) }),
  ];

  const merged = mergePlaylistsWithOffline(remote, offline);
  assert.deepEqual(
    merged.map((p) => p.id),
    ["p1", "p2", "p3"],
  );
  assert.equal(merged[0]?.title, "Remote P1");

  const offlineOnly = mergePlaylistsWithOffline([], offline);
  assert.deepEqual(
    offlineOnly.map((p) => p.id),
    ["p1", "p3"],
  );
});

test("filterPlaylists filters mine, liked, albums, and downloaded playlists accurately", () => {
  const p1 = makePlaylist("p1", { relation: "own", isAlbum: false });
  const p2 = makePlaylist("p2", { relation: "liked", isAlbum: true });
  const p3 = makePlaylist("p3", { relation: "liked", isAlbum: false });
  const all = [p1, p2, p3];
  const byPlaylistId: Record<string, OfflinePlaylistStatus> = {
    p1: makeStatus("p1", "downloaded", { playlist: p1 }),
    p2: makeStatus("p2", "partial", { playlist: p2 }),
  };

  assert.deepEqual(filterPlaylists(all, "all", byPlaylistId).map((p) => p.id), ["p1", "p2", "p3"]);
  assert.deepEqual(filterPlaylists(all, "mine", byPlaylistId).map((p) => p.id), ["p1"]);
  assert.deepEqual(filterPlaylists(all, "liked", byPlaylistId).map((p) => p.id), ["p2", "p3"]);
  assert.deepEqual(filterPlaylists(all, "albums", byPlaylistId).map((p) => p.id), ["p2"]);
  assert.deepEqual(filterPlaylists(all, "downloaded", byPlaylistId).map((p) => p.id), ["p1"]);
});

test("createCoverSyncController chains repair when online and resumes pending covers after reconnect", async () => {
  let online = false;
  const calls: boolean[] = [];
  const applied: Array<Record<string, string | null>> = [];

  const controller = createCoverSyncController({
    isOnline: () => online,
    fetchCovers: async (repair) => {
      calls.push(repair);
      if (!repair) {
        return {
          "https://i1.sndcdn.com/a-large.jpg": null,
          "https://i1.sndcdn.com/b-large.jpg": "/covers/b.jpg",
        };
      }
      return {
        "https://i1.sndcdn.com/a-large.jpg": "/covers/a.jpg",
        "https://i1.sndcdn.com/b-large.jpg": "/covers/b.jpg",
      };
    },
    applyCovers: (covers) => {
      applied.push(covers);
      return Object.values(covers).some((value) => value === null);
    },
  });

  // Boot offline: checks disk once, keeps pendingRepair = true, does not call repair.
  await controller.sync(false);
  assert.deepEqual(calls, [false]);
  assert.equal(controller.hasPendingRepair(), true);
  assert.equal(applied.length, 1);

  // Calling resumeIfPending while still offline does not trigger a repair pass.
  await controller.resumeIfPending();
  assert.deepEqual(calls, [false]);

  // Network returns: resumeIfPending repairs missing covers and clears pending state.
  online = true;
  await controller.resumeIfPending();
  assert.deepEqual(calls, [false, true]);
  assert.equal(controller.hasPendingRepair(), false);
  assert.equal(applied[1]?.["https://i1.sndcdn.com/a-large.jpg"], "/covers/a.jpg");
});

test("createCoverSyncController preserves in-flight repair result when concurrent sync arrives", async () => {
  const calls: boolean[] = [];
  const applied: Array<Record<string, string | null>> = [];
  let releaseRepair!: () => void;
  const repairGate = new Promise<void>((resolve) => {
    releaseRepair = resolve;
  });

  let repairDone = false;
  const controller = createCoverSyncController({
    isOnline: () => true,
    fetchCovers: async (repair) => {
      calls.push(repair);
      if (!repair) {
        return {
          "https://i1.sndcdn.com/1-large.jpg": repairDone ? "/covers/1.jpg" : null,
          "https://i1.sndcdn.com/2-large.jpg": "/covers/2.jpg",
        };
      }
      await repairGate;
      repairDone = true;
      return {
        "https://i1.sndcdn.com/1-large.jpg": "/covers/1.jpg",
        "https://i1.sndcdn.com/2-large.jpg": "/covers/2.jpg",
      };
    },
    applyCovers: (covers) => {
      applied.push(covers);
      return Object.values(covers).some((value) => value === null);
    },
  });

  const firstSync = controller.sync(false);
  // Let the initial check finish and enter the in-flight repair pass.
  await Promise.resolve();
  await Promise.resolve();
  assert.deepEqual(calls, [false, true]);

  // Simulate an offline:changed or online event firing while repair is in flight.
  const concurrentSync = controller.sync(false);
  releaseRepair();
  await Promise.all([firstSync, concurrentSync]);

  // The in-flight repair result was applied (not discarded), followed by the queued check.
  assert.equal(applied[1]?.["https://i1.sndcdn.com/1-large.jpg"], "/covers/1.jpg");
  assert.deepEqual(calls, [false, true, false]);
  assert.equal(controller.hasPendingRepair(), false);
});

test("createCoverSyncController stops after a partial repair failure and retries on later resume", async () => {
  const calls: boolean[] = [];
  let repairAttempt = 0;

  const controller = createCoverSyncController({
    isOnline: () => true,
    fetchCovers: async (repair) => {
      calls.push(repair);
      if (!repair) {
        return { "https://i1.sndcdn.com/x-large.jpg": null };
      }
      repairAttempt += 1;
      return {
        "https://i1.sndcdn.com/x-large.jpg": repairAttempt >= 2 ? "/covers/x.jpg" : null,
      };
    },
    applyCovers: (covers) => Object.values(covers).some((value) => value === null),
  });

  await controller.sync(false);
  assert.deepEqual(calls, [false, true]);
  assert.equal(controller.hasPendingRepair(), true);

  await controller.resumeIfPending();
  assert.deepEqual(calls, [false, true, true]);
  assert.equal(controller.hasPendingRepair(), false);
});
