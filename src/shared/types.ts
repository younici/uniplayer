/** Data shapes shared by main and renderer. Providers map whatever their API returns into these. */

export interface UserRef {
  id: number;
  username: string;
  permalinkUrl: string;
}

export interface User extends UserRef {
  permalink: string;
  avatarUrl: string | null;
  city: string | null;
  followers: number | null;
  trackCount: number | null;
  likesCount: number | null;
  playlistCount: number | null;
  /** how many people this user follows */
  followingsCount: number | null;
}

/**
 * ok — full stream; preview — only a 30 s snippet (SoundCloud Go+ track);
 * blocked — not available in this region; drm — only encrypted streams, which this player can't decode.
 */
export type Playability = "ok" | "preview" | "blocked" | "drm";

/**
 * How Autopilot picks the next tracks when a queue finishes:
 * - `similar`: balanced recommendations around what was just playing;
 * - `discovery`: prefers unliked and unfamiliar tracks;
 * - `familiar`: blends in related tracks from liked and history artists.
 */
export type AutopilotMode = "similar" | "discovery" | "familiar";

/**
 * Target loudness profile for Spotify-style volume normalization:
 * - `quiet`: -19 dBFS / LUFS, preserves dynamics;
 * - `normal`: -14 dBFS / LUFS, balanced default;
 * - `loud`: -11 dBFS / LUFS, boosts quiet tracks with peak limiting.
 */
export type NormalizeLevel = "quiet" | "normal" | "loud";

export interface Track {
  id: number;
  title: string;
  artist: string;
  user: UserRef;
  durationMs: number;
  /** "-large" (100×100) SoundCloud artwork URL; see artwork() for other sizes */
  artworkUrl: string | null;
  waveformUrl: string | null;
  permalinkUrl: string;
  playability: Playability;
  /** optional lightweight metadata for ranking Autopilot candidates (omitted when absent) */
  genre?: string | null;
  tags?: string[];
  plays?: number | null;
  likes?: number | null;
}

export type PlaylistRelation = "own" | "liked";

/**
 * Music from this computer (main/local-tracks) has ids from here up — far above SoundCloud's, still safe integers —
 * so lists take it like any track, and whatever goes to SoundCloud, friends or rooms can leave it out.
 */
export const LOCAL_TRACK_BASE = 9_000_000_000_000_000;
export const isLocalTrack = (id: number) => id >= LOCAL_TRACK_BASE;

export interface Playlist {
  /** numeric id as a string, or a system playlist URN ("soundcloud:system-playlists:…") */
  id: string;
  title: string;
  user: UserRef;
  artworkUrl: string | null;
  trackCount: number;
  durationMs: number;
  permalinkUrl: string;
  isAlbum: boolean;
  relation: PlaylistRelation | null;
  /** release date (albums) or creation date, ISO */
  releaseDate: string | null;
  genre: string | null;
}

/** Everything the track page shows beyond the list row. */
export interface TrackDetails {
  track: Track;
  plays: number | null;
  likes: number | null;
  reposts: number | null;
  comments: number | null;
  genre: string | null;
  createdAt: string | null;
  releaseDate: string | null;
  label: string | null;
  description: string | null;
  tags: string[];
}

export interface Page<T> {
  items: T[];
  /** opaque cursor for the next page, null when this was the last one */
  next: string | null;
}

export interface StreamInfo {
  url: string;
  protocol: "hls" | "progressive";
  mime: string;
  /** true when only a preview snippet is available */
  snipped: boolean;
}

export type Resolved = { kind: "user"; user: User } | { kind: "track"; track: Track } | { kind: "playlist"; playlist: Playlist };

/** verify: SoundCloud's bot protection (DataDome) wants the person checked before an action (like, add to playlist) */
export type ErrorCode = "offline" | "unauthorized" | "rate_limited" | "api_changed" | "not_found" | "unavailable" | "verify" | "subscription" | "device_limit_reached" | "audio_device" | "unknown";

export interface AppErrorInfo {
  code: ErrorCode;
  message: string;
}

