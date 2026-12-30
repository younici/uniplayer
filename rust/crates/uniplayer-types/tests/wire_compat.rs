//! Wire-format compatibility and helper tests matching `src/shared/*.ts`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use uniplayer_types::*;

fn sample_user_ref() -> UserRef {
    UserRef {
        id: 42,
        username: "artist".to_string(),
        permalink_url: "https://soundcloud.com/artist".to_string(),
    }
}

fn sample_track() -> Track {
    Track {
        id: 1001,
        title: "Night Sky".to_string(),
        artist: "artist".to_string(),
        user: sample_user_ref(),
        duration_ms: 185_000,
        artwork_url: Some("https://i1.sndcdn.com/artworks-abc-large.jpg".to_string()),
        waveform_url: None,
        permalink_url: "https://soundcloud.com/artist/night-sky".to_string(),
        playability: Playability::Ok,
        genre: None,
        tags: None,
        plays: None,
        likes: None,
    }
}

#[test]
fn error_codes_match_exact_snake_case() {
    let cases = [
        (ErrorCode::Offline, "offline"),
        (ErrorCode::Unauthorized, "unauthorized"),
        (ErrorCode::RateLimited, "rate_limited"),
        (ErrorCode::ApiChanged, "api_changed"),
        (ErrorCode::NotFound, "not_found"),
        (ErrorCode::Unavailable, "unavailable"),
        (ErrorCode::Verify, "verify"),
        (ErrorCode::Subscription, "subscription"),
        (ErrorCode::DeviceLimitReached, "device_limit_reached"),
        (ErrorCode::AudioDevice, "audio_device"),
        (ErrorCode::Unknown, "unknown"),
    ];
    for (code, wire) in cases {
        let val = serde_json::to_value(code).unwrap();
        assert_eq!(val, Value::String(wire.to_string()));
        let back: ErrorCode = serde_json::from_value(val).unwrap();
        assert_eq!(back, code);
    }
}

#[test]
fn ipc_result_envelope_roundtrip_and_strictness() {
    let ok = IpcResult::Ok(json!({ "id": 1 }));
    let ok_json = serde_json::to_value(&ok).unwrap();
    assert_eq!(ok_json, json!({ "ok": true, "data": { "id": 1 } }));
    // Reversed field order still parses cleanly.
    let parsed_ok: IpcResult<Value> =
        serde_json::from_value(json!({ "data": { "id": 1 }, "ok": true })).unwrap();
    assert_eq!(parsed_ok, ok);

    let err: IpcResult<i32> = IpcResult::Err(AppErrorInfo::new(ErrorCode::Verify, "captcha"));
    let err_json = serde_json::to_value(&err).unwrap();
    assert_eq!(
        err_json,
        json!({ "ok": false, "error": { "code": "verify", "message": "captcha" } })
    );
    let parsed_err: IpcResult<i32> = serde_json::from_value(err_json).unwrap();
    assert_eq!(parsed_err, err);

    assert!(
        serde_json::from_value::<IpcResult<i32>>(
            json!({ "ok": true, "error": { "code": "unknown", "message": "x" } })
        )
        .is_err()
    );
    assert!(serde_json::from_value::<IpcResult<i32>>(json!({ "ok": false, "data": 1 })).is_err());
    assert!(serde_json::from_value::<IpcResult<i32>>(json!({ "ok": true })).is_err());

    // Void IPC payload `{ ok: true, data: null }`.
    let unit: IpcResult<()> = IpcResult::Ok(());
    assert_eq!(
        serde_json::to_value(&unit).unwrap(),
        json!({ "ok": true, "data": null })
    );
    assert_eq!(
        serde_json::from_value::<IpcResult<()>>(json!({ "ok": true, "data": null })).unwrap(),
        unit
    );
}

#[test]
fn track_null_vs_optional_fields() {
    let track = sample_track();
    let v = serde_json::to_value(&track).unwrap();
    let obj = v.as_object().unwrap();

    // `| null` fields must serialize explicitly as `null`.
    assert!(obj.contains_key("waveformUrl"));
    assert_eq!(obj.get("waveformUrl"), Some(&Value::Null));

    // `?` optional fields must be omitted when `None`.
    assert!(!obj.contains_key("genre"));
    assert!(!obj.contains_key("tags"));
    assert!(!obj.contains_key("plays"));
    assert!(!obj.contains_key("likes"));

    // Roundtrip with optional fields populated.
    let mut rich = track;
    rich.genre = Some("Electronic".to_string());
    rich.tags = Some(vec!["synth".to_string(), "chill".to_string()]);
    rich.plays = Some(999);
    rich.likes = Some(50);
    let rv = serde_json::to_value(&rich).unwrap();
    assert_eq!(rv["genre"], "Electronic");
    assert_eq!(rv["plays"], 999);
    let back: Track = serde_json::from_value(rv).unwrap();
    assert_eq!(back, rich);
}

