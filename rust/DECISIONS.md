# UniPlayer v4 Rust Rewrite — Architectural Decisions (`DECISIONS.md`)

These decisions are approved by the owner for branch `rust-v4` and govern every crate, subagent, and `rust-anything` port.

## 1. Core Isolation (Non-Negotiable)
- `uniplayer-core` (and every crate under `rust/crates/`) **MUST NEVER depend on `tauri`**.
- `apps/tauri-app` is strictly a thin IPC/window/mobile shell adapter over `uniplayer-core`.
- This guarantees that native Kotlin/Jetpack Compose (Android) or SwiftUI (iOS) can later bind directly to `uniplayer-core` via UniFFI without touching core logic.
- CI enforces this invariant via `cargo tree -p uniplayer-core`.

## 2. Target Platforms
- **Phase 1 MVP & Phase 2 targets:**
  - Windows: `x86_64-pc-windows-msvc`
  - macOS: `aarch64-apple-darwin`, `x86_64-apple-darwin`
  - Linux: `x86_64-unknown-linux-gnu.2.31` (via `cargo-zigbuild`, avoiding glibc 2.39 crashes on older distros)
  - Android: `aarch64-linux-android`, `armv7-linux-androideabi` (via `cargo-ndk` / Tauri v2 Android)
- **Future target (no core changes required):**
  - iOS: `aarch64-apple-ios` (thin Swift plugin for `AVPlayer`, `AVAudioSession`, `MPNowPlayingInfoCenter`, Keychain)

## 3. Audio Backend Strategy (`trait AudioBackend`)
- **Android:** Native **AndroidX Media3 / ExoPlayer** inside `MediaSessionService` (`FOREGROUND_SERVICE_MEDIA_PLAYBACK`), controlled from Rust via the Tauri Android plugin. Handles HLS, progressive streams, seek, AudioFocus, Bluetooth/headset controls, lockscreen notification, and screen-off playback reliably without custom Oboe/HLS code.
- **Desktop:** Native Rust `symphonia` + `cpal` + HLS M3U8 + dual-deck crossfade + 10-band `biquad` EQ + lock-free `rustfft`.
- **iOS (later):** Native `AVPlayer` behind the exact same `trait AudioBackend`.

## 4. Selective `rust-anything` Policy (`--end-state scaffold` -> `app_lift`)
Only the **7 high-complexity algorithmic/protocol units** run through the full `rust-anything` differential pipeline (`bridge --end-state scaffold --allocator rusty_alloc` -> `record` -> `diff` -> `fuzz`/`mutate` -> `gate` -> `app_wire` -> `app_lift`):
1. `sc-match` (`src/main/soundcloud/match.ts`) — MVP Wave 1
2. `autopilot` (`src/renderer/src/lib/autopilot.ts`) — MVP Wave 1
3. `smart-shuffle` (`src/renderer/src/lib/smart-shuffle.ts`) — MVP Wave 1
4. `sync-crypto` (`src/main/sync/crypto.ts` + `argon2.ts`) — Phase 2 Wave 4
5. `sync-merge` (`src/main/sync/merge.ts`) — Phase 2 Wave 4
6. `ttml` (`src/main/ttml.ts`) — Phase 2 Wave 6
7. `lyrics-timing` (`src/main/lyrics-sync/timing.ts` + `logProb`) — Phase 2 Wave 7 (desktop-only)

Small deterministic helpers (`playlist-parts`, `roomSync`, `fitTiming`, `prefs`, `mappers`, `import/parse`, `store`) are ported directly in idiomatic Rust with 1:1 `cargo test` unit tests mirroring the original `.test.ts` suites.

## 5. Feature Flags & WebView Performance
- **Whisper ONNX (`ort`)** is strictly gated behind Cargo feature `desktop-whisper` (default **off**; never compiled into Android builds).
- **Auto-`lite` WebView profile:** Android WebView and Linux WebKitGTK automatically default to `look.lite = true` (disabling heavy `backdrop-filter`, liquid 30fps canvas, and cover ring analyzers unless explicitly enabled by the user) to preserve 60fps UI and battery life.
- **Desktop-only features (explicitly no-op / hidden on Android):** system tray, global shortcuts, autostart, Discord Rich Presence, Windows Thumbar, desktop track popup, Steam Wallpaper Engine import, loopback OAuth server (replaced by Custom Tabs + `uniplayer://` deep link).

## 6. Subagent Concurrency Cap
- Maximum **3–5 concurrent subagents per wave** to avoid API quota exhaustion (`429`).
- Every active agent claims disjoint paths in `rust/MAP.md`; only the orchestrator edits workspace `rust/Cargo.toml`.