/** Where a queue came from, so the player can load the next page when it reaches the end. */
export type QueueSource =
  | { kind: "likes"; userId: number | "me"; cursor: string | null }
  | { kind: "userTracks"; userId: number; cursor: string | null }
  | { kind: "playlist"; playlistId: string; cursor: string | null }
  | { kind: "search"; query: string; cursor: string | null }
  | { kind: "feed"; cursor: string | null }
  | { kind: "station"; seedId: number }
  | { kind: "static" };

export interface SavedProfile {
  id: number;
  username: string;
  permalinkUrl: string;
  avatarUrl: string | null;
}

const offlineArtwork = new Map<string, string>();
const coverSize = /-(large|t\d+x\d+|crop|original|small|badge|tiny|mini)\.(jpg|png|webp)/;
const coverKey = (url: string) => url.replace(coverSize, "-large.$2");

/** Install device-local assets separately so shared tracks always retain their public URLs. */
export function setOfflineArtwork(entries: Iterable<[string, string]>) {
  offlineArtwork.clear();
  for (const [url, asset] of entries) offlineArtwork.set(coverKey(url), asset);
}


/** Prefer a downloaded cover for every requested size, including the queue and mini player. */
export function artwork(url: string | null, size: "t500x500" | "t300x300" | "large" | "t67x67"): string | null {
  if (!url) return null;
  const cached = offlineArtwork.get(coverKey(url));
  if (cached) return cached;
  return url.replace(coverSize, `-${size}.$2`);
}

/** Words of a song from LRCLIB: time-synced lines when there are some, otherwise plain text. */
/** One sung word (or syllable) with its own timing, seconds; the text keeps its trailing space when one follows. */
export interface LyricWord {
  t: number;
  end: number;
  text: string;
  /** a background vocal (an echo, an ad-lib) */
  bg?: boolean;
}

/**
 * "own": words the user typed or pasted for this track (kept on this computer); "community": someone's timed words,
 * approved by the moderator on uni player's server
 */
export type LyricsSource = "lrclib" | "betterlyrics" | "unison" | "own" | "community";

/** A Wallpaper Engine wallpaper from the Steam Workshop, looked for on this computer (main/system/steam-wallpaper). */
export type SteamWallpaper =
  | { found: true; id: string; title: string; sizeMb: number; /** scbg://import/… for the page to read it */ url: string }
  | { found: false; id: string; reason: "link" | "missing" | "not-video" };

/**
 * Sync of likes, own playlists and lyrics between devices (main/sync): through an uni player account, or (without one)
 * the transfer key, which is also the account's recovery code.
 */
export interface SyncStatus {
  /** this build knows a server */
  available: boolean;
  mode: "none" | "key" | "account";
  login: string | null;
  /** key mode: the transfer key, to show and type in elsewhere */
  key: string | null;
  state: "idle" | "syncing" | "error" | "offline";
  /** the last sync that went through */
  at: number | null;
  error: string | null;
  /** key mode: an account owns this key's vault now — sign in as this login */
  accountLogin: string | null;
  /** a newer app wrote something this version can't: update to keep syncing it */
  needsUpdate: boolean;
  /** the account's session ended (signed out elsewhere, a new password or code): sign in again */
  signedOut: boolean;
  /** what the first sync brought from the other devices */
  brought: { likes: number; playlists: number; lyrics: number } | null;
  /** the SoundCloud library moving into the account (it runs by itself when both are signed in here) */
  scImport: ScImportStatus | null;
}

/** The SoundCloud → uni player import (main/sync/sc-import): what it added so far and where it is. */
export interface ScImportStatus {
  state: "running" | "done" | "stopped";
  /** the SoundCloud account it imports */
  username: string;
  likes: number;
  playlists: number;
  saved: number;
  follows: number;
  /** what SoundCloud says the account has (null: not known) */
  totals: { likes: number | null; follows: number | null };
  /** why it stopped: "verify" (SoundCloud asked for a check), "signed_out", "offline", "rate_limited" or a message */
  reason: string | null;
}

