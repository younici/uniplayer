//! Local audio file library, tag/cover extraction, Android byte imports, and provider decorator.
//!
//! Mirrors `src/main/local-tracks.ts`.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::{Accessor, ItemKey};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use uniplayer_core::{CoreError, MusicProvider, SearchPage};
use uniplayer_store::JsonFile;
use uniplayer_types::{
    LOCAL_TRACK_BASE, Page, Playability, Playlist, QueueSource, Resolved, SearchKind, StreamInfo,
    StreamProtocol, Track, TrackDetails, User, UserIdOrMe, UserRef, is_local_track,
};
use walkdir::WalkDir;

use crate::{LibraryError, epoch_ms_to_iso, now_ms, truncate_chars};

/// Custom URL scheme used to stream local tracks and serve extracted cover artwork.
pub const LOCAL_SCHEME: &str = "sclocal";
/// Maximum number of local audio files tracked in the library.
pub const MAX_LOCAL_FILES: usize = 5_000;
/// Maximum directory recursion depth when scanning folders for audio files.
pub const MAX_WALK_DEPTH: usize = 8;
/// Maximum embedded cover image size extracted to disk (strictly less than 8 MiB).
pub const MAX_COVER_BYTES: usize = 8 * 1024 * 1024;
/// Bounded concurrency for tag parsing and file checks.
const PARSE_CONCURRENCY: usize = 6;
const SWEEP_CONCURRENCY: usize = 16;

/// Persisted metadata for a single local audio file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTrackEntry {
    /// Synthetic track ID (`>= LOCAL_TRACK_BASE`).
    pub id: u64,
    /// Absolute filesystem path to the audio file.
    pub path: String,
    /// Parsed or filename-derived track title.
    pub title: String,
    /// Parsed or filename-derived artist name.
    pub artist: String,
    /// Track duration in milliseconds.
    pub duration_ms: u64,
    /// `true` when an embedded cover was saved to `<covers_dir>/<id>.jpg`.
    pub cover: bool,
    /// Timestamp (ms since epoch) when the track was added.
    pub added: u64,
    /// `true` only when the audio file was copied into `imports_dir` by [`LocalTracksStore::add_from_bytes`].
    #[serde(default)]
    pub imported: bool,
}

/// Audio file payload imported from raw bytes (e.g., Android `MediaStore` or SAF content URIs).
#[derive(Debug, Clone)]
pub struct ImportedAudioFile {
    /// Original display file name including audio extension (e.g., `"Artist - Song.mp3"`).
    pub file_name: String,
    /// Raw file contents read from the platform content provider.
    pub bytes: Vec<u8>,
    /// Optional fallback title hint used when embedded tags are absent.
    pub title: Option<String>,
    /// Optional fallback artist hint used when embedded tags are absent.
    pub artist: Option<String>,
    /// Optional fallback duration in milliseconds used when embedded tags report zero.
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LocalTracksFile {
    next: u64,
    files: Vec<LocalTrackEntry>,
}

impl Default for LocalTracksFile {
    fn default() -> Self {
        Self {
            next: 1,
            files: Vec::new(),
        }
    }
}

/// Returns the audio MIME type for a supported file path extension, or `None` if unsupported.
pub fn audio_mime_for_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    audio_mime_for_ext(&ext)
}

fn audio_mime_for_ext(ext: &str) -> Option<&'static str> {
    match ext {
        "mp3" => Some("audio/mpeg"),
        "m4a" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        "flac" => Some("audio/flac"),
        "ogg" | "opus" => Some("audio/ogg"),
        "wav" => Some("audio/wav"),
        _ => None,
    }
}

fn normalized_ext(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if audio_mime_for_ext(&ext).is_some() {
        Some(ext)
    } else {
        None
    }
}

