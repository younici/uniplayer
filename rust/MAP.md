# UniPlayer Rust Rewrite — Subagent Claim Map (`rust/MAP.md`)

Protocol (per `rust-anything` skill):
- Every writing agent claims its unit/crate and disjoint owned paths before editing.
- Claims expire after 2 hours without renewal.
- Only the orchestrator modifies `rust/Cargo.toml`.
- Max concurrent agents per wave: **3–5**.

## Active & Completed Claims

| Wave | Agent | Unit / Crate | Owned Paths | Target | Status | Updated (UTC) |
|---|---|---|---|---|---|---|
| W0 | Orchestrator | Workspace & Docs | `rust/Cargo.toml`, `rust/DECISIONS.md`, `rust/MAP.md` | Foundation | done | 2026-12-25T23:25Z |
| W0 | W0-1 | `uniplayer-types` | `rust/crates/uniplayer-types/**` | 1:1 `serde` mirror of `src/shared/*` + tests | done | 2026-12-26T10:40Z |
| W0 | W0-2 | `uniplayer-store` | `rust/crates/uniplayer-store/**` | Atomic `JsonFile<T>` + `.bak`/`.corrupt` + `SecretVault` + tests | done | 2026-12-26T10:40Z |
| W0 | W0-3 | `uniplayer-core` + CI | `rust/crates/uniplayer-core/**`, `.github/workflows/rust-v4-check.yml` | Core traits (`AudioBackend`, `PlatformHost`, `MusicProvider`), `desktop-whisper` feature gate, CI | done | 2026-12-26T10:40Z |

## Planned `rust-anything` 7-Unit Tracker (`--end-state scaffold` -> `app_lift`)

| Unit | Source | Wave | Bridge | Record | Diff | Fuzz/Mutate | Gate | Wired |
|---|---|---|---|---|---|---|---|---|
| `sc-match` | `src/main/soundcloud/match.ts` | W1 (MVP) | pending | pending | pending | pending | pending | pending |
| `autopilot` | `src/renderer/src/lib/autopilot.ts` | W1 (MVP) | pending | pending | pending | pending | pending | pending |
| `smart-shuffle` | `src/renderer/src/lib/smart-shuffle.ts` | W1 (MVP) | pending | pending | pending | pending | pending | pending |
| `sync-crypto` | `src/main/sync/crypto.ts` + `argon2.ts` | W4 | pending | pending | pending | pending | pending | pending |
| `sync-merge` | `src/main/sync/merge.ts` | W4 | pending | pending | pending | pending | pending | pending |
| `ttml` | `src/main/ttml.ts` | W6 | pending | pending | pending | pending | pending | pending |
| `lyrics-timing` | `src/main/lyrics-sync/timing.ts` + `logProb` | W7 (desktop) | pending | pending | pending | pending | pending | pending |