/** A device signed in to the account. */
export interface AccountDevice {
  id: number;
  name: string;
  platform: string;
  created: number;
  seen: number;
  current: boolean;
}

/** What became of my lyrics sent for review ("" — none sent). */
export type LyricsSuggestionState = "" | "pending" | "approved" | "rejected" | "replaced";

/** Lyrics someone sent, waiting for the moderator. */
export interface LyricsForReview {
  id: number;
  /** SoundCloud track id */
  track: number;
  title: string;
  artist: string;
  durationMs: number;
  created: number;
  /** the sender's name in the messenger, and code */
  by: string;
  byCode: string;
  /** the track has approved lyrics already: these would take their place */
  replaces: boolean;
  lyrics: Lyrics;
}

/** Sent lyrics a moderator decided on, for the moderation history (the last 7 days). */
export interface LyricsDecided extends Omit<LyricsForReview, "replaces"> {
  /** approved (shown), rejected, or replaced (approved, then a newer version was) */
  status: "approved" | "rejected" | "replaced";
  decided: number;
  /** the moderator's messenger name and code ("" when their app didn't say) */
  moderator: string;
  moderatorCode: string;
  /** which kind of key: "full", "lyrics" */
  key: string;
}

export interface Lyrics {
  /** the record's id at its source (LRCLIB's for picks by hand; 0 when the source has none) */
  id: number;
  artist: string;
  title: string;
  /** lines with their start time in seconds, in order; with words when the source times each word */
  synced: { t: number; text: string; words?: LyricWord[] }[] | null;
  plain: string | null;
  instrumental: boolean;
  /** where the words came from (shown with them); LRCLIB when missing (older answers) */
  source?: LyricsSource;
  /** "community": the name of who made them */
  by?: string;
  /** the plain words were matched to the song on this computer (Settings → Lyrics → Auto-sync) */
  aligned?: boolean;
  /** the source's times were made for another upload: moved (and stretched, `scale` ≠ 1) to fit this one (Auto-sync) */
  fitted?: { scale: number; shift: number };
}

export type SyncedLine = NonNullable<Lyrics["synced"]>[number];

/** Plain words to match to a track's sound: the track that is streamed (a replacement upload, when there is one). */
export interface SyncRequest {
  trackId: number;
  source: LyricsSource;
  lyricsId: number;
  /** the words, one line per line */
  plain: string;
  /** the source's own line times, when it has them: only checked against the sound (one per line of `plain`) */
  times?: number[];
}

/** Plain words placed in the song, or how a source's synced lines fit this upload: `scale × time + shift`. */
export type SyncResult = { lines: SyncedLine[] } | { scale: number; shift: number };

/** Auto-sync: the model on disk and whether a song is being worked out. */
export interface LyricsSyncStatus {
  /** which model the settings ask for (base; small in the accurate mode) and whether it is on disk */
  name: "base" | "small";
  model: "missing" | "downloading" | "ready" | "error";
  /** of the download, 0..1 */
  progress: number;
  error: string;
  sizeMb: number;
  busy: boolean;
}

/** A search result when looking for the words by hand. */
export interface LyricsHit {
  id: number;
  artist: string;
  title: string;
  album: string;
  durationMs: number;
  synced: boolean;
}

/** A track from another service's playlist, or a line of text, to look for on SoundCloud. */
export interface ImportItem {
  title: string;
  /** all credited artists, "A, B" */
  artist: string;
  /** the artists as another language names them ("Coolio" for "Кулио"), looked for when `artist` finds nothing */
  artistAlt?: string;
  /** null when not known (a line of text) */
  durationMs: number | null;
  /** a track link still to be read ("spotify:<id>", "yandex:<id>", "youtube:<id>"): title and artist are empty until then */
  ref?: string;
}

export type ImportService = "yandex" | "spotify" | "youtube" | "vk" | "text";

/** What was read from a pasted link (or links, or lines of text). */
export interface ImportList {
  service: ImportService;
  /** the playlist's or album's name; null for loose tracks */
  title: string | null;
  items: ImportItem[];
  /** only the first part could be read (Spotify shows a playlist's first 100 tracks to anyone without an account) */
  partial: boolean;
}

