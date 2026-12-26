//! Track matching by text normalization, version detection, and waveform similarity.
//!
//! Used to find a playable copy of a track that SoundCloud only streams with DRM or as a
//! 30-second preview. Mirrors `src/main/soundcloud/match.ts`.

mod rank;
mod text;
mod wave;

use serde::{Deserialize, Serialize};
use uniplayer_types::{Playability, Track};

pub use rank::{
    consensus_matches, rank_by_sound, rank_candidates, shortlist, sound_score, strict_text_score,
    text_score,
};
pub use text::{
    by_artist, extra_words, normalize, primary_artist, repair_mojibake, search_queries,
    title_overlap, version_marks,
};
pub use wave::{DEFAULT_MAX_SHIFT_MS, WaveFit, wave_fit, wave_similarity};

/// Ruleset version; bump when matching behavior changes so cached answers are invalidated.
pub const MATCH_VERSION: u32 = 9;

/// Search result candidate evaluated against a target track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    /// Numeric track identifier.
    pub id: u64,
    /// Upload title.
    pub title: String,
    /// Credited artist string (publisher metadata).
    pub artist: String,
    /// Uploader display name.
    pub uploader: String,
    /// Upload duration in milliseconds.
    pub duration_ms: u64,
    /// Whether the provider marks this upload as a shortened preview.
    #[serde(default)]
    pub snipped: bool,
}