#[test]
fn local_track_boundary() {
    assert_eq!(LOCAL_TRACK_BASE, 9_000_000_000_000_000);
    assert!(!is_local_track(LOCAL_TRACK_BASE - 1));
    assert!(is_local_track(LOCAL_TRACK_BASE));
    assert!(is_local_track(LOCAL_TRACK_BASE + 42));
}

#[test]
fn artwork_size_rewrite_matches_ts_regex() {
    assert_eq!(artwork(None, ArtworkSize::T500x500), None);
    assert_eq!(
        artwork(
            Some("https://i1.sndcdn.com/artworks-abc-large.jpg"),
            ArtworkSize::T500x500
        ),
        Some("https://i1.sndcdn.com/artworks-abc-t500x500.jpg".to_string())
    );
    assert_eq!(
        artwork(
            Some("https://i1.sndcdn.com/artworks-abc-t300x300.png"),
            ArtworkSize::T67x67
        ),
        Some("https://i1.sndcdn.com/artworks-abc-t67x67.png".to_string())
    );
    assert_eq!(
        artwork(
            Some("https://i1.sndcdn.com/artworks-abc-original.webp?v=1"),
            ArtworkSize::Large
        ),
        Some("https://i1.sndcdn.com/artworks-abc-large.webp?v=1".to_string())
    );
    // Replaces only first match like JS `.replace()`.
    assert_eq!(
        artwork(
            Some("https://example.com/a-small.jpg/b-large.png"),
            ArtworkSize::T300x300
        ),
        Some("https://example.com/a-t300x300.jpg/b-large.png".to_string())
    );
    // Leaves non-matching URLs untouched.
    assert_eq!(
        artwork(
            Some("https://example.com/cover.jpeg"),
            ArtworkSize::T500x500
        ),
        Some("https://example.com/cover.jpeg".to_string())
    );
}

#[test]
fn queue_source_and_user_id_or_me_wire_format() {
    let likes_me = QueueSource::Likes {
        user_id: UserIdOrMe::Me,
        cursor: None,
    };
    assert_eq!(
        serde_json::to_value(&likes_me).unwrap(),
        json!({ "kind": "likes", "userId": "me", "cursor": null })
    );
    assert_eq!(
        serde_json::from_value::<QueueSource>(
            json!({ "kind": "likes", "userId": "me", "cursor": null })
        )
        .unwrap(),
        likes_me
    );

    let likes_id = QueueSource::Likes {
        user_id: UserIdOrMe::Id(12345),
        cursor: Some("next-1".to_string()),
    };
    assert_eq!(
        serde_json::to_value(&likes_id).unwrap(),
        json!({ "kind": "likes", "userId": 12345, "cursor": "next-1" })
    );
    assert_eq!(
        serde_json::from_value::<QueueSource>(
            json!({ "kind": "likes", "userId": 12345, "cursor": "next-1" })
        )
        .unwrap(),
        likes_id
    );

    assert!(serde_json::from_value::<UserIdOrMe>(json!("other")).is_err());

    let pl = QueueSource::Playlist {
        playlist_id: "local-1".to_string(),
        cursor: None,
    };
    assert_eq!(
        serde_json::to_value(&pl).unwrap(),
        json!({ "kind": "playlist", "playlistId": "local-1", "cursor": null })
    );
    assert_eq!(
        serde_json::to_value(QueueSource::Static).unwrap(),
        json!({ "kind": "static" })
    );

    let station = QueueSource::Station { seed_id: 12345 };
    assert_eq!(
        serde_json::to_value(&station).unwrap(),
        json!({ "kind": "station", "seedId": 12345 })
    );
    assert_eq!(
        serde_json::from_value::<QueueSource>(json!({ "kind": "station", "seedId": 12345 }))
            .unwrap(),
        station
    );
}

