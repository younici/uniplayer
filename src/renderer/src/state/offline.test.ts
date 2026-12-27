import assert from "node:assert/strict";
import { test } from "node:test";
import type { OfflineOverview, OfflinePlaylistStatus, Playlist } from "../../../shared/types.ts";
import {
  applyOverview,
  filterPlaylists,
  formatBytes,
  mergePlaylistsWithOffline,
  progressRatio,
} from "./offline-helpers.ts";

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
