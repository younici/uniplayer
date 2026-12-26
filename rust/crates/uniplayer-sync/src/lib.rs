//! End-to-end encrypted account sync, CRDT document merging, and SoundCloud library import.
//!
//! Matches the `SCS1` envelope, Argon2id/HKDF-SHA256 derivation, base-62 fractional indexing, and
//! CRDT merge rules verified by `server/api/test/vectors.json`.

pub mod accounts;
pub mod argon2_kdf;
pub mod crypto;
pub mod docs;
pub mod engine;
pub mod error;
pub mod merge;
pub mod sc_import;

pub use accounts::{AccountClient, SignUpRecoveryCode};
pub use argon2_kdf::{
    KDF_ALG, KDF_LEN, KDF_M_MAX, KDF_M_MIN, KDF_M_V1, KDF_P, KDF_T_MAX, KDF_T_MIN, KDF_T_V1,
    KDF_VER, Kdf, check_kdf, check_kdf_value, derive_argon2id, derive_argon2id_async,
};
pub use crypto::{
    CODE_ALPHABET, CodeKeys, DOC_MAGIC, LEGACY_MAGIC, LoginProblem, MAX_DECOMPRESSED_BYTES,
    NONCE_LEN, PASSWORD_SALT_LEN, PasswordKeys, RESERVED_LOGINS, WRAPPED_DEK_LEN, clean_code,
    code_keys, derive_keys, doc_id, format_code, hex_decode, hex_decode_32, hex_encode,
    login_problem, new_code, normalize_login, open_doc, open_legacy_backup, password_bytes,
    password_keys, password_keys_async, random_bytes, seal_doc, seal_doc_with_nonce, unwrap_dek,
    wrap_dek, wrap_dek_with_nonce,
};
pub use docs::{
    FollowShape, FollowUser, LYRICS_SHARDS, LikedPlaylist, LikedTrack, LikesShape, ListItemShape,
    ListShape, LyricEntry, empty_doc, follows_changes, follows_from, friend_from, history_changes,
    history_from, history_sync_view, is_valid_playlist_id, is_valid_track_id, likes_changes,
    likes_from, list_key, lyrics_changes, lyrics_from, lyrics_shard, playlist_changes,
    playlist_from, sc_artwork, sc_token_from, secrets_changes, settings_changes, settings_from,
    stamped_register, themes_changes, themes_from,
};
pub use engine::{
    AccountInfo, Answer, DirtyKind, RequestOptions, SECRET_ACCOUNT_SESSION, SECRET_BACKUP_KEY,
    SECRET_DEVICE_COOKIE, SECRET_VAULT_KEY, SyncEngine, SyncEngineConfig, SyncEvent, SyncStore,
    VaultEntryState, encode_key_hex,
};
pub use error::SyncError;
pub use merge::{
    Cap, ClockState, Doc, Entry, SCHEMA_V, Stamp, TOMB_DAYS, Want, apply_stamp, between, canon,
    cap_for, diff_map, gc_doc, hlc_observe, hlc_tick, is_live, is_tomb, merge_docs, newer,
    order_of, place_order, reg_entry, same_content, spread, stamp_of, stamps_of,
};
pub use sc_import::{
    ImportMemory, ImportOptions, ImportProgress, ImportSeen, ImportStage, ImportStopped,
    ProviderImportSource, ScImportManager, ScImportSink, ScImportSource, import_core,
};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use serde_json::{Value, json};

    use super::*;

    fn load_vectors() -> Value {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../server/api/test/vectors.json");
        let raw = std::fs::read_to_string(&path).expect("read vectors.json");
        serde_json::from_str(&raw).expect("parse vectors.json")
    }

    #[test]
    fn kdf_validation_enforces_owasp_bounds() {
        let v1 = Kdf::v1();
        assert_eq!(check_kdf(&v1).unwrap(), v1);

        let mut weak_mem = v1.clone();
        weak_mem.m = 19_455;
        assert!(check_kdf(&weak_mem).is_err());

        let mut weak_t = v1.clone();
        weak_t.t = 1;
        assert!(check_kdf(&weak_t).is_err());

        let mut bad_p = v1.clone();
        bad_p.p = 2;
        assert!(check_kdf(&bad_p).is_err());

        let float_m = json!({
            "alg": "argon2id",
            "ver": 19,
            "m": 65536.5,
            "t": 3,
            "p": 1,
            "len": 32
        });
        assert!(check_kdf_value(&float_m).is_err());
    }

    #[test]
    fn vectors_codes_and_logins_match() {
        let vectors = load_vectors();
        for entry in vectors["codes"].as_array().unwrap() {
            let typed = entry["typed"].as_str().unwrap();
            let clean = clean_code(typed).unwrap();
            assert_eq!(clean, entry["clean"].as_str().unwrap());
            assert_eq!(format_code(&clean), entry["formatted"].as_str().unwrap());
            let keys = code_keys(&clean);
            assert_eq!(keys.vault_id, entry["vaultId"].as_str().unwrap());
            assert_eq!(
                keys.write_token.as_str(),
                entry["writeToken"].as_str().unwrap()
            );
            assert_eq!(hex_encode(&*keys.dek), entry["dek"].as_str().unwrap());
        }
        assert!(clean_code("7K2M-9QXR-4D8V-HTZC-B3NW-61JE-PF5S-GA0U").is_none());
        assert!(clean_code("TOO-SHORT").is_none());

        for entry in vectors["logins"].as_array().unwrap() {
            let typed = entry["typed"].as_str().unwrap();
            let normalized = normalize_login(typed);
            assert_eq!(normalized, entry["normalized"].as_str().unwrap());
            let expected = entry["problem"].as_str();
            let actual = login_problem(&normalized).map(LoginProblem::as_str);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn vectors_argon2id_and_hkdf_match() {
        let vectors = load_vectors();
        let kdf: Kdf = serde_json::from_value(vectors["kdf"].clone()).unwrap();
        assert_eq!(kdf, Kdf::v1());

        for entry in vectors["passwords"].as_array().unwrap() {
            let pw = entry["password"].as_str().unwrap();
            let pw_bytes = password_bytes(pw);
            assert_eq!(hex_encode(&pw_bytes), entry["nfkcUtf8"].as_str().unwrap());
            let salt = hex_decode(entry["salt"].as_str().unwrap()).unwrap();
            let master = derive_argon2id(&pw_bytes, &salt, &kdf).unwrap();
            assert_eq!(hex_encode(&*master), entry["master"].as_str().unwrap());
            let keys = derive_keys(&master).unwrap();
            assert_eq!(
                hex_encode(&*keys.auth_key),
                entry["authKey"].as_str().unwrap()
            );
            assert_eq!(hex_encode(&*keys.kek), entry["kek"].as_str().unwrap());
        }
    }

    #[test]
    fn vectors_wrap_doc_ids_and_scs1_envelope_match() {
        let vectors = load_vectors();
        let kek = hex_decode_32(vectors["passwords"][0]["kek"].as_str().unwrap()).unwrap();
        let dek = hex_decode_32(vectors["codes"][0]["dek"].as_str().unwrap()).unwrap();
        let vault_id = vectors["wrap"]["vaultId"].as_str().unwrap();
        let wrap_nonce_vec = hex_decode(vectors["wrap"]["nonce"].as_str().unwrap()).unwrap();
        let wrap_nonce: [u8; 12] = wrap_nonce_vec.try_into().unwrap();
        let wrapped = wrap_dek_with_nonce(&kek, &dek, vault_id, &wrap_nonce).unwrap();
        assert_eq!(
            hex_encode(&wrapped),
            vectors["wrap"]["wrappedKey"].as_str().unwrap()
        );
        assert_eq!(*unwrap_dek(&kek, &wrapped, vault_id).unwrap(), *dek);
        assert!(unwrap_dek(&kek, &wrapped, "wrong-vault").is_none());

        for (name, expected_id) in vectors["docIds"]["ids"].as_object().unwrap() {
            assert_eq!(doc_id(&dek, name), expected_id.as_str().unwrap());
        }

        let d = &vectors["documents"];
        let id = d["docId"].as_str().unwrap();
        let json_str = d["json"].as_str().unwrap();
        let doc_nonce: [u8; 12] = hex_decode(d["nonce"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();

        let sealed_plain =
            seal_doc_with_nonce(&dek, vault_id, id, json_str, false, &doc_nonce).unwrap();
        assert_eq!(
            hex_encode(&sealed_plain),
            d["sealedPlain"].as_str().unwrap()
        );
        assert_eq!(
            open_doc(&dek, vault_id, id, &sealed_plain).unwrap(),
            json_str
        );

        let vector_deflated = hex_decode(d["sealedDeflated"].as_str().unwrap()).unwrap();
        assert_eq!(
            open_doc(&dek, vault_id, id, &vector_deflated).unwrap(),
            json_str
        );

        let our_deflated =
            seal_doc_with_nonce(&dek, vault_id, id, json_str, true, &doc_nonce).unwrap();
        assert_eq!(
            open_doc(&dek, vault_id, id, &our_deflated).unwrap(),
            json_str
        );
        assert!(open_doc(&dek, vault_id, "different-id", &our_deflated).is_err());
    }

    #[test]
    fn vectors_fractional_indexing_and_crdt_merges_match() {
        let vectors = load_vectors();
        for entry in vectors["positions"]["between"].as_array().unwrap() {
            let a = entry["a"].as_str();
            let b = entry["b"].as_str();
            let expected = entry["result"].as_str().unwrap();
            assert_eq!(between(a, b).unwrap(), expected);
        }
        let spread5: Vec<String> = vectors["positions"]["spread5"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(spread(5), spread5);

        for case in vectors["merges"].as_array().unwrap() {
            let a = case["a"].as_object().unwrap();
            let b = case["b"].as_object().unwrap();
            let expected = &case["merged"];
            let cap = case
                .get("cap")
                .and_then(|c| c.get("serverMs"))
                .and_then(Value::as_i64)
                .map(cap_for);
            let merged = merge_docs(a, b, cap);
            assert_eq!(
                canon(&Value::Object(merged)),
                canon(expected),
                "merge case failed: {}",
                case["name"].as_str().unwrap()
            );
        }
    }

    #[test]
    fn canon_hlc_gc_and_place_order_behave_correctly() {
        let a = json!({"z": 1, "a": {"d": 2, "b": [true, {"y": 3, "x": 4}]}});
        let b = json!({"a": {"b": [true, {"x": 4, "y": 3}], "d": 2}, "z": 1});
        assert_eq!(canon(&a), canon(&b));

        let mut clock = ClockState { last: 0, offset: 0 };
        let t1 = hlc_tick(&mut clock, 1000);
        let t2 = hlc_tick(&mut clock, 1000);
        assert!(t2 > t1);
        hlc_observe(&mut clock, 9_000_000);
        let t3 = hlc_tick(&mut clock, 1000);
        assert!(t3 > 9_000_000);

        let doc = json!({
            "v": 1,
            "kind": "likes",
            "name": "likes",
            "rev": 1,
            "by": "aaaaaa",
            "tracks": {
                "1": {"on": false, "at": 100, "by": "aaaaaa"},
                "2": {"on": false, "at": 500, "by": "aaaaaa"},
                "3": {"on": true, "at": 50, "by": "aaaaaa"}
            },
            "futureField": {"keep": true}
        });
        let gc = gc_doc(doc.as_object().unwrap(), 200);
        assert!(!gc["tracks"].as_object().unwrap().contains_key("1"));
        assert!(gc["tracks"].as_object().unwrap().contains_key("2"));
        assert!(gc["tracks"].as_object().unwrap().contains_key("3"));
        assert_eq!(gc["futureField"], json!({"keep": true}));

        let shadow_items = json!({
            "10": {"on": true, "at": 1, "by": "a", "pos": "G"},
            "20": {"on": true, "at": 1, "by": "a", "pos": "V"},
            "30": {"on": true, "at": 1, "by": "a", "pos": "l"}
        });
        let moved = place_order(
            &["10".into(), "30".into(), "20".into(), "40".into()],
            shadow_items.as_object().unwrap(),
        );
        assert!(moved.contains_key("20") || moved.contains_key("30"));
        assert!(moved.contains_key("40"));
        assert!(!moved.contains_key("10"));

        let mut want = BTreeMap::new();
        let mut w = Want::new();
        w.insert("on".into(), Value::Bool(true));
        want.insert("99".into(), w);
        let mut tomb = Want::new();
        tomb.insert("on".into(), Value::Bool(false));
        let mut seq = 0_i64;
        let diff = diff_map(
            &want,
            None,
            || {
                seq += 1;
                Stamp {
                    at: seq,
                    by: "abc123".into(),
                }
            },
            &tomb,
            None::<&fn(&str) -> i64>,
        );
        assert_eq!(diff["99"]["on"], Value::Bool(true));
    }
}