/** One track looked for on SoundCloud. `options`: other uploads to choose from (when nothing was found: the ones that might be it). */
export interface ImportMatch {
  /** the track as read (a link's title and artist filled in) */
  item: ImportItem;
  found: Track | null;
  options: Track[];
}

/** One track entry in the listening history, with the timestamp it was last played. */
export interface HistoryTrackEntry {
  track: Track;
  at: number;
}

/** One playlist or album entry in the listening history, with the timestamp it was last played. */
export interface HistoryPlaylistEntry {
  id: string;
  title: string;
  artworkUrl: string | null;
  userName: string;
  trackCount: number;
  isAlbum: boolean;
  permalinkUrl: string;
  at: number;
}

/** One station (radio seed track) entry in the listening history, with the timestamp it was last started. */
export interface HistoryStationEntry {
  seed: Track;
  at: number;
}

/** Listening history across tracks, playlists/albums, and stations, newest first. */
export interface ListeningHistory {
  tracks: HistoryTrackEntry[];
  playlists: HistoryPlaylistEntry[];
  stations: HistoryStationEntry[];
}

/** One device signed into the same UniPlayer account for Spotify Connect–style remote control. */
export interface ConnectDevice {
  id: number;
  name: string;
  platform: string;
  online: boolean;
  lastSeen: number;
}

/** Synchronized playback snapshot of the currently active Connect device. */
export interface ConnectPlayback {
  track: Track | null;
  queue: Track[];
  index: number;
  /** playback position in seconds at timestamp `at` */
  position: number;
  playing: boolean;
  volume: number;
  muted: boolean;
  shuffle: boolean;
  repeat: "off" | "all" | "one";
  /** server timestamp (ms) when `position` was recorded */
  at: number;
}

/** Live Connect hub state delivered over SSE to every signed-in device of the account. */
export interface ConnectState {
  connected: boolean;
  selfId: number | null;
  activeDevice: number | null;
  devices: ConnectDevice[];
  playback: ConnectPlayback | null;
  now: number;
}

/** Remote playback control command sent from one device to another. */
export type ConnectCommand =
  | { op: "play" }
  | { op: "pause" }
  | { op: "toggle" }
  | { op: "next" }
  | { op: "prev" }
  | { op: "seek"; position: number }
  | { op: "volume"; volume: number; muted?: boolean }
  | { op: "shuffle"; shuffle: boolean }
  | { op: "repeat"; repeat: "off" | "all" | "one" }
  | { op: "playTrack"; track: Track; queue?: Track[]; index?: number }
  | { op: "queueAdd"; track: Track; next?: boolean }
  | { op: "transfer"; playback: ConnectPlayback; fromDevice: number | null };

export type OfflinePlaylistState = "queued" | "downloading" | "downloaded" | "partial" | "failed";

export interface OfflinePlaylistStatus {
  playlistId: string;
  playlist: Playlist;
  status: OfflinePlaylistState;
  completed: number;
  total: number;
  failed: number;
  bytes: number;
  downloadedAt: number;
  activeTrackId?: number | null;
}

export interface OfflineOverview {
  playlists: OfflinePlaylistStatus[];
  trackIds: number[];
  activeTrackIds: number[];
  totalBytes: number;
  trackCount: number;
}

/** Audio output device reported by the native audio backend. */
export interface AudioOutputDevice {
  id: string;
  name: string;
  isDefault: boolean;
}

/** Snapshot of native audio backend diagnostics and signal levels. */
export interface AudioDiagnostics {
  backend: string;
  available: boolean;
  positionSec: number;
  bufferFrames: number;
  outputRate: number;
  callbacksTotal: number;
  framesRendered: number;
  preGainPeak: number;
  postGainPeak: number;
  volume: number;
  muted: boolean;
  gainSeq: number;
  requestedDeviceId: string | null;
  activeDeviceId: string | null;
  activeDeviceName: string | null;
  outputError: string | null;
}
