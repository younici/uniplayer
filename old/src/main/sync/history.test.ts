import assert from "node:assert/strict";
import { test } from "node:test";
import { emptyDoc, historyChanges, historyFrom } from "./docs.ts";
import { mergeDocs, Clock } from "./merge.ts";

const clockOf = (by: string, start: number) => {
  const c = new Clock(start);
  return () => ({ at: c.now(), by });
};

const sampleTrack = (id: number, title = "Song") => ({
  id,
  title,
  artist: "Artist",
  user: { id: 123, username: "Artist", permalinkUrl: "" },
  durationMs: 200000,
  artworkUrl: null,
  waveformUrl: null,
  permalinkUrl: "https://soundcloud.com/artist/song",
  playability: "ok" as const,
});

const samplePlaylist = (id: string, title = "Playlist") => ({
  id,
  title,
  artworkUrl: null,
  userName: "User",
  trackCount: 10,
  isAlbum: false,
  permalinkUrl: "https://soundcloud.com/user/sets/playlist",
  at: Date.now(),
});

test("historyChanges + historyFrom roundtrip for tracks, playlists, and stations", () => {
  const a = clockOf("aaaaaa", 0);
  const track = sampleTrack(1001, "Hello");
  const playlist = samplePlaylist("pl-1", "Favorites");
  const stationSeed = sampleTrack(2002, "Seed Track");

  const history = {
    tracks: [{ track, at: 10000 }],
    playlists: [{ ...playlist, at: 20000 }],
    stations: [{ seed: stationSeed, at: 30000 }],
  };

  const doc = mergeDocs(emptyDoc("history", "history"), historyChanges(history, null, a, true));
  const restored = historyFrom(doc);

  assert.equal(restored.tracks.length, 1);
  assert.equal(restored.tracks[0]!.track.id, 1001);
  assert.equal(restored.tracks[0]!.track.title, "Hello");
  assert.equal(restored.tracks[0]!.at, 10000);

  assert.equal(restored.playlists.length, 1);
  assert.equal(restored.playlists[0]!.id, "pl-1");
  assert.equal(restored.playlists[0]!.title, "Favorites");
  assert.equal(restored.playlists[0]!.at, 20000);

  assert.equal(restored.stations.length, 1);
  assert.equal(restored.stations[0]!.seed.id, 2002);
  assert.equal(restored.stations[0]!.at, 30000);
});

test("filtering out local tracks (id >= 9_000_000_000_000_000)", () => {
  const a = clockOf("aaaaaa", 0);
  const normalTrack = sampleTrack(500, "Normal");
  const localTrack = sampleTrack(9_000_000_000_000_001, "Local");

  const history = {
    tracks: [{ track: normalTrack, at: 1000 }, { track: localTrack, at: 2000 }],
    playlists: [],
    stations: [{ seed: localTrack, at: 3000 }],
  };

  const doc = mergeDocs(emptyDoc("history", "history"), historyChanges(history, null, a, true));
  const restored = historyFrom(doc);

  assert.equal(restored.tracks.length, 1);
  assert.equal(restored.tracks[0]!.track.id, 500);
  assert.equal(restored.stations.length, 0);
});

test("two-device mergeDocs combining tracks/playlists/stations with re-played track moving to top", () => {
  const a = clockOf("aaaaaa", 0);
  const b = clockOf("bbbbbb", 0);

  const t1 = sampleTrack(1, "One");
  const t2 = sampleTrack(2, "Two");

  // Device A plays t1 at 1000, t2 at 2000
  const docA = mergeDocs(emptyDoc("history", "history"), historyChanges({ tracks: [{ track: t1, at: 1000 }, { track: t2, at: 2000 }], playlists: [], stations: [] }, null, a, true));

  // Device B plays t1 again at 5000 (newer playedAt / played later)
  const shadowB = docA;
  const historyB = {
    tracks: [{ track: t1, at: 5000 }, { track: t2, at: 2000 }],
    playlists: [],
    stations: [],
  };
  const changesB = historyChanges(historyB, shadowB, b, false);
  const merged = mergeDocs(docA, changesB);
  const restored = historyFrom(merged);

  assert.equal(restored.tracks.length, 2);
  // t1 was replayed at 5000, so it should be first (newest first)
  assert.equal(restored.tracks[0]!.track.id, 1);
  assert.equal(restored.tracks[0]!.at, 5000);
  assert.equal(restored.tracks[1]!.track.id, 2);
});

test("clear / tombstone removal propagating across devices", () => {
  const a = clockOf("aaaaaa", 0);
  const b = clockOf("bbbbbb", 0);

  const t1 = sampleTrack(1, "One");
  const docA = mergeDocs(emptyDoc("history", "history"), historyChanges({ tracks: [{ track: t1, at: 1000 }], playlists: [], stations: [] }, null, a, true));
  assert.equal(historyFrom(docA).tracks.length, 1);

  // Device B clears tracks (empty tracks list against shadow docA)
  const changesB = historyChanges({ tracks: [], playlists: [], stations: [] }, docA, b, false);
  const merged = mergeDocs(docA, changesB);
  const restored = historyFrom(merged);

  assert.equal(restored.tracks.length, 0);
});
