//! Offline demo [`MusicProvider`] for testing, CI, and UI development without SoundCloud.
//!
//! 1:1 port of `src/main/demo.ts`. Generates 320 Cyrillic/Latin tracks, 9 playlists, SVG data-URL
//! covers, waveforms, DRM/preview substitutes, and a quiet 220 Hz WAV tone.

use std::f64::consts::PI;
use std::time::Duration;

use async_trait::async_trait;
use uniplayer_core::{CoreError, MusicProvider, SearchPage};
use uniplayer_types::{
    Page, Playability, Playlist, PlaylistRelation, QueueSource, Resolved, SearchKind, StreamInfo,
    StreamProtocol, Track, TrackDetails, User, UserIdOrMe, UserRef,
};

const WORDS: &[&str] = &[
    "ночной",
    "экспресс",
    "пыль",
    "на",
    "луне",
    "кислотный",
    "дождь",
    "звёзды",
    "над",
    "МКАДом",
    "midnight",
    "drive",
    "paper",
    "moon",
    "glass",
    "choir",
    "static",
    "bloom",
    "после",
    "полуночи",
    "серый",
    "шум",
    "low",
    "orbit",
];

const ARTISTS: &[&str] = &[
    "лунный кот",
    "серый шум",
    "Paper Moon",
    "skythemontage",
    "ночная смена",
    "Glass Choir",
    "Кислотный Двор",
];

const PLAYLIST_TITLES: &[&str] = &[
    "ночь в AE",
    "рендер-фон",
    "Midnight drive",
    "дождь",
    "glass choir",
    "пыль на луне",
    "slowed",
    "для монтажа",
    "утро",
];

const REUPLOAD_OFFSET: u64 = 100_000;

struct Lcg(u64);