/// Persistent store of local audio files, extracted covers, and availability state.
#[derive(Clone)]
pub struct LocalTracksStore {
    file: JsonFile<LocalTracksFile>,
    covers_dir: PathBuf,
    imports_dir: PathBuf,
    missing_paths: Arc<RwLock<HashSet<String>>>,
    add_lock: Arc<AsyncMutex<()>>,
}

impl LocalTracksStore {
    /// Creates a store rooted at `data_dir`, using `local-tracks.json`, `local-covers/`, and
    /// `local-imports/`.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let dir = data_dir.into();
        Self::with_paths(
            dir.join("local-tracks.json"),
            dir.join("local-covers"),
            dir.join("local-imports"),
        )
    }

    /// Creates a store with explicit paths for the JSON index, extracted covers, and byte imports.
    pub fn with_paths(
        store_path: impl Into<PathBuf>,
        covers_dir: impl Into<PathBuf>,
        imports_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            file: JsonFile::with_options(
                store_path,
                LocalTracksFile::default(),
                Duration::from_millis(500),
                |msg| tracing::warn!("{msg}"),
            ),
            covers_dir: covers_dir.into(),
            imports_dir: imports_dir.into(),
            missing_paths: Arc::new(RwLock::new(HashSet::new())),
            add_lock: Arc::new(AsyncMutex::new(())),
        }
    }

    /// Returns the directory holding extracted cover artwork (`<id>.jpg`).
    pub fn covers_dir(&self) -> &Path {
        &self.covers_dir
    }

    /// Returns the directory holding byte-imported audio files (e.g., from Android SAF).
    pub fn imports_dir(&self) -> &Path {
        &self.imports_dir
    }

    /// Returns every local track as a [`Track`], newest first.
    pub fn list(&self) -> Vec<Track> {
        let mut files = self.file.get().files;
        files.sort_by_key(|a| std::cmp::Reverse(a.added));
        let missing = self.missing_snapshot();
        files
            .iter()
            .map(|entry| to_track(entry, &missing))
            .collect()
    }

    /// Returns the stored entry for `id`, if present.
    pub fn get_entry(&self, id: u64) -> Option<LocalTrackEntry> {
        self.file.get().files.into_iter().find(|f| f.id == id)
    }

    /// Returns the filesystem path to the audio file for `id`, if registered.
    pub fn audio_path(&self, id: u64) -> Option<PathBuf> {
        self.get_entry(id).map(|entry| PathBuf::from(entry.path))
    }

    /// Returns the filesystem path to the extracted cover image for `id`, if one exists.
    pub fn cover_path(&self, id: u64) -> Option<PathBuf> {
        let entry = self.get_entry(id)?;
        if entry.cover {
            Some(self.covers_dir.join(format!("{id}.jpg")))
        } else {
            None
        }
    }

    /// Returns `true` when `path` was marked missing by the most recent availability sweep.
    pub fn is_missing(&self, path: &str) -> bool {
        self.missing_snapshot().contains(path)
    }

    /// Recursively walks `dir` for supported audio files (up to [`MAX_WALK_DEPTH`] and
    /// [`MAX_LOCAL_FILES`]) on a blocking worker thread.
    pub async fn walk_audio_files(dir: PathBuf) -> Vec<PathBuf> {
        tokio::task::spawn_blocking(move || walk_audio_files_sync(&dir))
            .await
            .unwrap_or_default()
    }

    /// Adds audio files and/or directories to the local library, skipping duplicates and
    /// unsupported extensions. Returns how many tracks were added.
    pub async fn add_paths(&self, paths: Vec<PathBuf>) -> Result<usize, LibraryError> {
        let _guard = self.add_lock.lock().await;
        let expanded = expand_paths(paths).await;
        let current = self.file.get();
        let mut have: HashSet<String> = current
            .files
            .iter()
            .map(|f| f.path.to_ascii_lowercase())
            .collect();
        let mut next_seq = current.next;
        let mut jobs: Vec<(u64, PathBuf)> = Vec::new();

        for path in expanded {
            if audio_mime_for_path(&path).is_none() {
                continue;
            }
            let key = path.to_string_lossy().to_ascii_lowercase();
            if !have.insert(key) {
                continue;
            }
            if current.files.len() + jobs.len() >= MAX_LOCAL_FILES {
                break;
            }
            jobs.push((LOCAL_TRACK_BASE.saturating_add(next_seq), path));
            next_seq = next_seq.saturating_add(1);
        }

        if jobs.is_empty() {
            return Ok(0);
        }

        let semaphore = Arc::new(Semaphore::new(PARSE_CONCURRENCY));
        let mut handles = Vec::with_capacity(jobs.len());
        for (id, path) in jobs {
            let sem = Arc::clone(&semaphore);
            let covers_dir = self.covers_dir.clone();
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire_owned().await.ok();
                read_entry_from_path(id, path, covers_dir, None, None, None, None, false).await
            }));
        }

        let mut added = Vec::with_capacity(handles.len());
        for handle in handles {
            let entry = handle
                .await
                .map_err(|err| LibraryError::Other(err.to_string()))?;
            self.remove_missing(&entry.path);
            added.push(entry);
        }

        let added_at = now_ms();
        for entry in &mut added {
            entry.added = added_at;
        }
        let added_len = added.len();
        self.file.update(|state| {
            state.next = next_seq;
            state.files.extend(added);
        });
        Ok(added_len)
    }

    /// Imports raw audio bytes into `imports_dir` (for Android `MediaStore`/SAF content URI
    /// imports), parses tags and embedded covers, and adds them to the library.
    ///
    /// Returns how many tracks were added.
    pub async fn add_from_bytes(
        &self,
        files: Vec<ImportedAudioFile>,
    ) -> Result<usize, LibraryError> {
        let _guard = self.add_lock.lock().await;
        if files.is_empty() {
            return Ok(0);
        }
        tokio::fs::create_dir_all(&self.imports_dir).await?;

        let current = self.file.get();
        let mut next_seq = current.next;
        let mut count = 0usize;
        let mut added = Vec::new();

        for item in files {
            if current.files.len() + count >= MAX_LOCAL_FILES {
                break;
            }
            let file_path_hint = Path::new(&item.file_name);
            let Some(ext) = normalized_ext(file_path_hint) else {
                continue;
            };
            let id = LOCAL_TRACK_BASE.saturating_add(next_seq);
            next_seq = next_seq.saturating_add(1);
            count += 1;

            let dest = self.imports_dir.join(format!("{id}.{ext}"));
            tokio::fs::write(&dest, &item.bytes).await?;

            let fallback_stem = file_path_hint
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string);
            let mut entry = read_entry_from_path(
                id,
                dest,
                self.covers_dir.clone(),
                fallback_stem,
                item.title,
                item.artist,
                item.duration_ms,
                true,
            )
            .await;
            entry.added = now_ms();
            self.remove_missing(&entry.path);
            added.push(entry);
        }

        let added_len = added.len();
        if added_len > 0 {
            self.file.update(|state| {
                state.next = next_seq;
                state.files.extend(added);
            });
        }
        Ok(added_len)
    }

    /// Asynchronously checks filesystem availability for all registered local tracks and updates
    /// the cached missing-path set. Returns how many tracks are currently missing.
    pub async fn refresh_missing(&self) -> usize {
        let files = self.file.get().files;
        let active: HashSet<String> = files.iter().map(|f| f.path.clone()).collect();
        let semaphore = Arc::new(Semaphore::new(SWEEP_CONCURRENCY));
        let mut handles = Vec::with_capacity(files.len());

        for entry in files {
            let sem = Arc::clone(&semaphore);
            let path = entry.path;
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire_owned().await.ok();
                let exists = tokio::fs::metadata(&path).await.is_ok();
                (path, exists)
            }));
        }

        let mut next_missing = HashSet::new();
        for handle in handles {
            if let Ok((path, exists)) = handle.await {
                if !exists && active.contains(&path) {
                    next_missing.insert(path);
                }
            }
        }
        let count = next_missing.len();
        if let Ok(mut guard) = self.missing_paths.write() {
            *guard = next_missing;
        }
        count
    }

    /// Removes a local track from the index, deletes its extracted cover, and deletes any
    /// byte-imported audio copy stored inside `imports_dir`.
    pub async fn remove(&self, id: u64) -> bool {
        let Some(entry) = self.get_entry(id) else {
            return false;
        };
        self.remove_missing(&entry.path);
        let cover = self.covers_dir.join(format!("{id}.jpg"));
        let _ = tokio::fs::remove_file(&cover).await;

        if entry.imported {
            let audio = Path::new(&entry.path);
            let has_parent_dir = audio
                .components()
                .any(|component| matches!(component, Component::ParentDir));
            if !has_parent_dir {
                if let (Ok(canon_audio), Ok(canon_imports)) = (
                    tokio::fs::canonicalize(audio).await,
                    tokio::fs::canonicalize(&self.imports_dir).await,
                ) {
                    if canon_audio.starts_with(&canon_imports) {
                        let _ = tokio::fs::remove_file(&canon_audio).await;
                    }
                }
            }
        }

        self.file.update(|state| {
            state.files.retain(|f| f.id != id);
        });
        true
    }

    /// Flushes pending writes to disk immediately.
    pub fn flush(&self) {
        self.file.flush();
    }

    fn missing_snapshot(&self) -> HashSet<String> {
        match self.missing_paths.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn mark_missing(&self, path: &str) {
        match self.missing_paths.write() {
            Ok(mut guard) => {
                guard.insert(path.to_string());
            }
            Err(poisoned) => {
                poisoned.into_inner().insert(path.to_string());
            }
        }
    }

    fn remove_missing(&self, path: &str) {
        match self.missing_paths.write() {
            Ok(mut guard) => {
                guard.remove(path);
            }
            Err(poisoned) => {
                poisoned.into_inner().remove(path);
            }
        }
    }
}

