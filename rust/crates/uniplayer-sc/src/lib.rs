//! SoundCloud `api-v2` provider, auth URL parsing, stream resolution, and offline demo provider.

pub mod alternatives;
pub mod auth_url;
pub mod client_id;
pub mod demo;
pub mod http;
pub mod mappers;
pub mod provider;
pub mod stream;

pub use alternatives::{AlternativeEntry, AlternativesCache, AlternativesStore};
pub use auth_url::{
    PROTOCOL, is_valid_token, matches_active_nonce, parse_flexible_token, parse_friend_from_args,
    parse_nonce_from_args, parse_token_from_args,
};
pub use client_id::{CachedClientId, ClientId, extract_client_id, extract_script_urls};
pub use demo::DemoProvider;
pub use http::{
    API_HOST, API_V2, CACHE_LIMIT, RequestAuth, RequestOptions, ScHttp, TokenGetter, TokenRenewer,
    is_datadome_challenge,
};
pub use mappers::{
    RawCollection, RawFormat, RawId, RawMedia, RawPlaylist, RawPublisherMetadata, RawTrack,
    RawTranscoding, RawUser, collection, is_playable, map_playlist, map_track, map_track_details,
    map_user, map_user_ref, parse_tag_list,
};
pub use provider::{AuthManager, SESSION_TOKEN_KEY, WebSessionProvider};
pub use stream::{is_preview_url, pick_download_transcoding, pick_transcoding, resolve_stream_url};