impl Lcg {
    fn next_f64(&mut self) -> f64 {
        self.0 = (self.0.saturating_mul(16_807)) % 2_147_483_647;
        (self.0 as f64) / 2_147_483_647.0
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn generate_cover(seed: u64) -> String {
    let mut r = Lcg(seed.saturating_mul(7919).saturating_add(13));
    let _ = r.next_f64();
    let hue = ((seed as f64) * 137.508) as u64 % 360;
    let blob = |h: u64, s: u32, l: u32, rng: &mut Lcg| {
        let cx = 20.0 + rng.next_f64() * 60.0;
        let cy = 25.0 + rng.next_f64() * 55.0;
        let rx = 16.0 + rng.next_f64() * 22.0;
        let ry = 12.0 + rng.next_f64() * 18.0;
        let op = 0.6 + rng.next_f64() * 0.35;
        format!(
            r#"<ellipse cx="{cx:.1}" cy="{cy:.1}" rx="{rx:.1}" ry="{ry:.1}" fill="hsl({h} {s}% {l}%)" opacity="{op:.2}"/>"#
        )
    };
    let b1 = blob(hue, 60, 52, &mut r);
    let b2 = blob((hue + 25) % 360, 55, 38, &mut r);
    let b3 = blob((hue + 330) % 360, 65, 70, &mut r);
    let extra = match seed % 3 {
        0 => format!(
            r##"<rect y="68" width="100" height="32" fill="#000" opacity=".5"/><path d="M47 68a11 11 0 0 1 22 0z" fill="hsl({} 70% 72%)"/>"##,
            (hue + 30) % 360
        ),
        1 => {
            let mut paths = String::new();
            for i in 0..14u32 {
                let y = 18 + i * 5;
                let cy = 12.0 + f64::from(i) * 5.0 + r.next_f64() * 8.0;
                paths.push_str(&format!(
                    r##"<path d="M0 {y} Q 50 {cy:.1} 100 {y}" stroke="#fff" stroke-opacity=".14" fill="none" stroke-width=".5"/>"##
                ));
            }
            paths
        }
        _ => r##"<rect x="20" y="20" width="60" height="60" fill="none" stroke="#fff" stroke-opacity=".22" stroke-width=".6"/>"##.to_string(),
    };
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><radialGradient id="v" cx=".5" cy=".5" r=".75"><stop offset=".55" stop-opacity="0"/><stop offset="1" stop-opacity=".5"/></radialGradient><linearGradient id="d" x1="0" y1="0" x2=".3" y2="1"><stop offset="0" stop-color="hsl({hue} 45% 14%)"/><stop offset="1" stop-color="hsl({hue} 40% 5%)"/></linearGradient></defs><rect width="100" height="100" fill="url(#d)"/>{b1}{b2}{b3}{extra}<rect width="100" height="100" fill="url(#v)"/></svg>"#
    );
    format!(
        "data:image/svg+xml;base64,{}#-large.jpg",
        base64_encode(svg.as_bytes())
    )
}

fn generate_tone_wav_data_url(seconds: u32) -> String {
    let rate = 8_000u32;
    let samples = rate * seconds;
    let data_len = samples * 2;
    let mut buf = Vec::with_capacity((44 + data_len) as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_len).to_le_bytes());
    buf.extend_from_slice(b"WAVEfmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&rate.to_le_bytes());
    buf.extend_from_slice(&(rate * 2).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_len.to_le_bytes());
    let rate_f = f64::from(rate);
    for i in 0..samples {
        let t = f64::from(i) / rate_f;
        let sample = ((2.0 * PI * 220.0 * t).sin() * 1800.0 * (0.6 + 0.4 * t.sin())).round() as i16;
        buf.extend_from_slice(&sample.to_le_bytes());
    }
    format!("data:audio/wav;base64,{}", base64_encode(&buf))
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn make_me() -> User {
    User {
        id: 1,
        username: "sky".to_string(),
        permalink: "skythemontage".to_string(),
        permalink_url: "https://soundcloud.com/skythemontage".to_string(),
        avatar_url: None,
        city: Some("Moscow".to_string()),
        followers: Some(1234),
        track_count: Some(12),
        likes_count: Some(320),
        playlist_count: Some(9),
        followings_count: Some(ARTISTS.len() as u64),
    }
}

fn make_track(i: usize) -> Track {
    let mut r = Lcg((i as u64) + 11);
    let count = 1 + (r.next_f64() * 4.0) as usize;
    let title = if i == 2 {
        "Очень длинное название трека, которое точно не поместится в плеер (slowed + reverb remix)"
            .to_string()
    } else {
        let parts: Vec<&str> = (0..count)
            .map(|_| {
                let idx = (r.next_f64() * (WORDS.len() as f64)) as usize % WORDS.len();
                WORDS[idx]
            })
            .collect();
        capitalize_first(&parts.join(" "))
    };
    let playability = if i % 23 == 7 {
        Playability::Drm
    } else if i % 31 == 5 {
        Playability::Preview
    } else {
        Playability::Ok
    };
    let artist = ARTISTS[i % ARTISTS.len()];
    let duration_ms = 95_000 + (r.next_f64() * 200_000.0) as u64;
    let artwork_url = if i % 9 == 4 {
        None
    } else {
        Some(generate_cover(i as u64))
    };
    Track {
        id: 1000 + i as u64,
        title,
        artist: artist.to_string(),
        user: UserRef {
            id: 10 + (i % ARTISTS.len()) as u64,
            username: artist.to_string(),
            permalink_url: "https://soundcloud.com/demo".to_string(),
        },
        duration_ms,
        artwork_url,
        waveform_url: Some(format!("https://wave.sndcdn.com/demo-{i}_m.json")),
        permalink_url: "https://soundcloud.com/demo".to_string(),
        playability,
        genre: None,
        tags: None,
        plays: None,
        likes: None,
    }
}

fn make_playlists() -> Vec<Playlist> {
    PLAYLIST_TITLES
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let own = i % 3 != 0;
            let track_count = 20 + (i as u64) * 7;
            Playlist {
                id: (500 + i).to_string(),
                title: (*title).to_string(),
                user: UserRef {
                    id: if own { 1 } else { 12 },
                    username: if own {
                        "sky".to_string()
                    } else {
                        "Paper Moon".to_string()
                    },
                    permalink_url: "https://soundcloud.com/demo".to_string(),
                },
                artwork_url: if i == 5 {
                    None
                } else {
                    Some(generate_cover(100 + i as u64))
                },
                track_count,
                duration_ms: track_count * 180_000,
                permalink_url: "https://soundcloud.com/demo".to_string(),
                is_album: i == 4,
                relation: Some(if own {
                    PlaylistRelation::Own
                } else {
                    PlaylistRelation::Liked
                }),
                release_date: Some("2025-10-31T00:00:00Z".to_string()),
                genre: None,
            }
        })
        .collect()
}