fn walk_audio_files_sync(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in WalkDir::new(dir)
        .max_depth(MAX_WALK_DEPTH)
        .into_iter()
        .filter_map(Result::ok)
    {
        if out.len() >= MAX_LOCAL_FILES {
            break;
        }
        if entry.file_type().is_file() && audio_mime_for_path(entry.path()).is_some() {
            out.push(entry.into_path());
        }
    }
    out
}

async fn expand_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        for path in paths {
            if out.len() >= MAX_LOCAL_FILES {
                break;
            }
            if path.is_dir() {
                let remaining = MAX_LOCAL_FILES.saturating_sub(out.len());
                for file in walk_audio_files_sync(&path).into_iter().take(remaining) {
                    out.push(file);
                }
            } else {
                out.push(path);
            }
        }
        out
    })
    .await
    .unwrap_or_default()
}

struct ParsedTags {
    title: Option<String>,
    artist: Option<String>,
    duration_ms: u64,
    cover_bytes: Option<Vec<u8>>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal metadata probing helper"
)]
async fn read_entry_from_path(
    id: u64,
    path: PathBuf,
    covers_dir: PathBuf,
    fallback_stem: Option<String>,
    title_hint: Option<String>,
    artist_hint: Option<String>,
    duration_hint_ms: Option<u64>,
    imported: bool,
) -> LocalTrackEntry {
    let stem = fallback_stem.unwrap_or_else(|| {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Unknown title")
            .to_string()
    });
    let ext_label = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    let parse_path = path.clone();
    let parsed = tokio::task::spawn_blocking(move || parse_audio_tags(&parse_path)).await;
    let tags = match parsed {
        Ok(Ok(t)) => t,
        Ok(Err(msg)) => {
            tracing::warn!("local file: tags not read (.{ext_label}): {msg}");
            ParsedTags {
                title: None,
                artist: None,
                duration_ms: 0,
                cover_bytes: None,
            }
        }
        Err(err) => {
            tracing::warn!("local file: tag task failed (.{ext_label}): {err}");
            ParsedTags {
                title: None,
                artist: None,
                duration_ms: 0,
                cover_bytes: None,
            }
        }
    };

    let mut title = tags
        .title
        .or(title_hint)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(stem);
    let mut artist = tags.artist.or(artist_hint).unwrap_or_default();

    // Fall back to "Artist - Title" filename parsing when tags provide no artist.
    if artist.trim().is_empty() {
        if let Some(sep) = title.find(" - ") {
            let parsed_artist = title[..sep].trim().to_string();
            let parsed_title = title[sep + 3..].trim().to_string();
            if !parsed_artist.is_empty() && !parsed_title.is_empty() {
                artist = parsed_artist;
                title = parsed_title;
            }
        }
    }

    let duration_ms = if tags.duration_ms > 0 {
        tags.duration_ms
    } else {
        duration_hint_ms.unwrap_or(0)
    };

    let mut cover = false;
    if let Some(bytes) = tags.cover_bytes {
        if bytes.len() < MAX_COVER_BYTES && tokio::fs::create_dir_all(&covers_dir).await.is_ok() {
            let dest = covers_dir.join(format!("{id}.jpg"));
            if tokio::fs::write(dest, bytes).await.is_ok() {
                cover = true;
            }
        }
    }

    let clean_artist = if artist.trim().is_empty() {
        "Unknown artist"
    } else {
        artist.trim()
    };

    LocalTrackEntry {
        id,
        path: path.to_string_lossy().into_owned(),
        title: truncate_chars(title.trim(), 300),
        artist: truncate_chars(clean_artist, 200),
        duration_ms,
        cover,
        added: 0,
        imported,
    }
}

