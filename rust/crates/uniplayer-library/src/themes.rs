//! Locally saved appearance theme presets (up to 10).
//!
//! Mirrors `src/main/local-themes.ts`.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uniplayer_store::JsonFile;
use uniplayer_types::{BackgroundKind, BgFileType, BgSource, Design, LocalTheme, Look};

use crate::{LibraryError, now_ms, random_hex_id};

/// Maximum number of saved local themes allowed.
pub const MAX_LOCAL_THEMES: usize = 10;

/// Abstraction over custom background file management so themes own isolated copies.
pub trait BackgroundStorage: Send + Sync {
    /// Returns `true` when the named background file exists on disk.
    fn exists(&self, file_name: &str) -> bool;
    /// Clones `file_name` to a new owned background file, returning the new file name.
    fn clone_file(&self, file_name: &str) -> Option<String>;
    /// Deletes any unreferenced background files outside `protected`.
    fn drop_unused(&self, protected: &HashSet<String>);
}

/// Default no-op [`BackgroundStorage`] implementation used when no background directory is wired.
#[derive(Debug, Default)]
pub struct NoopBackgroundStorage;

impl BackgroundStorage for NoopBackgroundStorage {
    fn exists(&self, _file_name: &str) -> bool {
        false
    }

    fn clone_file(&self, _file_name: &str) -> Option<String> {
        None
    }

    fn drop_unused(&self, _protected: &HashSet<String>) {}
}

/// Input payload for [`LocalThemesStore::save`].
#[derive(Debug, Clone)]
pub struct SaveThemeInput {
    /// Existing theme ID to update, or `None` to create a new theme.
    pub id: Option<String>,
    /// Display name (1..=40 characters after trimming).
    pub name: String,
    /// Appearance configuration to sanitize and store.
    pub look: Look,
    /// Optional originating workshop theme ID.
    pub workshop_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ThemesFile {
    #[serde(default)]
    themes: Vec<LocalTheme>,
}

/// Persistent store for up to [`MAX_LOCAL_THEMES`] saved appearance presets.
#[derive(Clone)]
pub struct LocalThemesStore {
    file: JsonFile<ThemesFile>,
    storage: Arc<dyn BackgroundStorage>,
    active_bg: Arc<dyn Fn() -> String + Send + Sync>,
}

impl LocalThemesStore {
    /// Opens or creates a themes store at `path` with a no-op [`BackgroundStorage`].
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_storage(path, Arc::new(NoopBackgroundStorage), Arc::new(String::new))
    }

    /// Opens or creates a themes store wired to a concrete [`BackgroundStorage`] and active
    /// background lookup used when protecting files from cleanup.
    pub fn with_storage(
        path: impl Into<PathBuf>,
        storage: Arc<dyn BackgroundStorage>,
        active_bg: Arc<dyn Fn() -> String + Send + Sync>,
    ) -> Self {
        Self {
            file: JsonFile::new(path, ThemesFile::default()),
            storage,
            active_bg,
        }
    }

    /// Returns all saved local themes, newest first, with sanitized [`Look`] values.
    pub fn list(&self) -> Vec<LocalTheme> {
        self.file
            .get()
            .themes
            .into_iter()
            .map(|mut theme| {
                theme.look = clean_look(theme.look);
                theme
            })
            .collect()
    }

    /// Returns the set of background filenames currently referenced by the active look or saved
    /// themes so garbage collection does not delete them.
    pub fn protected_backgrounds(&self) -> HashSet<String> {
        let mut protected = HashSet::new();
        let active = (self.active_bg)();
        if !active.is_empty() {
            protected.insert(active);
        }
        for theme in self.list() {
            if !theme.look.bg_file.is_empty() {
                protected.insert(theme.look.bg_file);
            }
        }
        protected
    }

