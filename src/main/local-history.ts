import { join } from "node:path";
import { app } from "electron";
import { isLocalTrack, type HistoryPlaylistEntry, type HistoryStationEntry, type HistoryTrackEntry, type ListeningHistory, type Track } from "@shared/types";
import { JsonFile } from "./store/json-file";

const MAX_TRACKS = 300;
const MAX_PLAYLISTS = 100;
const MAX_STATIONS = 100;

let file: JsonFile<ListeningHistory> | null = null;
const store = () => (file ??= new JsonFile<ListeningHistory>(join(app.getPath("userData"), "local-history.json"), { tracks: [], playlists: [], stations: [] }, 500));

export const flushLocalHistory = () => file?.flush();

export const historyData = (): ListeningHistory => {
  const h = store().get();
  return {
    tracks: (h.tracks ?? []).map((t) => ({ track: { ...t.track }, at: Number(t.at) || Date.now() })),
    playlists: (h.playlists ?? []).map((p) => ({ ...p })),
    stations: (h.stations ?? []).map((s) => ({ seed: { ...s.seed }, at: Number(s.at) || Date.now() })),
  };
};

let onChange: (() => void) | null = null;
export const onHistoryChange = (fn: () => void) => (onChange = fn);

export function recordTrackHistory(track: Track, at = Date.now()) {
  if (!track || !Number.isSafeInteger(track.id)) return;
  const have = store().get();
  const tracks = [{ track, at }, ...have.tracks.filter((t) => t.track.id !== track.id)].slice(0, MAX_TRACKS);
  store().patch({ ...have, tracks });
  onChange?.();
}

export function recordPlaylistHistory(playlist: Omit<HistoryPlaylistEntry, "at">, at = Date.now()) {
  if (!playlist || typeof playlist.id !== "string") return;
  const have = store().get();
  const entry: HistoryPlaylistEntry = { ...playlist, at };
  const playlists = [entry, ...have.playlists.filter((p) => p.id !== playlist.id)].slice(0, MAX_PLAYLISTS);
  store().patch({ ...have, playlists });
  onChange?.();
}

export function recordStationHistory(seed: Track, at = Date.now()) {
  if (!seed || !Number.isSafeInteger(seed.id)) return;
  const have = store().get();
  const stations = [{ seed, at }, ...have.stations.filter((s) => s.seed.id !== seed.id)].slice(0, MAX_STATIONS);
  store().patch({ ...have, stations });
  onChange?.();
}

export function clearHistory(kind: "all" | "tracks" | "playlists" | "stations" = "all") {
  const have = store().get();
  const next: ListeningHistory = {
    tracks: kind === "all" || kind === "tracks" ? [] : have.tracks,
    playlists: kind === "all" || kind === "playlists" ? [] : have.playlists,
    stations: kind === "all" || kind === "stations" ? [] : have.stations,
  };
  store().patch(next);
  onChange?.();
}

function mergeTrackMeta(incoming: Track, existing: Track | undefined): Track {
  if (!existing) return incoming;
  return {
    ...incoming,
    waveformUrl: incoming.waveformUrl ?? existing.waveformUrl,
    user: {
      id: incoming.user?.id || existing.user?.id || 0,
      username: existing.user?.username || incoming.user?.username || "",
      permalinkUrl: existing.user?.permalinkUrl || incoming.user?.permalinkUrl || "",
    },
  };
}

export function applyHistory(next: ListeningHistory) {
  const have = store().get();
  const prevTracksById = new Map(have.tracks.map((t) => [t.track.id, t.track]));
  const localTracks = have.tracks.filter((t) => isLocalTrack(t.track.id));
  const remoteTracks = (next.tracks ?? []).filter((t) => !isLocalTrack(t.track.id));
  const mergedTracks: HistoryTrackEntry[] = [...localTracks];
  const remoteIds = new Set(mergedTracks.map((t) => t.track.id));
  for (const t of remoteTracks) {
    if (!remoteIds.has(t.track.id)) {
      mergedTracks.push({ track: mergeTrackMeta(t.track, prevTracksById.get(t.track.id)), at: t.at });
      remoteIds.add(t.track.id);
    }
  }
  mergedTracks.sort((a, b) => b.at - a.at);

  const prevStationsById = new Map(have.stations.map((s) => [s.seed.id, s.seed]));
  const localStations = have.stations.filter((s) => isLocalTrack(s.seed.id));
  const remoteStations = (next.stations ?? []).filter((s) => !isLocalTrack(s.seed.id));
  const mergedStations: HistoryStationEntry[] = [...localStations];
  const remoteStationIds = new Set(mergedStations.map((s) => s.seed.id));
  for (const s of remoteStations) {
    if (!remoteStationIds.has(s.seed.id)) {
      mergedStations.push({ seed: mergeTrackMeta(s.seed, prevStationsById.get(s.seed.id)), at: s.at });
      remoteStationIds.add(s.seed.id);
    }
  }
  mergedStations.sort((a, b) => b.at - a.at);

  const playlists = [...(next.playlists ?? [])].sort((a, b) => b.at - a.at);

  store().patch({
    tracks: mergedTracks.slice(0, MAX_TRACKS),
    playlists: playlists.slice(0, MAX_PLAYLISTS),
    stations: mergedStations.slice(0, MAX_STATIONS),
  });
}

export function seedHistoryFromLegacy(tracks: Track[]) {
  const have = store().get();
  if (have.tracks.length === 0 && tracks.length > 0) {
    const baseAt = Date.now();
    const seededTracks: HistoryTrackEntry[] = tracks.map((track, i) => ({
      track,
      at: baseAt - i * 1000,
    })).slice(0, MAX_TRACKS);
    store().patch({ ...have, tracks: seededTracks });
  }
}