fn parse_audio_tags(path: &Path) -> Result<ParsedTags, String> {
    let tagged = lofty::read_from_path(path).map_err(|err| err.to_string())?;
    let duration_ms = u64::try_from(tagged.properties().duration().as_millis()).unwrap_or(u64::MAX);
    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return Ok(ParsedTags {
            title: None,
            artist: None,
            duration_ms,
            cover_bytes: None,
        });
    };

    let title = tag
        .title()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let artist = tag
        .artist()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            tag.get_string(&ItemKey::AlbumArtist)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let cover_bytes = tag
        .pictures()
        .first()
        .filter(|pic| pic.data().len() < MAX_COVER_BYTES)
        .map(|pic| pic.data().to_vec());

    Ok(ParsedTags {
        title,
        artist,
        duration_ms,
        cover_bytes,
    })
}

fn to_track(entry: &LocalTrackEntry, missing: &HashSet<String>) -> Track {
    let playability = if missing.contains(&entry.path) {
        Playability::Blocked
    } else {
        Playability::Ok
    };
    Track {
        id: entry.id,
        title: entry.title.clone(),
        artist: entry.artist.clone(),
        user: UserRef {
            id: 0,
            username: entry.artist.clone(),
            permalink_url: String::new(),
        },
        duration_ms: entry.duration_ms,
        artwork_url: entry
            .cover
            .then(|| format!("{LOCAL_SCHEME}://cover/{}", entry.id)),
        waveform_url: None,
        permalink_url: String::new(),
        playability,
        genre: None,
        tags: None,
        plays: None,
        likes: None,
    }
}

