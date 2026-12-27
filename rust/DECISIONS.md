# UniPlayer v4 Rust Architecture — Decisions (`DECISIONS.md`)

These architectural decisions govern UniPlayer v4 (`main` / `rust-v4`, with legacy Electron v3.x archived under `old/`).

## 1. Core Isolation (Non-Negotiable)
- `uniplayer-core` and every crate under `rust/crates/` **MUST NEVER depend on `tauri`**.
- `rust/apps/tauri-app` is strictly a thin IPC/window/mobile shell adapter over `uniplayer-core` and `uniplayer-runtime`.
- This guarantees that native Kotlin/Jetpack Compose (Android) or SwiftUI (iOS) can bind directly to `uniplayer-core` via UniFFI without touching core logic.
- CI enforces this invariant via `cargo tree` in `.github/workflows/rust-v4-check.yml`.

## 2. Target Platforms
- **Supported targets:**
  - Windows: `x86_64-pc-windows-msvc` (NSIS `.exe` + `.msi`, signed updater)
  - macOS: `aarch64-apple-darwin` (Apple Silicon `.dmg` + `.app.tar.gz`, signed updater; `x86_64-apple-darwin` supported by the codebase)
  - Linux: `x86_64-unknown-linux-gnu` (`.AppImage` + `.deb`, signed updater on AppImage)
  - Android: `aarch64-linux-android` (signed release APK via Tauri v2 Android + `zipalign` / `apksigner`)
- **Future target (no core changes required):**
  - iOS: `aarch64-apple-ios` (thin Swift plugin for `AVPlayer`, `AVAudioSession`, `MPNowPlayingInfoCenter`, Keychain); native Swift community client currently lives at `younici/uniplayer-ios`.

## 3. Audio Backend Strategy (`trait AudioBackend`)
- **Desktop (`desktop-audio`):** Native Rust `symphonia` + `cpal` + HLS M3U8 + dual-deck crossfade + 10-band `biquad` EQ + Spotify-style loudness normalization (`quiet` / `normal` / `loud`) + lock-free `rustfft`.
- **Android (`ExternalAudioBackend`):** Native **AndroidX Media3 / ExoPlayer** inside `MediaSessionService` (`FOREGROUND_SERVICE_MEDIA_PLAYBACK`), controlled from Rust via `rust/apps/tauri-app/src/android_bridge.rs` and `rust/plugins/android-media`. Handles HLS, progressive streams, seek, AudioFocus, Bluetooth/headset controls, lockscreen notification, screen-off playback, native 10-band `android.media.audiofx.Equalizer`, and `LoudnessEnhancer`.
- **iOS (later):** Native `AVPlayer` behind the same `trait AudioBackend`.

## 4. Feature Flags, Mobile Shell & WebView Performance
- **Whisper ONNX (`ort`)** is strictly gated behind Cargo feature `desktop-whisper` (default **off**; never compiled into Android builds) and exposed to desktop users under **Settings → AI voice-to-text**.
- **Android safe-area & WebView behavior:**
  - `UniPlayerMediaPlugin.kt` measures real screen overlap using `WindowInsetsCompat` (`getLocationInWindow`) and injects `--safe-top/right/bottom/left` CSS variables so mobile screens avoid notch/navigation-bar overlap without double-padding.
  - `src/renderer/src/lib/activity.ts` does not depend on desktop `win:activity` or `document.hasFocus()` on Android WebView, keeping playback timeline and animations active when the app is visible.
  - `QualityGovernor` (`src/renderer/src/lib/quality.ts`) does not aggressively downgrade mobile WebView animations on occasional scroll jank; users can still enable `look.lite` or system `prefers-reduced-motion`.
- **Desktop-only features (no-op / hidden on Android):** system tray, global shortcuts, autostart, Discord Rich Presence, Windows taskbar controls, desktop track popup, Steam Wallpaper Engine import, and local loopback OAuth server (replaced on Android by Chrome Custom Tabs + `uniplayer://signin` deep link).

## 5. Auth, Vault & Migration Resilience
- **Atomic storage:** `uniplayer-store` writes JSON via `tmp` + `fsync` + `.bak` backup and quarantines corrupt files to `.corrupt-*`; transient OS I/O errors in `FileVault` return `StoreError::Io` without clearing or quarantining `secrets.json`.
- **Cross-platform session stability:**
  - `uniplayer-sc::AuthManager` calls `ensure_restored()`, treats HTTP `403` and transient `/me` errors as non-fatal, and requires two consecutive `401` responses (spaced 1200 ms apart) before clearing a saved SoundCloud token.
  - `uniplayer-sync::SyncEngine` uses `watch::Sender::send_replace()` + `ensure_status_hydrated()` and verifies that a `401` response carries a JSON `"error"` payload from the API before dropping an account session.
  - `KeyringCipher` passively loads any existing `.vault-key` as a fallback alongside the OS keyring key to prevent silent split-brain logouts; Android `EncryptedSharedPreferences` writes synchronously with `.commit()`.
- **Non-destructive v3 → v4 migration:** `rust/apps/tauri-app/src/migration.rs` copies legacy Electron v3.x library files and decrypts legacy secrets into the Tauri v2 data directory once on desktop without modifying the legacy folder.

## 6. Signed Auto-Updates & v3 Upgrade Bridge
- CI (`.github/workflows/rust-v4-build.yml`) signs desktop update artifacts with Tauri's signing key and publishes `latest.json` for one-click updates (`update:installNow`).
- The release job also generates legacy `latest.yml`, `latest-mac.yml`, and `latest-linux.yml` manifests so existing Electron v3.x installations detect and upgrade cleanly to v4.

## 7. Algorithmic Parity Policy
- Complex ranking/protocol algorithms (`sc-match`, `autopilot`, `smart-shuffle`, `sync-crypto`, `sync-merge`, `ttml`, `lyrics-timing`) maintain golden test vectors and 1:1 behavioral parity between TypeScript and Rust (`src/**/*.test.ts`, `server/api/test/vectors.json`, `cargo test`).