    /// Saves a new theme or updates an existing theme by ID, cloning any custom background file.
    ///
    /// Flushes immediately to disk and returns the updated list of themes.
    pub fn save(&self, input: SaveThemeInput) -> Result<Vec<LocalTheme>, LibraryError> {
        let name = input.name.trim().to_string();
        let name_len = name.chars().count();
        if name_len == 0 || name_len > 40 {
            return Err(LibraryError::InvalidInput(
                "Theme name must be 1 to 40 characters".to_string(),
            ));
        }

        let themes = self.list();
        let existing = match input.id.as_deref() {
            Some(id) => {
                let found = themes.iter().find(|t| t.id == id).cloned();
                if found.is_none() {
                    return Err(LibraryError::NotFound("Local theme not found".to_string()));
                }
                found
            }
            None => None,
        };

        if existing.is_none() && themes.len() >= MAX_LOCAL_THEMES {
            return Err(LibraryError::LimitReached(format!(
                "You can save up to {MAX_LOCAL_THEMES} local themes"
            )));
        }

        let mut look = clean_look(input.look);
        if look.bg == BackgroundKind::File {
            if look.bg_file.is_empty() {
                reset_bg_to_liquid(&mut look);
            } else {
                let keep_existing = existing.as_ref().is_some_and(|e| {
                    e.look.bg_file == look.bg_file && self.storage.exists(&look.bg_file)
                });
                if !keep_existing {
                    match self.storage.clone_file(&look.bg_file) {
                        Some(cloned) => look.bg_file = cloned,
                        None => reset_bg_to_liquid(&mut look),
                    }
                }
            }
        } else {
            clear_bg_file_fields(&mut look);
        }

        let now = now_ms();
        let workshop_id = match input.workshop_id {
            Some(wid) if is_valid_workshop_id(&wid) => Some(wid),
            Some(_) => None,
            None => existing.as_ref().and_then(|e| e.workshop_id.clone()),
        };

        let saved = LocalTheme {
            id: existing
                .as_ref()
                .map_or_else(random_hex_id, |e| e.id.clone()),
            name,
            look,
            created: existing.as_ref().map_or(now, |e| e.created),
            updated: now,
            workshop_id,
        };

        let next = if let Some(prev) = existing {
            themes
                .into_iter()
                .map(|t| if t.id == prev.id { saved.clone() } else { t })
                .collect()
        } else {
            let mut list = Vec::with_capacity(themes.len() + 1);
            list.push(saved);
            list.extend(themes);
            list
        };

        self.file.update(|state| state.themes = next);
        self.file.flush();
        self.storage.drop_unused(&self.protected_backgrounds());
        Ok(self.list())
    }

    /// Deletes a saved local theme by ID, flushes immediately, and drops unused backgrounds.
    pub fn delete(&self, id: &str) -> Result<Vec<LocalTheme>, LibraryError> {
        let themes = self.list();
        if !themes.iter().any(|t| t.id == id) {
            return Err(LibraryError::NotFound("Local theme not found".to_string()));
        }
        let next: Vec<LocalTheme> = themes.into_iter().filter(|t| t.id != id).collect();
        self.file.update(|state| state.themes = next);
        self.file.flush();
        self.storage.drop_unused(&self.protected_backgrounds());
        Ok(self.list())
    }

    /// Returns a sanitized [`Look`] for the given theme ID, falling back to liquid if its
    /// background file is missing.
    pub fn apply(&self, id: &str) -> Result<Look, LibraryError> {
        let theme = self
            .list()
            .into_iter()
            .find(|t| t.id == id)
            .ok_or_else(|| LibraryError::NotFound("Local theme not found".to_string()))?;
        let mut look = clean_look(theme.look);
        if look.bg == BackgroundKind::File
            && (look.bg_file.is_empty() || !self.storage.exists(&look.bg_file))
        {
            reset_bg_to_liquid(&mut look);
        }
        Ok(look)
    }

    /// Flushes pending writes to disk immediately.
    pub fn flush(&self) {
        self.file.flush();
    }
}

fn clamp_int(n: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if n.is_finite() {
        n.round().clamp(min, max)
    } else {
        fallback
    }
}

fn is_hex_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

