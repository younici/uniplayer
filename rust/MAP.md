# UniPlayer v4 — Rust Workspace & Subsystem Map (`rust/MAP.md`)

> Current state as of **v4.2.3** (merged to `main`; legacy Electron v3 archived under `old/`).
> See [`rust/DECISIONS.md`](DECISIONS.md) for architecture invariants and [`INFO.md`](../INFO.md) for the full repo map.

## Current Workspace & Shell Map

### Core Workspace (`rust/Cargo.toml`, 14 crates — zero `tauri` dependency)

| Crate | Path | Responsibility & Key Highlights |
|---|---|---|
| `uniplayer-types` | `rust/crates/uniplayer-types/` | Wire-compatible DTOs matching `src/shared/*.ts` (`track`, `prefs`, `lyrics`, `social`, `connect`, `sync`, `error`) + wire compatibility tests. |
| `uniplayer-store` | `rust/crates/uniplayer-store/` | Atomic JSON writes (`tmp` + `fsync` + `.bak` + `.corrupt-*`), `FileVault` with strict `StoreError::Io` resilience (never quarantines on transient FS errors). |
| `uniplayer-core` | `rust/crates/uniplayer-core/` | Platform-agnostic traits (`MusicProvider`, `AudioBackend`, `PlatformHost`, `PlatformCapabilities`) and `CoreError`. |
| `uniplayer-net` | `rust/crates/uniplayer-net/` | `reqwest` (`rustls-tls`) client factory, proxy routing (`auto`/`system`/`direct`/`custom`/`builtin`), `BUILTIN_PROXY_HOSTS`, `netcheck`, and timeout-free `streaming_client()` for SSE. |
| `uniplayer-sc` | `rust/crates/uniplayer-sc/` | SoundCloud `api-v2` provider, `client_id` extractor, stream resolver, `track-stations`, `ALT` cache, `DemoProvider`, and hardened `AuthManager` (`ensure_restored`, two-strike 401 guard, non-destructive `403`/transient `/me` handling). |
| `uniplayer-match` | `rust/crates/uniplayer-match/` | Title/artist normalization, candidate ranking, and waveform/audio matching for DRM/preview alternatives. |
| `uniplayer-queue` | `rust/crates/uniplayer-queue/` | **Autopilot v3** (injectable-RNG softmax, script/alphabet affinity, station & session profiles, skip penalties, altered-version filter) + smart shuffle in parity with `src/renderer/src/lib/autopilot.ts`. |
| `uniplayer-audio` | `rust/crates/uniplayer-audio/` | Desktop `symphonia + cpal` engine (HLS M3U8, dual-deck crossfade, 10-band biquad EQ, Spotify-style loudness normalization, FFT) + `ExternalAudioBackend` for Android/mobile hosts. |
| `uniplayer-library` | `rust/crates/uniplayer-library/` | Local likes, local playlists (`local-*`, 500-track splitting), local audio files (`lofty`), follows, listening history, and local themes (up to 10). |
| `uniplayer-lyrics` | `rust/crates/uniplayer-lyrics/` | Better Lyrics, Unison, LRCLIB, TTML parser (`roxmltree`), `fit_timing`, and opt-in `desktop-whisper` alignment. |
| `uniplayer-import` | `rust/crates/uniplayer-import/` | Playlist/track import parsers (Spotify, Yandex Music, YouTube Music, VK, plain text) and SoundCloud matcher. |
| `uniplayer-sync` | `rust/crates/uniplayer-sync/` | E2E encrypted vault (`"SCS1"`, AES-256-GCM, Argon2id + HKDF), HLC CRDT docs (`likes`, `playlist`, `lyrics`, `secrets.scToken`, `follows`, `history`), `watch::send_replace()` + `ensure_status_hydrated()`, and strict API 401 verification. |
| `uniplayer-social` | `rust/crates/uniplayer-social/` | Friend messenger, listening rooms + SSE clock sync, Spotify Connect multi-device SSE & command routing, Workshop themes, and account-bound Premium subscriptions. |
| `uniplayer-runtime` | `rust/crates/uniplayer-runtime/` | Top-level runtime coordinator, 165+ IPC dispatcher (`dispatch.rs`), event bus (`events.rs`), sync adapter, and updater coordinator. |

### Shell & Platform Plugins (outside `rust/Cargo.toml` workspace)

| Component | Path | Responsibility & Key Highlights |
|---|---|---|
| `uniplayer-tauri` | `rust/apps/tauri-app/` | Thin Tauri v2 shell for Windows, macOS, Linux, and Android: `sky_invoke`, `android_audio_event`, `KeyringCipher` (with `.vault-key` fallback), signed `TauriUpdaterHost`, non-destructive v3→v4 migration (`migration.rs`), `android_bridge.rs`, tray/hotkeys/deep-links, `build.rs` secret embedding. |
| `uniplayer-plugin-android-media` | `rust/plugins/android-media/` | Kotlin + Rust Tauri Android plugin: Media3/ExoPlayer `MediaSessionService`, native 10-band `Equalizer`, `LoudnessEnhancer`, synchronous `EncryptedSharedPreferences` (`.commit()`), Chrome Custom Tabs OAuth, and `WindowInsetsCompat` safe-area CSS inset injection. |

---

## Initial v4 Rewrite Wave History (Completed)

| Wave | Scope | Owned Paths | Status |
|---|---|---|---|
| W0 | Workspace, `uniplayer-types`, `uniplayer-store`, `uniplayer-core`, CI (`rust-v4-check.yml`) | `rust/Cargo.toml`, `rust/crates/uniplayer-{types,store,core}/**` | done |
| W1–2 | `uniplayer-match`, `uniplayer-queue`, `uniplayer-net`, `uniplayer-sc`, `uniplayer-audio` | `rust/crates/uniplayer-{match,queue,net,sc,audio}/**` | done |
| W3/7 | `uniplayer-runtime`, `tauri-app`, `android-media`, Tauri `sky.ts` bridge, MobileShell, AI Voice-to-Text tab, 1-click auto-updater | `rust/crates/uniplayer-runtime/**`, `rust/apps/tauri-app/**`, `rust/plugins/android-media/**`, `src/**` | done |
| W4–6 | `uniplayer-sync`, `uniplayer-social`, `uniplayer-library`, `uniplayer-lyrics`, `uniplayer-import` | `rust/crates/uniplayer-{sync,social,library,lyrics,import}/**` | done |
| Post-v4.0 | Volume normalization, v3→v4 migration, Autopilot v3 + infinite stations, Spotify Connect multi-device sync, account-bound Premium, mobile safe-area & NowPlaying layout, cross-platform session persistence hardening, native Android 10-band EQ & timeline sync | Cross-cutting (`rust/**`, `src/**`, `.github/workflows/rust-v4-build.yml`) | done (shipped through `v4.2.3`) |