/// [`MusicProvider`] decorator that serves local track IDs directly from [`LocalTracksStore`]
/// and forwards SoundCloud IDs to the wrapped provider.
pub struct WithLocalTracks<P: MusicProvider> {
    inner: P,
    store: LocalTracksStore,
}

impl<P: MusicProvider> WithLocalTracks<P> {
    /// Wraps `inner` with local track resolution backed by `store`.
    pub fn new(inner: P, store: LocalTracksStore) -> Self {
        Self { inner, store }
    }

    /// Returns a reference to the wrapped provider.
    pub fn inner(&self) -> &P {
        &self.inner
    }

    /// Returns a reference to the backing [`LocalTracksStore`].
    pub fn store(&self) -> &LocalTracksStore {
        &self.store
    }

    fn require_local(&self, id: u64) -> Result<LocalTrackEntry, CoreError> {
        self.store
            .get_entry(id)
            .ok_or_else(|| CoreError::NotFound("This file isn't in UniPlayer any more".to_string()))
    }
}

#[async_trait]
impl<P: MusicProvider> MusicProvider for WithLocalTracks<P> {
    async fn get_me(&self) -> Result<Option<User>, CoreError> {
        self.inner.get_me().await
    }

    async fn get_likes(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        self.inner.get_likes(cursor).await
    }

