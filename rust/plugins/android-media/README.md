# UniPlayer Android Media3 Plugin

Native Android plugin wrapping AndroidX Media3 (`ExoPlayer` + `MediaSessionService`), AES-256-GCM
`EncryptedSharedPreferences`, Chrome Custom Tabs OAuth, and SAF/MediaStore audio picking.

## Prerequisites

- Rust targets: `rustup target add aarch64-linux-android armv7-linux-androideabi`
- Android SDK (API 35) + NDK + JDK 17
- Tauri CLI v2: `cargo install tauri-cli --version "^2"`

## Build Desktop

```bash
npm run build
cd rust/apps/tauri-app
cargo tauri build
# Optional desktop-only Whisper ONNX auto-sync:
cargo tauri build --features desktop-whisper
```

## Build Android APK

```bash
npm run build
cd rust/apps/tauri-app
cargo tauri android init
cargo tauri android build --apk
```

Deep links (`uniplayer://oauth/...` and `uniplayer://friend/...`) and `UniPlayerMediaService`
are merged automatically from `rust/plugins/android-media/android/src/main/AndroidManifest.xml`.