#[test]
fn resolved_and_steam_wallpaper_wire_format() {
    let resolved = Resolved::Track {
        track: sample_track(),
    };
    let rv = serde_json::to_value(&resolved).unwrap();
    assert_eq!(rv["kind"], "track");
    assert_eq!(rv["track"]["id"], 1001);
    assert_eq!(serde_json::from_value::<Resolved>(rv).unwrap(), resolved);

    let found = SteamWallpaper::Found {
        id: "999".to_string(),
        title: "Space".to_string(),
        size_mb: 12.5,
        url: "scbg://import/999".to_string(),
    };
    let fv = serde_json::to_value(&found).unwrap();
    assert_eq!(
        fv,
        json!({ "found": true, "id": "999", "title": "Space", "sizeMb": 12.5, "url": "scbg://import/999" })
    );
    assert_eq!(serde_json::from_value::<SteamWallpaper>(fv).unwrap(), found);

    let missing = SteamWallpaper::NotFound {
        id: "999".to_string(),
        reason: SteamWallpaperReason::NotVideo,
    };
    let mv = serde_json::to_value(&missing).unwrap();
    assert_eq!(
        mv,
        json!({ "found": false, "id": "999", "reason": "not-video" })
    );
    assert_eq!(
        serde_json::from_value::<SteamWallpaper>(mv).unwrap(),
        missing
    );
}

#[test]
fn import_item_ref_rename_and_sync_result() {
    let item = ImportItem {
        title: String::new(),
        artist: String::new(),
        artist_alt: None,
        duration_ms: None,
        ref_id: Some("spotify:abc".to_string()),
    };
    let iv = serde_json::to_value(&item).unwrap();
    assert_eq!(
        iv,
        json!({ "title": "", "artist": "", "durationMs": null, "ref": "spotify:abc" })
    );
    assert_eq!(serde_json::from_value::<ImportItem>(iv).unwrap(), item);

    let fit = SyncResult::Fitted {
        scale: 1.02,
        shift: -0.5,
    };
    let fv = serde_json::to_value(&fit).unwrap();
    assert_eq!(fv, json!({ "scale": 1.02, "shift": -0.5 }));
    assert_eq!(serde_json::from_value::<SyncResult>(fv).unwrap(), fit);

    let lines = SyncResult::Lines {
        lines: vec![SyncedLine {
            t: 1.2,
            text: "hello".to_string(),
            words: None,
        }],
    };
    let lv = serde_json::to_value(&lines).unwrap();
    assert_eq!(lv, json!({ "lines": [{ "t": 1.2, "text": "hello" }] }));
    assert_eq!(serde_json::from_value::<SyncResult>(lv).unwrap(), lines);
}

#[test]
fn room_op_and_connect_command_wire_format() {
    let ready = RoomOp::Ready { track_id: 77 };
    assert_eq!(
        serde_json::to_value(&ready).unwrap(),
        json!({ "op": "ready", "trackId": 77 })
    );

    let hand_over = RoomOp::HandOver {
        to: "SKY-12345".to_string(),
    };
    assert_eq!(
        serde_json::to_value(&hand_over).unwrap(),
        json!({ "op": "handOver", "to": "SKY-12345" })
    );

    let play_track = ConnectCommand::PlayTrack {
        track: sample_track(),
        queue: None,
        index: Some(0),
    };
    let pv = serde_json::to_value(&play_track).unwrap();
    assert_eq!(pv["op"], "playTrack");
    assert!(pv.get("queue").is_none());
    assert_eq!(pv["index"], 0);
    assert_eq!(
        serde_json::from_value::<ConnectCommand>(pv).unwrap(),
        play_track
    );

    let transfer = ConnectCommand::Transfer {
        playback: ConnectPlayback {
            track: None,
            queue: vec![],
            index: -1,
            position: 0.0,
            playing: false,
            volume: 0.8,
            muted: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            at: 1_700_000_000_000,
        },
        from_device: None,
    };
    let tv = serde_json::to_value(&transfer).unwrap();
    assert_eq!(tv["op"], "transfer");
    assert_eq!(tv["fromDevice"], Value::Null);
    assert_eq!(
        serde_json::from_value::<ConnectCommand>(tv).unwrap(),
        transfer
    );
}

#[test]
fn with_pref_defaults_migrates_proxy_and_forces_studio() {
    let defaults = with_pref_defaults(None);
    assert_eq!(defaults, Prefs::default());
    assert_eq!(defaults.proxy.mode, ProxyMode::Auto);
    assert_eq!(defaults.proxy.v, Some(2));
    assert_eq!(defaults.look.design, Design::Studio);
    assert_eq!(defaults.eq.gains.len(), EQ_BANDS.len());

    // Old prefs with proxy.mode = "system" and no `v` migrate once to "auto" with v = 2.
    let migrated = with_pref_defaults(Some(json!({
        "autopilotMode": "bogus",
        "proxy": { "mode": "system", "url": "" },
        "look": { "design": "og", "bgBlur": 25 },
        "hotkeys": { "next": "Control+Alt+N" }
    })));
    assert_eq!(migrated.autopilot_mode, AutopilotMode::Similar);
    assert_eq!(migrated.proxy.mode, ProxyMode::Auto);
    assert_eq!(migrated.proxy.v, Some(2));
    assert_eq!(migrated.look.design, Design::Studio);
    assert_eq!(migrated.look.bg_blur, 25.0);
    assert_eq!(migrated.look.bg_dim, 72.0);
    assert_eq!(migrated.hotkeys.next, "Control+Alt+N");
    assert_eq!(migrated.hotkeys.play_pause, "Control+Alt+Space");

    // Once `v` is set, explicit "system" is respected.
    let kept_system = with_pref_defaults(Some(json!({
        "proxy": { "mode": "system", "v": 2 }
    })));
    assert_eq!(kept_system.proxy.mode, ProxyMode::System);
    assert_eq!(kept_system.proxy.v, Some(2));

    // Explicit "custom" without `v` stays "custom" and gets v = 2.
    let kept_custom = with_pref_defaults(Some(json!({
        "proxy": { "mode": "custom", "url": "http://127.0.0.1:8080" }
    })));
    assert_eq!(kept_custom.proxy.mode, ProxyMode::Custom);
    assert_eq!(kept_custom.proxy.v, Some(2));
}