    async fn get_playlists(&self, cursor: Option<&str>) -> Result<Page<Playlist>, CoreError> {
        self.inner.get_playlists(cursor).await
    }

    async fn get_playlist(&self, id: &str) -> Result<Playlist, CoreError> {
        self.inner.get_playlist(id).await
    }

    async fn get_playlist_tracks(
        &self,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.inner.get_playlist_tracks(id, cursor).await
    }

    async fn get_user(&self, id: u64) -> Result<User, CoreError> {
        self.inner.get_user(id).await
    }

    async fn get_user_likes(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.inner.get_user_likes(user_id, cursor).await
    }

    async fn get_user_tracks(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.inner.get_user_tracks(user_id, cursor).await
    }

    async fn get_feed(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        self.inner.get_feed(cursor).await
    }

    async fn get_user_playlists(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Playlist>, CoreError> {
        self.inner.get_user_playlists(user_id, cursor).await
    }

    async fn get_followings(
        &self,
        user_id: UserIdOrMe,
        cursor: Option<&str>,
    ) -> Result<Page<User>, CoreError> {
        self.inner.get_followings(user_id, cursor).await
    }

    async fn resolve(&self, url: &str) -> Result<Resolved, CoreError> {
        self.inner.resolve(url).await
    }

    async fn get_tracks(&self, ids: &[u64]) -> Result<Vec<Track>, CoreError> {
        let sc_ids: Vec<u64> = ids
            .iter()
            .copied()
            .filter(|&id| !is_local_track(id))
            .collect();
        let mut found: HashMap<u64, Track> = if sc_ids.is_empty() {
            HashMap::new()
        } else {
            self.inner
                .get_tracks(&sc_ids)
                .await?
                .into_iter()
                .map(|track| (track.id, track))
                .collect()
        };
        let missing = self.store.missing_snapshot();
        for &id in ids {
            if is_local_track(id) {
                if let Some(entry) = self.store.get_entry(id) {
                    found.insert(id, to_track(&entry, &missing));
                }
            }
        }
        Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
    }

    async fn get_source_ids(&self, source: &QueueSource) -> Result<Vec<u64>, CoreError> {
        self.inner.get_source_ids(source).await
    }

    async fn get_track_details(&self, track_id: u64) -> Result<TrackDetails, CoreError> {
        if !is_local_track(track_id) {
            return self.inner.get_track_details(track_id).await;
        }
        let entry = self.require_local(track_id)?;
        let missing = self.store.missing_snapshot();
        Ok(TrackDetails {
            track: to_track(&entry, &missing),
            plays: None,
            likes: None,
            reposts: None,
            comments: None,
            genre: None,
            created_at: Some(epoch_ms_to_iso(entry.added)),
            release_date: None,
            label: None,
            description: None,
            tags: Vec::new(),
        })
    }

    async fn get_alternatives(&self, track_id: u64, deep: bool) -> Result<Vec<Track>, CoreError> {
        if is_local_track(track_id) {
            Ok(Vec::new())
        } else {
            self.inner.get_alternatives(track_id, deep).await
        }
    }

    async fn get_related(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        if is_local_track(track_id) {
            Ok(Vec::new())
        } else {
            self.inner.get_related(track_id).await
        }
    }

    async fn get_track_station(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        if is_local_track(track_id) {
            Ok(Vec::new())
        } else {
            self.inner.get_track_station(track_id).await
        }
    }

    async fn search(
        &self,
        query: &str,
        kind: SearchKind,
        cursor: Option<&str>,
    ) -> Result<SearchPage, CoreError> {
        self.inner.search(query, kind, cursor).await
    }

    async fn search_suggestions(&self, query: &str) -> Result<Vec<String>, CoreError> {
        self.inner.search_suggestions(query).await
    }

    async fn get_stream_url(&self, track_id: u64) -> Result<StreamInfo, CoreError> {
        if !is_local_track(track_id) {
            return self.inner.get_stream_url(track_id).await;
        }
        let entry = self.require_local(track_id)?;
        if tokio::fs::metadata(&entry.path).await.is_err() {
            self.store.mark_missing(&entry.path);
            return Err(CoreError::NotFound(
                "The file isn't where it was (moved or deleted)".to_string(),
            ));
        }
        self.store.remove_missing(&entry.path);
        let mime = audio_mime_for_path(Path::new(&entry.path))
            .unwrap_or("audio/mpeg")
            .to_string();
        Ok(StreamInfo {
            url: format!("{LOCAL_SCHEME}://file/{track_id}"),
            protocol: StreamProtocol::Progressive,
            mime,
            snipped: false,
        })
    }

    async fn get_waveform(&self, url: &str) -> Result<Vec<f32>, CoreError> {
        self.inner.get_waveform(url).await
    }

    async fn get_liked_ids(&self, refresh: bool) -> Result<Vec<u64>, CoreError> {
        self.inner.get_liked_ids(refresh).await
    }

    async fn like(&self, track_id: u64) -> Result<(), CoreError> {
        if is_local_track(track_id) {
            return Err(CoreError::Other(
                "A file from this computer can't be liked on SoundCloud".to_string(),
            ));
        }
        self.inner.like(track_id).await
    }

    async fn unlike(&self, track_id: u64) -> Result<(), CoreError> {
        if is_local_track(track_id) {
            Ok(())
        } else {
            self.inner.unlike(track_id).await
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[tokio::test]
    async fn remove_does_not_delete_unimported_or_parent_dir_files() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let imports_dir = data_dir.join("local-imports");
        std::fs::create_dir_all(&imports_dir).unwrap();

        let outside = data_dir.join("keep.mp3");
        std::fs::write(&outside, b"not-a-real-mp3").unwrap();

        let traversal_path = imports_dir.join("..").join("keep.mp3");
        let store = LocalTracksStore::new(&data_dir);
        let added = store.add_paths(vec![traversal_path]).await.unwrap();
        assert_eq!(added, 1);

        let entry = store.file.get().files.into_iter().next().unwrap();
        assert!(!entry.imported);
        assert!(store.remove(entry.id).await);
        assert!(
            outside.exists(),
            "remove() must not delete non-imported files outside imports_dir"
        );
    }

    #[tokio::test]
    async fn remove_deletes_only_imported_files_inside_imports_dir() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let store = LocalTracksStore::new(&data_dir);

        let added = store
            .add_from_bytes(vec![ImportedAudioFile {
                file_name: "demo.mp3".to_string(),
                bytes: b"demo-bytes".to_vec(),
                title: Some("Demo".to_string()),
                artist: Some("Artist".to_string()),
                duration_ms: Some(1_000),
            }])
            .await
            .unwrap();
        assert_eq!(added, 1);

        let entry = store.file.get().files.into_iter().next().unwrap();
        assert!(entry.imported);
        let imported_path = PathBuf::from(&entry.path);
        assert!(imported_path.exists());

        assert!(store.remove(entry.id).await);
        assert!(!imported_path.exists());
    }
}