fn paginate<T: Clone>(list: &[T], cursor: Option<&str>, size: usize) -> Page<T> {
    let offset = cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0);
    let end = offset.saturating_add(size).min(list.len());
    let items = if offset < list.len() {
        list[offset..end].to_vec()
    } else {
        Vec::new()
    };
    let next = (end < list.len()).then(|| end.to_string());
    Page { items, next }
}

/// Offline stand-in implementing [`MusicProvider`] with synthetic tracks, playlists, and audio.
pub struct DemoProvider {
    me: User,
    likes: Vec<Track>,
    playlists: Vec<Playlist>,
    wav_data_url: String,
    delay: Duration,
}

impl Default for DemoProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl DemoProvider {
    /// Creates a new `DemoProvider` with zero artificial latency (ideal for CI and unit tests).
    #[must_use]
    pub fn new() -> Self {
        Self::with_delay(Duration::ZERO)
    }

    /// Creates a new `DemoProvider` that sleeps `delay` on paged requests to mimic network latency.
    #[must_use]
    pub fn with_delay(delay: Duration) -> Self {
        Self {
            me: make_me(),
            likes: (0..320).map(make_track).collect(),
            playlists: make_playlists(),
            wav_data_url: generate_tone_wav_data_url(30),
            delay,
        }
    }

    async fn wait(&self) {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
    }

    fn reupload(&self, id: u64) -> Option<Track> {
        let orig_id = id.checked_sub(REUPLOAD_OFFSET)?;
        let orig = self.likes.iter().find(|t| t.id == orig_id)?;
        let mut alt = orig.clone();
        alt.id = id;
        alt.user = UserRef {
            id: 99,
            username: "reupload fan".to_string(),
            permalink_url: "https://soundcloud.com/demo".to_string(),
        };
        alt.playability = Playability::Ok;
        alt.duration_ms = alt.duration_ms.saturating_add(800);
        Some(alt)
    }
}

#[async_trait]
impl MusicProvider for DemoProvider {
    async fn get_me(&self) -> Result<Option<User>, CoreError> {
        self.wait().await;
        Ok(Some(self.me.clone()))
    }

    async fn get_likes(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        self.wait().await;
        Ok(paginate(&self.likes, cursor, 50))
    }

    async fn get_playlists(&self, cursor: Option<&str>) -> Result<Page<Playlist>, CoreError> {
        self.wait().await;
        Ok(paginate(&self.playlists, cursor, 50))
    }