impl From<&Track> for Candidate {
    fn from(track: &Track) -> Self {
        Self {
            id: track.id,
            title: track.title.clone(),
            artist: track.artist.clone(),
            uploader: track.user.username.clone(),
            duration_ms: track.duration_ms,
            snipped: track.playability == Playability::Preview,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use uniplayer_types::UserRef;

    fn original() -> Candidate {
        Candidate {
            id: 0,
            title: "Midnight (Official Audio) [feat. Someone]".to_owned(),
            artist: "Paper Moon".to_owned(),
            uploader: "Paper Moon Official".to_owned(),
            duration_ms: 187_000,
            snipped: true,
        }
    }

    fn cand(id: u64, title: &str, uploader: &str, duration_ms: u64) -> Candidate {
        Candidate {
            id,
            title: title.to_owned(),
            artist: String::new(),
            uploader: uploader.to_owned(),
            duration_ms,
            snipped: false,
        }
    }

    fn sine(n: usize, period: f64, phase: f64) -> Vec<f64> {
        (0..n)
            .map(|i| {
                let x = i as f64 + phase;
                60.0 + 30.0 * (x / period).sin() + 10.0 * (x / (period / 7.0)).sin()
            })
            .collect()
    }

    #[test]
    fn from_track_populates_candidate() {
        let track = Track {
            id: 42,
            title: "Night".to_owned(),
            artist: "Artist".to_owned(),
            user: UserRef {
                id: 7,
                username: "Uploader".to_owned(),
                permalink_url: "https://soundcloud.com/uploader".to_owned(),
            },
            duration_ms: 120_000,
            artwork_url: None,
            waveform_url: None,
            permalink_url: "https://soundcloud.com/uploader/night".to_owned(),
            playability: Playability::Preview,
            genre: None,
            tags: None,
            plays: None,
            likes: None,
        };
        let c = Candidate::from(&track);
        assert_eq!(c.id, 42);
        assert_eq!(c.uploader, "Uploader");
        assert!(c.snipped);
    }

    #[test]
    fn normalize_drops_brackets_and_featurings() {
        assert_eq!(
            normalize("Midnight (Official Audio) [feat. Someone]"),
            "midnight"
        );
        assert_eq!(normalize("ЗВЁЗДЫ — над МКАДом!!"), "звезды над мкадом");
        assert_eq!(normalize("CAN'T SAY"), "cant say");
    }

    #[test]
    fn mojibake_cp850_and_cp1252_repaired() {
        assert_eq!(
            repair_mojibake("[ðƒð╗ð░Ðéð©ð¢ð░] ðæð░ð¢ð┤ð░ð¢ð░"),
            "[Платина] Бандана"
        );
        assert_eq!(repair_mojibake("ÐŸÐ»Ð°Ñ‚Ð¸Ð½Ð°"), "Платина");
        assert_eq!(repair_mojibake("Café del Mar"), "Café del Mar");
        assert_eq!(
            normalize("ðæð░ð¢ð┤ð░ð¢ð░ [prod. By Dee Dizzyin].mp3"),
            "бандана mp3"
        );
    }

    #[test]
    fn version_marks_latin_cyrillic_and_boundaries() {
        let mut marks: Vec<String> = version_marks("Midnight (slowed + reverb)")
            .into_iter()
            .collect();
        marks.sort();
        assert_eq!(marks, vec!["reverb", "slowed"]);
        assert!(version_marks("Midnight").is_empty());
        assert!(version_marks("Livewire").is_empty());
        assert!(version_marks("Strobe (Original Mix)").is_empty());

        // Glued to CJK characters still counts.
        assert!(version_marks("Kendrick Lamar - HUMBLE.(福岡の社畜Remix)").contains("remix"));
        // After a featuring still counts.
        assert!(
            version_marks("Rockstar-Dababy ft Roddy Ricch Instrumental|Prod by AP X h4rrye)")
                .contains("instrumental")
        );
        assert!(version_marks("Lil Peep - Save That Shit [Bass Boost]").contains("boost"));
        // Cyrillic version marks.
        assert!(version_marks("Песня (замедленная)").contains("замедленная"));
        assert!(version_marks("Трек на русском").contains("на русском"));
        assert!(version_marks("Хит (кавер)").contains("кавер"));
        assert!(version_marks("Beat (минус)").contains("минус"));
    }

    #[test]
    fn primary_artist_and_queries() {
        assert_eq!(primary_artist("Drake, Don Toliver, Yebba"), "Drake");
        assert_eq!(primary_artist("Future x Metro Boomin"), "Future");
        assert_eq!(primary_artist("Tyler, The Creator"), "Tyler");

        assert_eq!(
            search_queries("Type Shit", "Future, Metro Boomin"),
            vec![
                "future metro boomin type shit",
                "future type shit",
                "type shit"
            ]
        );
        let o = original();
        assert_eq!(
            search_queries(&o.title, &o.artist),
            vec!["paper moon midnight", "midnight feat someone", "midnight"]
        );
    }

    #[test]
    fn text_and_strict_text_scoring() {
        let o = original();
        let good = cand(1, "Paper Moon - Midnight", "random fan", 187_500);
        assert!(strict_text_score(&o.title, &o.artist, o.duration_ms, &good, 3.0) > 0.55);

        let wrong_len = cand(1, "Paper Moon - Midnight", "random fan", 191_000);
        assert_eq!(
            strict_text_score(&o.title, &o.artist, o.duration_ms, &wrong_len, 3.0),
            0.0
        );

        for bad_title in [
            "Paper Moon - Midnight (slowed + reverb)",
            "Midnight (Paper Moon remix)",
            "Paper Moon - Midnight sped up",
            "Glass Choir - Static Bloom",
        ] {
            let bad = cand(1, bad_title, "random fan", 187_500);
            assert_eq!(
                strict_text_score(&o.title, &o.artist, o.duration_ms, &bad, 3.0),
                0.0
            );
        }

        // Same version word as the original passes.
        assert!(
            strict_text_score(
                "Midnight (DJ Remix)",
                &o.artist,
                o.duration_ms,
                &cand(1, "Paper Moon - Midnight (DJ Remix)", "random fan", 187_500),
                3.0
            ) > 0.0
        );
    }

    #[test]
    fn real_world_false_and_true_matches() {
        // Rejections.
        assert_eq!(
            strict_text_score(
                "Cold Shoulder",
                "Drake, Don Toliver, Yebba",
                235_000,
                &cand(
                    9,
                    "Cold Shoulder Screw FOMO (5IV0 PITCHDOWNRADIO)",
                    "PITCHDOWNRADIO",
                    234_000
                ),
                3.0
            ),
            0.0
        );
        assert_eq!(
            strict_text_score(
                "lovely",
                "Billie Eilish, Khalid",
                202_000,
                &cand(
                    9,
                    "Руслан Утюг Lovely Billie Eilish, Khalid На Русском",
                    "aloe13",
                    201_000
                ),
                3.0
            ),
            0.0
        );
        assert_eq!(
            strict_text_score(
                "EARFQUAKE",
                "Tyler, The Creator",
                190_000,
                &cand(
                    9,
                    "Tyler, The Creator - EARFQUAKE Instumental",
                    "Instrumental Archives",
                    190_000
                ),
                3.0
            ),
            0.0
        );
        assert_eq!(
            strict_text_score(
                "Type Shit",
                "Future, Metro Boomin, Travis Scott, Playboi Carti",
                228_000,
                &cand(
                    9,
                    "Future x Metro Boomin x Travis Scott x Playboi Carti - Type Shit (Prod. Edwards Broz)",
                    "Edwards Broz",
                    226_000
                ),
                3.0
            ),
            0.0
        );
        assert_eq!(
            strict_text_score(
                "Stressed Out",
                "twenty one pilots",
                202_000,
                &cand(
                    9,
                    "Twenty One Pilots - Stressed Out V 2Pac - Pain",
                    "Jamie Gos",
                    201_000
                ),
                3.0
            ),
            0.0
        );
        assert_eq!(
            strict_text_score(
                "DNA.",
                "Kendrick Lamar",
                177_000,
                &cand(9, "DNA(DubEdit) - KENDRICK LAMAR", "Playlist Dr.", 177_000),
                3.0
            ),
            0.0
        );
        assert_eq!(
            strict_text_score(
                "HUMBLE.",
                "Kendrick Lamar",
                177_000,
                &cand(
                    9,
                    "Kendrick Lamar - HUMBLE.(福岡の社畜Remix)",
                    "福岡の社畜",
                    177_000
                ),
                3.0
            ),
            0.0
        );

        // Good matches.
        assert!(
            strict_text_score(
                "Клетка",
                "Molchat Doma",
                284_000,
                &cand(9, "клетка", "Molchat Doma", 284_000),
                3.0
            ) > 0.0
        );
        assert!(
            strict_text_score(
                "NOKIA",
                "Drake",
                241_000,
                &cand(
                    9,
                    "PARTYNEXTDOOR___DRAKE_-_NOKIA",
                    "PartyNextDoor_Drake Music",
                    241_000
                ),
                3.0
            ) > 0.0
        );
        assert!(
            strict_text_score(
                "CAN'T SAY",
                "Travis Scott",
                198_000,
                &cand(
                    9,
                    "CAN’T SAY (With Travis Scott & Don Toliver)",
                    "Global Rub",
                    196_000
                ),
                3.0
            ) > 0.0
        );
        assert!(by_artist(
            &cand(2, "Midnight", "Paper Moon", 187_000),
            "Paper Moon"
        ));
    }

    #[test]
    fn extra_words_and_overlap() {
        assert_eq!(title_overlap("Paper Moon Night", "Night Moon"), 2.0 / 3.0);
        assert_eq!(
            extra_words("Quebec", "Drake", "Drake - FOMO Quebec FULL SONG HQ"),
            vec!["fomo"]
        );
    }

    #[test]
    fn wave_similarity_and_sound_scoring() {
        let a = sine(1800, 40.0, 0.0);
        assert!(wave_similarity(&a, 180_000, &a, 180_000) > 0.99);

        let mut late = vec![0.0; 10];
        late.extend_from_slice(&a);
        assert!(wave_similarity(&a, 180_000, &late, 181_000) > 0.95);
        assert!(wave_similarity(&a, 180_000, &sine(1800, 13.0, 500.0), 180_000) < 0.5);

        let reupload = cand(
            1,
            "red eyes (here with me)",
            "overtonight unreleased",
            152_000,
        );
        assert!(
            sound_score(
                "red eyes",
                "overtonight throwaways, overtonight",
                152_000,
                &a,
                &reupload,
                &a,
                3.0
            ) > 0.0
        );
        assert_eq!(
            sound_score(
                "red eyes",
                "overtonight throwaways, overtonight",
                152_000,
                &a,
                &reupload,
                &sine(1800, 13.0, 500.0),
                3.0
            ),
            0.0
        );
        let inst = cand(
            2,
            "red eyes instrumental",
            "overtonight unreleased",
            152_000,
        );
        assert_eq!(
            sound_score(
                "red eyes",
                "overtonight throwaways, overtonight",
                152_000,
                &a,
                &inst,
                &a,
                3.0
            ),
            0.0
        );
    }

    #[test]
    fn ranking_shortlist_and_consensus() {
        let o = original();
        let fan = cand(1, "Paper Moon - Midnight", "fan", 187_500);
        let artist = cand(2, "Midnight", "Paper Moon", 187_500);
        let ranked = rank_candidates(
            &o.title,
            &o.artist,
            o.duration_ms,
            &[fan.clone(), artist.clone()],
            3.0,
        );
        assert_eq!(ranked.first().map(|c| c.id), Some(2));

        let short = shortlist(&o.title, &o.artist, o.duration_ms, &[fan, artist], 3.0, 1);
        assert_eq!(short.len(), 1);
        assert_eq!(short.first().map(|c| c.id), Some(2));

        let wave = sine(1800, 40.0, 0.0);
        let pair = vec![
            (
                cand(1, "DJ Babyboi - Runaway", "micheal2106", 288_000),
                wave.clone(),
            ),
            (cand(2, "Tr12 - Runaway", "Buklon", 288_000), wave.clone()),
        ];
        let matched = consensus_matches("Runaway", "DJ Babyboi", 288_000, &pair, 3.0);
        assert_eq!(matched.iter().map(|c| c.id).collect::<Vec<_>>(), vec![1]);
        assert!(consensus_matches("Runaway", "DJ Babyboi", 288_000, &pair[..1], 3.0).is_empty());

        let too_long = vec![
            (
                cand(1, "DJ Babyboi - Runaway", "micheal2106", 290_000),
                wave.clone(),
            ),
            (cand(2, "Tr12 - Runaway", "Buklon", 290_000), wave.clone()),
        ];
        assert!(consensus_matches("Runaway", "DJ Babyboi", 288_000, &too_long, 3.0).is_empty());

        let by_sound = rank_by_sound(
            "red eyes",
            "overtonight throwaways, overtonight",
            152_000,
            &wave,
            &[
                (
                    cand(1, "red eyes", "overtonight", 152_000),
                    sine(1800, 13.0, 500.0),
                ),
                (
                    cand(
                        2,
                        "red eyes (here with me)",
                        "overtonight unreleased",
                        152_000,
                    ),
                    wave.clone(),
                ),
            ],
            3.0,
        );
        assert_eq!(by_sound.iter().map(|c| c.id).collect::<Vec<_>>(), vec![2]);
    }
}
