# Legacy Electron Client Archive (v3.x)

This folder holds the archived Electron-specific shell and build configuration from UniPlayer v3.x:

- `src/main/` — Electron main process
- `src/preload/` — Electron preload bridge
- `resources/` — Electron tray and Windows thumbar icons
- `electron.vite.config.ts`, `tsconfig.node.json`, `electron-builder.json` — Electron Vite, Node TypeScript, and electron-builder configs
- `scripts/` — Electron build and packaging scripts (`dist.mjs`, `build-*.mjs`)
- `workflows/` — Legacy Electron GitHub Actions workflows (`build.yml`, `check.yml`)

The active UniPlayer v4 client lives in `rust/` (pure Rust core + Tauri v2 Desktop & Android shell) and shares the React UI in `src/renderer/` and shared contracts in `src/shared/`.