    async fn get_playlist(&self, id: &str) -> Result<Playlist, CoreError> {
        self.playlists
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(id.to_string()))
    }

    async fn get_playlist_tracks(
        &self,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.wait().await;
        let playlist = self.playlists.iter().find(|p| p.id == id);
        let start = id
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(500))
            .unwrap_or(0);
        let count = playlist.map(|p| p.track_count as usize).unwrap_or(0);
        let end = start.saturating_add(count).min(self.likes.len());
        let slice = if start < self.likes.len() {
            &self.likes[start..end]
        } else {
            &[]
        };
        Ok(paginate(slice, cursor, 50))
    }

    async fn get_user(&self, id: u64) -> Result<User, CoreError> {
        let mut user = self.me.clone();
        user.id = id;
        user.username = ARTISTS[(id as usize) % ARTISTS.len()].to_string();
        Ok(user)
    }

    async fn get_user_likes(
        &self,
        _user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.wait().await;
        let slice = self.likes.get(40..).unwrap_or(&[]);
        Ok(paginate(slice, cursor, 50))
    }

    async fn get_user_tracks(
        &self,
        _user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.wait().await;
        let slice = self.likes.get(100..160).unwrap_or(&[]);
        Ok(paginate(slice, cursor, 50))
    }

    async fn get_feed(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        self.wait().await;
        let slice = self.likes.get(40..140).unwrap_or(&[]);
        Ok(paginate(slice, cursor, 50))
    }

    async fn get_user_playlists(
        &self,
        _user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Playlist>, CoreError> {
        self.wait().await;
        let slice = self.playlists.get(2..).unwrap_or(&[]);
        Ok(paginate(slice, cursor, 50))
    }

    async fn get_followings(
        &self,
        _user_id: UserIdOrMe,
        cursor: Option<&str>,
    ) -> Result<Page<User>, CoreError> {
        self.wait().await;
        let users: Vec<User> = ARTISTS
            .iter()
            .enumerate()
            .map(|(i, artist)| User {
                id: 10 + i as u64,
                username: (*artist).to_string(),
                permalink: "demo".to_string(),
                permalink_url: "https://soundcloud.com/demo".to_string(),
                avatar_url: Some(generate_cover(40 + i as u64)),
                city: None,
                followers: Some(120 * (i as u64 + 3)),
                track_count: Some(8 + i as u64),
                likes_count: None,
                playlist_count: None,
                followings_count: None,
            })
            .collect();
        Ok(paginate(&users, cursor, 50))
    }

    async fn resolve(&self, _url: &str) -> Result<Resolved, CoreError> {
        let mut user = self.me.clone();
        user.id = 12;
        user.username = "Paper Moon".to_string();
        Ok(Resolved::User { user })
    }

    async fn get_tracks(&self, ids: &[u64]) -> Result<Vec<Track>, CoreError> {
        let mut out = Vec::new();
        for &id in ids {
            if let Some(track) = self
                .likes
                .iter()
                .find(|t| t.id == id)
                .cloned()
                .or_else(|| self.reupload(id))
            {
                out.push(track);
            }
        }
        Ok(out)
    }

    async fn get_source_ids(&self, source: &QueueSource) -> Result<Vec<u64>, CoreError> {
        let ids = match source {
            QueueSource::Playlist { playlist_id, .. } => {
                let playlist = self.playlists.iter().find(|p| &p.id == playlist_id);
                let start = playlist_id
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(500))
                    .unwrap_or(0);
                let count = playlist.map(|p| p.track_count as usize).unwrap_or(0);
                let end = start.saturating_add(count).min(self.likes.len());
                if start < self.likes.len() {
                    self.likes[start..end].iter().map(|t| t.id).collect()
                } else {
                    Vec::new()
                }
            }
            QueueSource::Likes { user_id, .. } => match user_id {
                UserIdOrMe::Me => self.likes.iter().map(|t| t.id).collect(),
                UserIdOrMe::Id(_) => self
                    .likes
                    .get(40..)
                    .unwrap_or(&[])
                    .iter()
                    .map(|t| t.id)
                    .collect(),
            },
            QueueSource::UserTracks { .. } => self
                .likes
                .get(100..160)
                .unwrap_or(&[])
                .iter()
                .map(|t| t.id)
                .collect(),
            QueueSource::Search { .. }
            | QueueSource::Feed { .. }
            | QueueSource::Station { .. }
            | QueueSource::Static => Vec::new(),
        };
        Ok(ids)
    }

    async fn get_track_details(&self, track_id: u64) -> Result<TrackDetails, CoreError> {
        let track = self
            .likes
            .iter()
            .find(|t| t.id == track_id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound("demo".to_string()))?;
        Ok(TrackDetails {
            track,
            plays: Some(12_345),
            likes: Some(321),
            reposts: Some(12),
            comments: Some(4),
            genre: Some("Witch house".to_string()),
            created_at: Some("2025-10-31T00:00:00Z".to_string()),
            release_date: None,
            label: None,
            description: Some("Демо-описание трека. Вторая строка.".to_string()),
            tags: vec!["night".to_string(), "ae".to_string(), "slowed".to_string()],
        })
    }

    async fn get_alternatives(&self, track_id: u64, _deep: bool) -> Result<Vec<Track>, CoreError> {
        let orig = self.likes.iter().find(|t| t.id == track_id);
        if let Some(t) = orig {
            if t.playability != Playability::Ok {
                if let Some(alt) = self.reupload(track_id.saturating_add(REUPLOAD_OFFSET)) {
                    return Ok(vec![alt]);
                }
            }
        }
        Ok(Vec::new())
    }

    async fn get_related(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        Ok(self
            .likes
            .iter()
            .filter(|t| t.id != track_id)
            .skip(200)
            .take(20)
            .cloned()
            .collect())
    }

    async fn get_track_station(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        Ok(self
            .likes
            .iter()
            .filter(|t| t.id != track_id)
            .skip(210)
            .take(20)
            .cloned()
            .collect())
    }

    async fn search(
        &self,
        query: &str,
        kind: SearchKind,
        cursor: Option<&str>,
    ) -> Result<SearchPage, CoreError> {
        self.wait().await;
        let q = query.to_lowercase();
        match kind {
            SearchKind::Tracks => {
                let hits: Vec<Track> = self
                    .likes
                    .iter()
                    .filter(|t| {
                        t.title.to_lowercase().contains(&q) || t.artist.to_lowercase().contains(&q)
                    })
                    .cloned()
                    .collect();
                Ok(SearchPage::Tracks(paginate(&hits, cursor, 30)))
            }
            SearchKind::Playlists => {
                let hits: Vec<Playlist> = self
                    .playlists
                    .iter()
                    .filter(|p| p.title.to_lowercase().contains(&q))
                    .cloned()
                    .collect();
                Ok(SearchPage::Playlists(paginate(&hits, cursor, 30)))
            }
            SearchKind::Users => {
                let hits: Vec<User> = ARTISTS
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| a.to_lowercase().contains(&q))
                    .map(|(i, a)| User {
                        id: 10 + i as u64,
                        username: (*a).to_string(),
                        permalink: "demo".to_string(),
                        permalink_url: "https://soundcloud.com/demo".to_string(),
                        avatar_url: Some(generate_cover(40 + i as u64)),
                        city: None,
                        followers: Some(120 * (i as u64 + 3)),
                        track_count: Some(8 + i as u64),
                        likes_count: None,
                        playlist_count: None,
                        followings_count: None,
                    })
                    .collect();
                Ok(SearchPage::Users(paginate(&hits, cursor, 30)))
            }
        }
    }

    async fn search_suggestions(&self, query: &str) -> Result<Vec<String>, CoreError> {
        let q = query.to_lowercase();
        Ok(WORDS
            .iter()
            .filter(|w| w.to_lowercase().starts_with(&q))
            .take(8)
            .map(|w| (*w).to_string())
            .collect())
    }

    async fn get_stream_url(&self, track_id: u64) -> Result<StreamInfo, CoreError> {
        if self
            .likes
            .iter()
            .find(|t| t.id == track_id)
            .is_some_and(|t| t.playability == Playability::Drm)
        {
            return Err(CoreError::Unavailable("demo drm".to_string()));
        }
        Ok(StreamInfo {
            url: self.wav_data_url.clone(),
            protocol: StreamProtocol::Progressive,
            mime: "audio/wav".to_string(),
            snipped: false,
        })
    }

    async fn get_waveform(&self, url: &str) -> Result<Vec<f32>, CoreError> {
        let seed = url
            .split("demo-")
            .nth(1)
            .and_then(|s| s.split('_').next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(1);
        let mut r = Lcg(seed.saturating_add(5));
        let samples = (0..1800)
            .map(|i| {
                let base =
                    0.25 + 0.45 * ((i as f64) / 60.0).sin().abs() * (0.6 + r.next_f64() * 0.4);
                let boost = if (900..1300).contains(&i) { 0.2 } else { 0.0 };
                (base + boost).min(1.0) as f32
            })
            .collect();
        Ok(samples)
    }

    async fn get_liked_ids(&self, _refresh: bool) -> Result<Vec<u64>, CoreError> {
        Ok(self.likes.iter().map(|t| t.id).collect())
    }

    async fn like(&self, _track_id: u64) -> Result<(), CoreError> {
        Ok(())
    }

    async fn unlike(&self, _track_id: u64) -> Result<(), CoreError> {
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn demo_provider_serves_likes_playlists_and_alternatives() {
        let demo = DemoProvider::new();
        let me = demo.get_me().await.unwrap().unwrap();
        assert_eq!(me.username, "sky");

        let page1 = demo.get_likes(None).await.unwrap();
        assert_eq!(page1.items.len(), 50);
        assert_eq!(page1.next.as_deref(), Some("50"));

        let drm_id = page1
            .items
            .iter()
            .find(|t| t.playability == Playability::Drm)
            .unwrap()
            .id;
        assert!(demo.get_stream_url(drm_id).await.is_err());
        let alts = demo.get_alternatives(drm_id, false).await.unwrap();
        assert_eq!(alts.len(), 1);
        assert_eq!(alts[0].playability, Playability::Ok);
        let stream = demo.get_stream_url(alts[0].id).await.unwrap();
        assert!(stream.url.starts_with("data:audio/wav;base64,"));
    }
}
