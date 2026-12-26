//! External playlist and track importer supporting Yandex Music, Spotify, YouTube (Music),
//! VK playlist links, and plain-text `"Artist — Title"` lists.

pub mod parse;
pub mod sources;

pub use parse::{
    Source, YoutubeTitle, is_other_version, is_same_song, line_source, parse_import_input,
    spotify_title, with_version, youtube_title,
};
pub use sources::{
    IMPORT_LOOSE_S, IMPORT_TOLERANCE_S, ImportError, ImportServiceClient, MAX_ITEMS, VkListResult,
};
