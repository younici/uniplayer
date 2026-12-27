# UniPlayer: notes for coding agents and contributors

UniPlayer is a free, unofficial SoundCloud client (**Rust + Tauri v2 + React + TypeScript**) for Windows, macOS, Linux
and Android, with its own small reference server (`server/`). The legacy Electron v3 client is archived in `old/`.
These are the project's working rules. They apply to people and AI agents alike (Claude Code, Codex, Gemini, …).

## Ground rules

- **The core stays free.** Playback, likes, playlists, lyrics, friends, rooms, sync and accounts never go behind a
  payment or ads.
- **Nothing is pushed, released or deployed without the owner's explicit OK.** That covers pushing a branch,
  creating a GitHub release, and touching the live server. Committing locally and opening a pull request from a fork
  are fine.
- **Never test against the live server** (`api.uniplayer.org`, `*.sslip.io`): real people use it. Run your own copy
  (below). Security findings are reported privately, see [SECURITY.md](SECURITY.md).
- **No secrets in the repository.** The following files exist only on build machines and are git-ignored:
  - `proxy.local.json` and `server.local.json`: the built-in proxy and the server address (embedded at compile time by
    `rust/apps/tauri-app/build.rs`);
  - `server/.env`.
- **Never copy code from projects without a compatible licence.** Ideas are fine. MIT/BSD code is fine, with credit.

## Layout

| Path | What |
|---|---|
| `rust/crates/` | 14 platform-agnostic Rust crates (`uniplayer-core`, `uniplayer-runtime`, `uniplayer-audio`, `uniplayer-sc`, `uniplayer-sync`, `uniplayer-social`, `uniplayer-queue`, `uniplayer-library`, `uniplayer-lyrics`, `uniplayer-import`, `uniplayer-match`, `uniplayer-net`, `uniplayer-store`, `uniplayer-types`). Must **never** depend on `tauri`. |
| `rust/apps/tauri-app/` | Thin Tauri v2 shell for Desktop & Android: IPC command dispatch, OS keyring / Android keystore, signed updater, v3→v4 migration, desktop tray/hotkeys. |
| `rust/plugins/android-media/` | Tauri v2 Android plugin (Kotlin + Rust): Media3/ExoPlayer `MediaSessionService`, native 10-band `Equalizer`, `LoudnessEnhancer`, `EncryptedSharedPreferences`, Custom Tabs OAuth, safe-area inset bridge. |
| `src/renderer/src/` | React 19 UI (`screens/`, `components/`, `state/` stores, `audio/`, `lib/`, `i18n/en.ts`, `i18n/ru.ts`, `i18n/uk.ts`) shared by Desktop and Android. |
| `src/shared/` | Shared TypeScript types, IPC contract (`ipc.ts`), platform helpers, pure sync/timing helpers. |
| `server/api/` | Self-hostable open reference API: Node 24, no dependencies, SQLite (`node:sqlite`). (Production runs a separate private Rust server, `uniplayer-server`.) |
| `server/caddy/` | HTTPS + a forward proxy limited to SoundCloud's domains (and LRCLIB for lyrics). |
| `landing/` | Website (`uniplayer.org`). |
| `scripts/` | Icons, release stats, sync crypto test vectors (`sync-vectors.ts`). |
| `old/` | Archived legacy Electron v3.x client (reference only; do not add features here). |

## Running and checking

Node **24.7+** (see `.nvmrc` and `package.json` `engines.node`) and Rust **1.85+** (edition 2024) are required.

```bash
# Frontend (renderer + shared)
npm install
npm run typecheck && npm run lint && npm test
npm run build                                        # Vite bundle -> out/renderer

# Rust core workspace (checked in CI by rust-v4-check.yml)
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
cargo clippy --manifest-path rust/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --manifest-path rust/Cargo.toml --workspace

# Tauri shell (when modifying rust/apps/tauri-app/)
cargo clippy --manifest-path rust/apps/tauri-app/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path rust/apps/tauri-app/Cargo.toml
```

- **Never run tests in, or change, a real user's installed app or its data.**
- **`SC_API=http://127.0.0.1:8099`** points a debug Tauri build at a local server instead of the one in
  `server.local.json`.
- **The local reference server:**

  ```bash
  cd server/api
  DATA_DIR=./data-dev PORT=8099 TRUST_PROXY=0 ADMIN_TOKEN=dev-admin-token-0123456789 node src/main.ts
  node test/smoke.ts http://127.0.0.1:8099       # the whole API end to end
  ```

  More in `server/README.md`. The dev keys are examples. Real keys never appear in code, logs or chat.

## Conventions

- **Every user-facing string goes into `i18n/en.ts`, `i18n/ru.ts`, and `i18n/uk.ts`.** The UI is trilingual (English,
  Russian, Ukrainian).
- **Comments say why, in full sentences.** Exported functions and components get a short doc comment that explains
  what they're for and any non-obvious behaviour. Follow the tone of the code around you.
- **Commit messages are one descriptive sentence about what changed for the user or the code.** Use no
  `feat:`/`fix:` prefixes. Write a body only when needed. Example: "Windows: the drawn window icons sit exactly in
  Windows' own button squares, so hover no longer lands off the icon".
- **Rust safety & core isolation:**
  - `rust/crates/` and `rust/apps/tauri-app/` deny `unsafe_code`, `clippy::all`, `unwrap_used`, `expect_used`, and
    `panic` (outside tests).
  - `uniplayer-core` and `uniplayer-runtime` must never depend on `tauri`, and Whisper ONNX (`ort`) stays behind the
    opt-in desktop-only feature `desktop-whisper` (enforced by `.github/workflows/rust-v4-check.yml`).
- **Performance matters.** Measure CPU and RAM for any visual effect. Never animate an inherited custom property on
  `<html>` every frame. Keep Android WebView animations smooth without heavy backdrop blurs.
- **Platforms:**
  - **Windows** uses Tauri v2 (`x64-setup.exe` / `.msi`), title bar overlay, native `symphonia + cpal` audio.
  - **macOS** needs macOS 13+, shows native traffic lights, and supports signed one-click updates.
  - **Linux** uses WebKitGTK, `.AppImage` / `.deb`, ALSA (`cpal`), and page-drawn window buttons.
  - **Android** ships as a signed `arm64` APK with Media3/ExoPlayer, native 10-band `Equalizer` & `LoudnessEnhancer`,
    `WindowInsetsCompat` safe-area CSS injection, and `EncryptedSharedPreferences`.

## Branches and releases (owner-run)

- **Branches.** `main` is what users get (`rust-v4` tracks the v4 line; legacy `v2` and `platforms` remain as
  history). Feature work goes in its own branch or worktree.
- **Pushing.** Push with `refs/heads/<branch>` (tags share names with some legacy branches).
- **Versions & releases.** Keep the version in sync across `package.json`, `rust/Cargo.toml`,
  `rust/apps/tauri-app/Cargo.toml`, and `rust/apps/tauri-app/tauri.conf.json`. Pushing a `v*` tag (or running
  `.github/workflows/rust-v4-build.yml` via `workflow_dispatch`) builds Windows, macOS, Linux, and Android APK,
  generates `latest.json` (Tauri signed updater) plus legacy `latest*.yml` (v3 Electron upgrade feeds), and publishes
  the GitHub Release.
- **Release notes** are bilingual (English, then "### На русском") and end with the community credit link used in
  previous releases.
- **`gh release create --target`** needs a branch name or a full commit SHA.
