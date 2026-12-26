# UniPlayer Rust Rewrite — Subagent Claim Map (`rust/MAP.md`)

Protocol:
- Every writing agent claims its unit/crate and disjoint owned paths before editing.
- Only the orchestrator modifies `rust/Cargo.toml`.
- Max concurrent agents per wave: **3–5**.

## Completed Waves (Branch `rust-v4`)

| Wave | Agent | Crate / Area | Owned Paths | Status | Tests |
|---|---|---|---|---|---|
| W0 | Orchestrator | Workspace & Docs | `rust/Cargo.toml`, `rust/DECISIONS.md`, `rust/MAP.md` | done | — |
| W0 | W0-1 | `uniplayer-types` | `rust/crates/uniplayer-types/**` | done | 11 passed |
| W0 | W0-2 | `uniplayer-store` | `rust/crates/uniplayer-store/**` | done | 14 passed |
| W0 | W0-3 | `uniplayer-core` + CI | `rust/crates/uniplayer-core/**`, `.github/workflows/rust-v4-check.yml` | done | 8 passed |
| W1 | W1-1 | `uniplayer-match` | `rust/crates/uniplayer-match/**` | done | 10 passed |
| W1 | W1-2 | `uniplayer-queue` | `rust/crates/uniplayer-queue/**` | done | 17 passed |
| W1–2 | W1-3 | `uniplayer-net` + `uniplayer-sc` | `rust/crates/uniplayer-net/**`, `rust/crates/uniplayer-sc/**` | done | 5 + 24 passed |
| W2 | W1-4 | `uniplayer-audio` | `rust/crates/uniplayer-audio/**` | done | 15 passed |
| W4 | S-A1 | `uniplayer-sync` | `rust/crates/uniplayer-sync/**` | done | 6 passed (`vectors.json`) |
| W5 | S-A2 | `uniplayer-social` | `rust/crates/uniplayer-social/**` | done | 14 passed |
| W6 | S-A3 | `uniplayer-library` | `rust/crates/uniplayer-library/**` | done | 7 passed |
| W6–7 | S-A4 | `uniplayer-lyrics` + `uniplayer-import` | `rust/crates/uniplayer-lyrics/**`, `rust/crates/uniplayer-import/**` | done | 18 + 7 passed |
| W3/7 | W7-1 | `uniplayer-runtime` | `rust/crates/uniplayer-runtime/**` | done | 2 passed (164/164 IPC) |
| W3/7 | W7-2 | Tauri v2 + Android Media3 | `rust/apps/tauri-app/**`, `rust/plugins/android-media/**` | done | schema/JSON/XML ok |
| W3/7 | W7-3 | Tauri `sky.ts` + Rust Audio + MobileShell | `src/shared/platform.ts`, `src/renderer/src/{lib/sky,audio/engine,components/mobile/*,styles/mobile.css,App.tsx}` | done | 106/107 Node tests |
| W7 | W7-4 | AI Voice-to-Text Tab + 1-Click Auto-Update + i18n | `src/shared/ipc.ts`, `src/main/{index,system/updater}.ts`, `Settings.tsx`, `LyricsSync.tsx`, `Appearance.tsx`, `i18n/{en,ru,uk}.ts` | done | 973/973/973 i18n |