#[test]
fn empty_string_enum_variants_and_quality_pref() {
    assert_eq!(
        serde_json::to_value(LyricsSuggestionState::None).unwrap(),
        json!("")
    );
    assert_eq!(serde_json::to_value(MessageState::None).unwrap(), json!(""));
    assert_eq!(serde_json::to_value(BgFileType::None).unwrap(), json!(""));
    assert_eq!(serde_json::to_value(BgSource::None).unwrap(), json!(""));
    assert_eq!(
        serde_json::to_value(QualityPref::Auto).unwrap(),
        json!("auto")
    );
    assert_eq!(serde_json::to_value(QualityPref::Q0).unwrap(), json!("0"));
    assert_eq!(serde_json::to_value(QualityPref::Q1).unwrap(), json!("1"));
    assert_eq!(serde_json::to_value(QualityPref::Q2).unwrap(), json!("2"));
    assert_eq!(
        serde_json::to_value(PopupCorner::BottomRight).unwrap(),
        json!("bottom-right")
    );
}

#[test]
fn offline_types_wire_format() {
    let playlist = Playlist {
        id: "98765".to_string(),
        title: "Offline Mix".to_string(),
        user: sample_user_ref(),
        artwork_url: None,
        track_count: 10,
        duration_ms: 1_850_000,
        permalink_url: "https://soundcloud.com/artist/sets/offline-mix".to_string(),
        is_album: false,
        relation: Some(PlaylistRelation::Liked),
        release_date: None,
        genre: None,
    };
    let status = OfflinePlaylistStatus {
        playlist_id: "98765".to_string(),
        playlist,
        status: OfflinePlaylistState::Downloading,
        completed: 4,
        total: 10,
        failed: 1,
        bytes: 12_345_678,
        downloaded_at: 1_700_000_000_000,
        active_track_id: Some(1001),
    };
    let overview = OfflineOverview {
        playlists: vec![status],
        track_ids: vec![1001, 1002],
        active_track_ids: vec![1001],
        total_bytes: 12_345_678,
        track_count: 2,
    };

    let val = serde_json::to_value(&overview).unwrap();
    let obj = val.as_object().unwrap();
    assert!(obj.contains_key("playlists"));
    assert!(obj.contains_key("trackIds"));
    assert!(obj.contains_key("activeTrackIds"));
    assert!(obj.contains_key("totalBytes"));
    assert!(obj.contains_key("trackCount"));
    assert_eq!(val["trackIds"], json!([1001, 1002]));
    assert_eq!(val["activeTrackIds"], json!([1001]));
    assert_eq!(val["totalBytes"], 12_345_678);
    assert_eq!(val["trackCount"], 2);

    let pl_obj = val["playlists"][0].as_object().unwrap();
    assert!(pl_obj.contains_key("playlistId"));
    assert!(pl_obj.contains_key("downloadedAt"));
    assert!(pl_obj.contains_key("activeTrackId"));
    assert_eq!(pl_obj["playlistId"], "98765");
    assert_eq!(pl_obj["status"], "downloading");
    assert_eq!(pl_obj["downloadedAt"], 1_700_000_000_000_u64);
    assert_eq!(pl_obj["activeTrackId"], 1001);

    for (state, wire) in [
        (OfflinePlaylistState::Queued, "queued"),
        (OfflinePlaylistState::Downloading, "downloading"),
        (OfflinePlaylistState::Downloaded, "downloaded"),
        (OfflinePlaylistState::Partial, "partial"),
        (OfflinePlaylistState::Failed, "failed"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), json!(wire));
    }

    let roundtrip: OfflineOverview = serde_json::from_value(val).unwrap();
    assert_eq!(roundtrip, overview);
}