fn is_steam_id(value: &str) -> bool {
    (5..=15).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_workshop_id(value: &str) -> bool {
    (6..=32).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_safe_bg_file(name: &str) -> bool {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains(':')
        || name.contains('\0')
    {
        return false;
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return false,
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return false;
    }
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() {
        return false;
    }
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "mp4" | "webm"
    )
}

fn clear_bg_file_fields(look: &mut Look) {
    look.bg_file.clear();
    look.bg_file_type = BgFileType::None;
    look.bg_source = Some(BgSource::None);
    look.steam_workshop_id = Some(String::new());
}

fn reset_bg_to_liquid(look: &mut Look) {
    look.bg = BackgroundKind::Liquid;
    clear_bg_file_fields(look);
}

fn clean_look(raw: Look) -> Look {
    let d = Look::default();
    let steam_workshop_id = raw
        .steam_workshop_id
        .filter(|id| is_steam_id(id))
        .unwrap_or_default();
    let accent = if is_hex_color(&raw.accent) {
        raw.accent
    } else {
        String::new()
    };
    let surface = if is_hex_color(&raw.surface) {
        raw.surface
    } else {
        String::new()
    };
    let (bg_file, bg_file_type) = if is_safe_bg_file(&raw.bg_file) {
        (raw.bg_file, raw.bg_file_type)
    } else {
        (String::new(), BgFileType::None)
    };
    Look {
        design: Design::Studio,
        bg: raw.bg,
        bg_file,
        bg_file_type,
        bg_source: Some(raw.bg_source.unwrap_or(BgSource::None)),
        steam_workshop_id: Some(steam_workshop_id),
        bg_blur: clamp_int(raw.bg_blur, 0.0, 40.0, d.bg_blur),
        bg_dim: clamp_int(raw.bg_dim, 0.0, 100.0, d.bg_dim),
        bg_react: clamp_int(raw.bg_react, 0.0, 100.0, d.bg_react),
        panel_opacity: clamp_int(raw.panel_opacity, 10.0, 100.0, d.panel_opacity),
        panel_blur: clamp_int(raw.panel_blur, 0.0, 60.0, d.panel_blur),
        lite: raw.lite,
        accent,
        surface,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::Mutex;

    use tempfile::tempdir;

    use super::*;

    struct MemoryBgStorage {
        files: Mutex<HashSet<String>>,
    }

    impl BackgroundStorage for MemoryBgStorage {
        fn exists(&self, file_name: &str) -> bool {
            self.files.lock().unwrap().contains(file_name)
        }

        fn clone_file(&self, file_name: &str) -> Option<String> {
            let mut files = self.files.lock().unwrap();
            if !files.contains(file_name) {
                return None;
            }
            let copy = format!("copy-{file_name}");
            files.insert(copy.clone());
            Some(copy)
        }

        fn drop_unused(&self, protected: &HashSet<String>) {
            self.files
                .lock()
                .unwrap()
                .retain(|name| protected.contains(name));
        }
    }

    #[test]
    fn saves_validates_applies_and_deletes_themes() {
        let dir = tempdir().unwrap();
        let mut initial = HashSet::new();
        initial.insert("wall.jpg".to_string());
        let storage = Arc::new(MemoryBgStorage {
            files: Mutex::new(initial),
        });
        let store = LocalThemesStore::with_storage(
            dir.path().join("local-themes.json"),
            storage,
            Arc::new(String::new),
        );

        let err = store.save(SaveThemeInput {
            id: None,
            name: "   ".to_string(),
            look: Look::default(),
            workshop_id: None,
        });
        assert!(matches!(err, Err(LibraryError::InvalidInput(_))));

        let look = Look {
            bg: BackgroundKind::File,
            bg_file: "wall.jpg".to_string(),
            bg_file_type: BgFileType::Image,
            bg_blur: 99.0,
            accent: "#ff00aa".to_string(),
            surface: "not-hex".to_string(),
            ..Look::default()
        };
        let list = store
            .save(SaveThemeInput {
                id: None,
                name: "Neon".to_string(),
                look,
                workshop_id: Some("ws_12345".to_string()),
            })
            .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].look.bg_file, "copy-wall.jpg");
        assert_eq!(list[0].look.bg_blur, 40.0);
        assert_eq!(list[0].look.accent, "#ff00aa");
        assert!(list[0].look.surface.is_empty());

        let applied = store.apply(&list[0].id).unwrap();
        assert_eq!(applied.bg, BackgroundKind::File);

        let remaining = store.delete(&list[0].id).unwrap();
        assert!(remaining.is_empty());
    }

    #[test]
    fn strips_unsafe_bg_file_names() {
        for bad in [
            "",
            "../../secrets.json",
            "C:foo.png",
            "sub/wall.png",
            "sub\\wall.png",
            "wall.png\0.jpg",
            "wall.exe",
            ".png",
            "bad name.png",
        ] {
            let cleaned = clean_look(Look {
                bg: BackgroundKind::File,
                bg_file: bad.to_string(),
                bg_file_type: BgFileType::Image,
                ..Look::default()
            });
            assert!(
                cleaned.bg_file.is_empty(),
                "expected {bad:?} to be stripped"
            );
            assert_eq!(
                cleaned.bg_file_type,
                BgFileType::None,
                "expected {bad:?} to clear bg_file_type"
            );
        }

        let valid = clean_look(Look {
            bg: BackgroundKind::File,
            bg_file: "wall_01-dark.WEBM".to_string(),
            bg_file_type: BgFileType::Video,
            ..Look::default()
        });
        assert_eq!(valid.bg_file, "wall_01-dark.WEBM");
        assert_eq!(valid.bg_file_type, BgFileType::Video);
    }
}
