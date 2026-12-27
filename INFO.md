# INFO.md: Техническая справка по проекту UniPlayer для ИИ-агентов

> Обязательные правила работы, запреты (live-сервер, DRM/антибот, секреты, пуш/релизы) и базовые соглашения находятся в [`AGENTS.md`](AGENTS.md) (на него также ссылается [`CLAUDE.md`](CLAUDE.md)). Архитектурные решения Rust-ядра зафиксированы в [`rust/DECISIONS.md`](rust/DECISIONS.md), карта крейтов — в [`rust/MAP.md`](rust/MAP.md).

---

## 1. Общее описание и стек

**UniPlayer** (`package.json`: `"name": "uniplayer"`, актуальная версия указана в `package.json`, `rust/Cargo.toml`, `rust/apps/tauri-app/Cargo.toml` и `rust/apps/tauri-app/tauri.conf.json`, лицензия `GPL-3.0-only`) — кроссплатформенный (Windows, macOS 13+, Linux, Android) неофициальный клиент SoundCloud на **Rust + Tauri v2 + React 19**. Старая Electron-версия (v3.x) архивирована в `old/`.

### Технологический стек

| Слой | Технологии и версии |
|---|---|
| Ядро (Rust) | Rust `1.85+` (edition `2024`), 14 платформонезависимых крейтов в `rust/crates/`, `tokio`, `reqwest` (`rustls-tls`, `socks`), `serde` / `serde_json`, `thiserror`, `tracing` |
| Оболочка (Desktop + Android) | Tauri `v2` (`rust/apps/tauri-app`), плагины `shell`, `clipboard-manager`, `deep-link`, `notification`, на десктопе дополнительно `updater`, `global-shortcut`, `autostart`, `tray-icon`, `keyring` |
| Android-плагин | `rust/plugins/android-media` (Kotlin + Rust): AndroidX **Media3 / ExoPlayer** (`MediaSessionService`), `android.media.audiofx.Equalizer`, `LoudnessEnhancer`, `EncryptedSharedPreferences`, Chrome Custom Tabs OAuth, `WindowInsetsCompat` |
| Десктоп-аудио | `symphonia` (AAC/MP3/MP4/OGG/FLAC/WAV), `cpal`, собственный HLS M3U8-стример, dual-deck crossfade, 10-полосный biquad EQ, нормализация громкости (Quiet/Normal/Loud), `rustfft` |
| Криптография и хранилище | `aes-gcm` (AES-256-GCM, формат `"SCS1"`), `argon2` (Argon2id), `hkdf`, `hmac`, `sha2`, `zeroize`, `ring`; атомарная запись (`tmp` + `fsync` + `.bak` + `.corrupt-*`) |
| UI (Renderer) | React `19.3.1`, Vite `8.3.4` (`vite.tauri.config.ts`), TypeScript `6.0.3` (`strict`, `noUncheckedIndexedAccess`), Tailwind CSS `4.3.3`, Zustand `5.0.15`, `@tanstack/react-query` `5.104.2`, `@tanstack/react-virtual` `3.14.19`, `framer-motion` `14.2.0` |
| Сервер (`server/`) | Открытый эталонный сервер на Node.js `>=24.7` (без npm-зависимостей, `node:sqlite`) + Caddy (HTTPS и forward proxy с ACL). Продакшн работает на отдельном приватном Rust-бэкенде (`uniplayer-server`) |
| Проверки и тесты | `tsc`, ESLint `10`, `node --test "src/**/*.test.ts"`, `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test` |

---

## 2. Архитектура и границы слоёв

1. **Изоляция ядра (`rust/crates/*`)**:
   - Ни один крейт в `rust/crates/` **не зависит от `tauri`** — это проверяется в CI (`.github/workflows/rust-v4-check.yml` через `cargo tree`).
   - Вся бизнес-логика (SoundCloud API, аудио, очередь, синхронизация, мессенджер, комнаты, Connect, тексты, импорт, локальная библиотека, атомарное хранилище) живёт в `rust/crates/` и оркестрируется через `uniplayer-runtime`.
   - Это позволяет подключать нативные UI (Kotlin/Compose, SwiftUI через UniFFI) поверх того же ядра.

2. **Тонкая оболочка Tauri v2 (`rust/apps/tauri-app/`)**:
   - Вынесена в отдельный `[workspace]` вне `rust/Cargo.toml`, чтобы headless-CI мог тестировать крейты ядра без заголовков WebKit2GTK.
   - Принимает команды из UI через `sky_invoke(channel, args)` и пересылает в `UniPlayerRuntime::dispatch()`.
   - События ядра (`channels::*`) транслируются во фронтенд через Tauri-события `sky_event` и `audio:event`.
   - На Android события от `UniPlayerMediaPlugin.kt` приходят в `android_audio_event` и `android_bridge.rs`, который пересылает команды (`Load`, `Play`, `Pause`, `Seek`, `SetVolume`, `SetRate`, `SetEq`, `SetNormalization`, `Stop`) в Kotlin `MediaSessionService`.
   - Политика безопасности в `tauri.conf.json`: `withGlobalTauri: false`, строгий `CSP`, протокол `asset:` ограничен каталогами `$APPCACHE/**`, `$APPDATA/{covers,local-covers,backgrounds}/**`.

3. **Разделение аудиодвижков (`trait AudioBackend`)**:
   - **Desktop (`desktop-audio`):** `DesktopAudioBackend` в `uniplayer-audio` (Rust `symphonia` + `cpal`, двойная дека, crossfade, 10-полосный EQ, нормализация громкости, FFT-спектр).
   - **Android:** `ExternalAudioBackend` в `uniplayer-audio` + `android_bridge.rs` → `UniPlayerMediaPlugin.kt` / `UniPlayerMediaService.kt` (AndroidX Media3/ExoPlayer, `AudioFocus`, Bluetooth/кнопки гарнитуры, фоновый сервис, `Equalizer`, `LoudnessEnhancer`).
   - **Фронтенд (`src/renderer/src/audio/engine.ts`):** работает поверх нативного бэкенда через `audio:command` / `audio:event` (со сглаженной 60/120fps-интерполяцией таймлайна `nativePlaying` / `nativeTimeAt`), сохраняя fallback на HTML `<audio>` + `hls.js` для dev/browser-режима.

4. **Миграция с Electron v3.x (`rust/apps/tauri-app/src/migration.rs`)**:
   - На десктопе при первом запуске неразрушающе копирует JSON-библиотеку, `backgrounds/`, `local-covers/` и расшифрованные через OS-механизмы (`oscrypt` / DPAPI / Keychain / Secret Service) секреты из старого каталога `UniPlayer/` в `com.younici.uniplayer/`, помечая завершение маркерами `.migrated-from-v3-files` и `.migrated-from-v3-secrets`.

5. **Локальный AI Whisper (`desktop-whisper`)**:
   - Строго за опциональной Cargo-фичей `desktop-whisper` (по умолчанию **выключена**, на Android не компилируется).
   - Управляется пользователем в отдельной вкладке настроек **Настройки → ИИ-тексты** (`Settings → AI voice-to-text`).

---

## 3. Структура репозитория и карта модулей

### 3.1. Корень и конфигурации

| Путь | Назначение |
|---|---|
| `AGENTS.md`, `CLAUDE.md` | Правила работы для разработчиков и ИИ-агентов |
| `README.md`, `SECURITY.md`, `LICENSE` | Пользовательская документация, политика безопасности, GPL-3.0 |
| `INFO.md`, `rust/MAP.md`, `rust/DECISIONS.md` | Техническая справка, карта крейтов и архитектурные решения |
| `package.json`, `vite.tauri.config.ts`, `tsconfig.web.json`, `eslint.config.mjs` | Сборка, линтинг и тесты фронтенда (`out/renderer`) |
| `rust/Cargo.toml` | Workspace из 14 крейтов, строгие workspace-линты (`unsafe_code`, `clippy::all`, `unwrap_used`, `expect_used`, `panic` = `deny`) |
| `proxy.local.json`, `server.local.json` | Git-ignored конфиги встроенного прокси и API-сервера; вшиваются на этапе сборки в `rust/apps/tauri-app/build.rs` как `UNIPLAYER_BUILTIN_PROXY_JSON` и `UNIPLAYER_SERVER_API` |
| `.github/workflows/rust-v4-check.yml` | CI на `push`/`pull_request` (`main`, `rust-v4`): `fmt`, `clippy`, `cargo test` (default + desktop features), проверка отсутствия `tauri`/`ort` в ядре, кросс-чек `aarch64-linux-android` |
| `.github/workflows/rust-v4-build.yml` | CI-релиз по тегам `v*` и `workflow_dispatch`: Android arm64 APK (подписанный при наличии keystore-секретов), Windows (NSIS + MSI + smoke-тест запуска), macOS (`.dmg` + `.app.tar.gz`), Linux (`.AppImage` + `.deb`), генерация `latest.json` (подписанный Tauri updater) и `latest*.yml` (мост для апгрейда с v3 Electron) |
| `landing/` | Веб-сайт `uniplayer.org` (отдельный Vite/React-проект) |
| `scripts/` | Генерация иконок (`make-icon.mjs`), облаков (`make-clouds.mjs`), статистика релизов (`stats.mjs`), криптовекторы синка (`sync-vectors.ts`) |
| `old/` | Архив Electron v3.x (только для справки; новые фичи сюда не добавляются) |

### 3.2. `rust/crates/`: 14 крейтов ядра

| Крейт | Ключевые файлы и ответственность |
|---|---|
| `uniplayer-types` | `track.rs`, `prefs.rs`, `lyrics.rs`, `social.rs`, `connect.rs`, `sync.rs`, `error.rs`, `tests/wire_compat.rs` — сериализуемые типы, 1:1 совместимые с `src/shared/*.ts`. |
| `uniplayer-store` | `atomic.rs`, `json_file.rs`, `secrets.rs`, `error.rs` — атомарная запись (`tmp` + `fsync` + `.bak` + карантин `.corrupt-*`), `FileVault` (при временных ошибках ФС возвращает `StoreError::Io`, не затирая и не изолируя `secrets.json`). |
| `uniplayer-core` | `provider.rs`, `audio.rs`, `platform.rs`, `error.rs` — базовые трейты `MusicProvider`, `AudioBackend`, `PlatformHost`, `PlatformCapabilities`, `CoreError`. |
| `uniplayer-net` | `proxy.rs`, `netcheck.rs` — фабрика HTTP-клиентов (`reqwest` + `rustls`), режимы прокси (`auto`/`system`/`direct`/`custom`/`builtin`), `BUILTIN_PROXY_HOSTS` (`soundcloud.com`, `sndcdn.com`, `lrclib.net`), отдельный `streaming_client()` без общего таймаута для SSE-потоков. |
| `uniplayer-sc` | `provider.rs`, `http.rs`, `client_id.rs`, `stream.rs`, `mappers.rs`, `alternatives.rs`, `auth_url.rs`, `demo.rs` — клиент SoundCloud `api-v2`, `track-stations`, поиск `ALT`-замен. В `AuthManager`: `ensure_restored()`, правило **двух последовательных 401** (с интервалом 1200 мс) перед очисткой токена, HTTP `403` не сбрасывает сессию, сохранение `AuthMode::Session { user: None }` при временных сбоях `/me`. |
| `uniplayer-match` | `text.rs`, `rank.rs`, `wave.rs` — нормализация названий и ранжирование альтернативных загрузок (`ALT`) по метаданным и аудио-сигнатуре. |
| `uniplayer-queue` | `autopilot.rs`, `smart_shuffle.rs`, `filter.rs`, `queue.rs` — **Autopilot v3** (softmax-сэмплинг с инжектируемым RNG, учёт алфавита/языка, профиль станции и сессии, штрафы за скипы, фильтрация изменённых версий) и честный smart shuffle, в паритете с `src/renderer/src/lib/autopilot.ts`. |
| `uniplayer-audio` | `desktop.rs`, `hls.rs`, `dsp.rs`, `bridge.rs` — десктопный движок `symphonia + cpal`, HLS M3U8, dual-deck crossfade, 10-полосный EQ, нормализация громкости (`quiet`/`normal`/`loud`), FFT, а также `ExternalAudioBackend` для Android/мобильных хостов. |
| `uniplayer-library` | `likes.rs`, `playlists.rs`, `playlist_parts.rs`, `tracks.rs`, `follows.rs`, `history.rs`, `themes.rs` — локальные лайки, плейлисты (`local-*`, разбиение по 500 треков), локальные аудиофайлы (`lofty`, `id >= LOCAL_TRACK_BASE`), подписки, история прослушивания, сохранённые темы (до 10). |
| `uniplayer-lyrics` | `client.rs`, `ttml.rs`, `fit_timing.rs`, `timing.rs`, `whisper.rs` — Better Lyrics, Unison, LRCLIB, парсер TTML (`roxmltree`), подгонка таймингов (`fit_timing`), опциональное выравнивание Whisper (`desktop-whisper`). |
| `uniplayer-import` | `parse.rs`, `sources.rs` — разбор ссылок/текста (Spotify, Yandex Music, YouTube Music, VK) и сопоставление с SoundCloud. |
| `uniplayer-sync` | `engine.rs`, `merge.rs`, `docs.rs`, `crypto.rs`, `argon2_kdf.rs`, `accounts.rs`, `sc_import.rs` — E2E-шифрованное хранилище (`"SCS1"`, AES-256-GCM, Argon2id + HKDF), HLC CRDT-документы (`likes`, `playlist`, `lyrics`, `secrets` c `scToken`, `follows`, `history`). В `SyncEngine`: `watch::Sender::send_replace()` (не теряет статус при 0 подписчиках), `ensure_status_hydrated()`, защита от ложного разлогина на прокси-401 без JSON `"error"`. |
| `uniplayer-social` | `social.rs`, `rooms.rs`, `room_sync.rs`, `connect.rs`, `sse.rs` — мессенджер по кодам друзей, комнаты прослушивания (SSE + медиана смещения часов), **Spotify Connect–подобный мультидевайс** (`/v1/connect/events`, команды и перенос воспроизведения), Мастерская тем, подписки Premium (привязаны к аккаунту). |
| `uniplayer-runtime` | `runtime.rs`, `dispatch.rs`, `events.rs`, `sync_adapter.rs`, `updater.rs` — единый координатор всех подсистем, диспетчер всех **165+ IPC-каналов** (плюс `update:installNow`, `audio:command`, `app:capabilities`), шина событий (`AUTH_CHANGED` при `adopt_sc_token` и др.), оркестрация обновлений. |

### 3.3. `rust/apps/tauri-app/` и `rust/plugins/android-media/`

- **`rust/apps/tauri-app/src/`**:
  - `lib.rs` / `main.rs` — запуск Tauri v2, сборка `UniPlayerRuntime`, Tauri-команды `sky_invoke` и `android_audio_event`, системный трей, глобальные хоткеи, deep-link `uniplayer://signin` (с CSRF nonce) и `uniplayer://friend/...`, загрузка `SC_API` (в debug-сборках) и compile-time констант из `build.rs`.
  - `platform.rs` — реализация `PlatformHost`, определение платформы/WebView, пути `app_data_dir` / `app_cache_dir` / `logs`.
  - `keyring_cipher.rs` — шифрование `secrets.json` через OS Keyring (`apple-native` / `windows-native` / `sync-secret-service`) с пассивной поддержкой резервного `.vault-key` в `fallbacks`, предотвращающей потерю сессии при сбое/переключении хранилища ОС.
  - `updater.rs` — подписанный Tauri-апдейтер (`tauri-plugin-updater`), загрузка и одно-кликовая установка (`update:installNow`).
  - `migration.rs` — однократная неразрушающая миграция данных и секретов из Electron v3.
  - `android_bridge.rs` — мост `ExternalAudioBackend` ↔ Tauri Android-плагин (включая `SetEq`, `SetNormalization`, `Seek`, `Load`, `Play`, `Pause`).
- **`rust/plugins/android-media/`**:
  - `UniPlayerMediaPlugin.kt` — связывает WebView/Rust с сервисом: `playWhenReady` выставляется до `prepare()`, синхронизация состояния контроллера при подключении и `onResume()`, мгновенное обновление позиции при `seek`, синхронная запись секретов в `EncryptedSharedPreferences` через `.commit()`, Chrome Custom Tabs OAuth, и расчёт безопасных отступов экрана через `WindowInsetsCompat` (`--safe-top/right/bottom/left` без двойного padding).
  - `UniPlayerMediaService.kt` — `MediaSessionService` поверх Media3/ExoPlayer с `android.media.audiofx.Equalizer` (10 полос с логарифмической интерполяцией по аппаратным полосам) и `LoudnessEnhancer`.

### 3.4. `src/shared/` и `src/renderer/src/`

- **`src/shared/`**:
  - `ipc.ts` — единый IPC-контракт: **165 invoke-каналов** (`INVOKE_CHANNELS`) и **17 event-каналов** (`EVENT_CHANNELS`) с compile-time проверкой `_channelsComplete`.
  - `types.ts`, `provider.ts`, `social.ts`, `platform.ts`, `roomSync.ts`, `fitTiming.ts`, `sky-api.d.ts`.
- **`src/renderer/src/`**:
  - `lib/sky.ts` — транспортный слой `call()` / `on()` поверх Tauri `__TAURI_INTERNALS__` (`sky_invoke`, `sky_event`, `audio:event`) с сериализацией бинарных буферов для `serde_json`.
  - `audio/engine.ts`, `audio/prefs.ts` — управление воспроизведением, интерполяция таймлайна нативного движка, синхронизация паузы/перемотки/EQ/нормализации.
  - `state/` — Zustand-сторы: `player.ts`, `auth.ts` (с ретраем стартового `auth:status`), `connect.ts`, `room.ts`, `settings.ts`, `social.ts`, `likes.ts`, `nav.ts`, `import.ts`, `sleep.ts`, `ui.ts`, `dialog.ts`, `check.ts`, `viewState.ts`.
  - `lib/autopilot.ts`, `lib/topup-controller.ts`, `lib/autopilot-telemetry.ts`, `lib/smart-shuffle.ts` — Autopilot v3 и контроллер добора очереди (с unit-тестами и golden-паритетом с `uniplayer-queue`).
  - `lib/activity.ts`, `lib/quality.ts`, `lib/useMobile.ts`, `lib/useConnectBar.ts`, `lib/reduced-motion.ts`, `lib/look.ts`, `lib/cover-tint.ts`, `lib/animClock.ts` — управление видимостью окна (с защитой от ложного `hidden` на Android WebView), адаптивная мобильная вёрстка (320–430 px), плавные 60fps-анимации и уважение `prefers-reduced-motion`.
  - `screens/` — `Home` / `StudioHome`, `Search`, `Likes`, `Playlists`, `Playlist`, `Library`, `Local`, `History`, `Feed`, `Track`, `Profile`, `Inbox`, `Themes`, `Workshop`, `Import`, `Settings`, `Login`, `Moderation`.
  - `i18n/en.ts`, `i18n/ru.ts`, `i18n/uk.ts` — синхронные словари (**990 ключей** в каждом, проверяются типом `Dict`).

### 3.5. `server/`: эталонный сервер и Caddy-прокси

- `server/api/` — открытый self-hostable сервер на Node 24 (`node:sqlite`, без внешних пакетов): мессенджер, комнаты + SSE, Мастерская тем (с опциональным Cloudflare R2), аккаунты и E2E vault, статистика.
- `server/caddy/Caddyfile` — HTTPS (Let's Encrypt) + forward proxy с жёстким ACL только на домены SoundCloud и `lrclib.net`.
- Продакшн-сервер (`api.uniplayer.org`) работает на отдельном приватном Rust-репозитории (`uniplayer-server`), который дополнительно обслуживает `/v1/connect/*`, `/v1/subscription/*` и `/v1/kek`. **Никогда не запускайте тесты против продакшн-сервера.**

---

## 4. Критические правила и подводные камни

1. **Добавление нового IPC-канала:**
   - Обновить `InvokeMap`/`EventMap` и `INVOKE_CHANNELS`/`EVENT_CHANNELS` в `src/shared/ipc.ts`.
   - Добавить обработчик в `rust/crates/uniplayer-runtime/src/dispatch.rs` (и при необходимости событие в `events.rs`).
2. **Изоляция `uniplayer-core` и `uniplayer-runtime`:**
   - Никогда не тянуть `tauri` в `rust/crates/*` и не включать `ort` (`desktop-whisper`) по умолчанию.
   - Workspace-линты запрещают `unsafe`, `unwrap()`, `expect()`, `panic!()` в production-коде Rust.
3. **Встроенный прокси (`BUILTIN_PROXY_HOSTS`):**
   - В `rust/crates/uniplayer-net/src/proxy.rs` через встроенный прокси идут только `soundcloud.com`, `sndcdn.com`, `lrclib.net` (и их поддомены); все остальные запросы (API UniPlayer, Better Lyrics, GitHub и др.) идут напрямую. Для SSE-потоков используйте `streaming_client()`, а не стандартный клиент с таймаутом ответа.
4. **Локальные треки и плейлисты:**
   - Локальные треки имеют `id >= LOCAL_TRACK_BASE` (`9_000_000_000_000_000`), локальные плейлисты — префикс `local-`. Не передавайте их в SoundCloud API, мессенджер, комнаты или внешние обложки.
5. **Трёхъязычность:**
   - Каждая новая строка UI добавляется одновременно в `src/renderer/src/i18n/{en,ru,uk}.ts`.
6. **Синхронизация версий при релизе:**
   - Версия приложения задаётся в 4 местах: `package.json`, `rust/Cargo.toml`, `rust/apps/tauri-app/Cargo.toml`, `rust/apps/tauri-app/tauri.conf.json`.
7. **Android WebView:**
   - Android WebView не шлёт десктопное `win:activity`, поэтому `lib/activity.ts` не должен полагаться на `document.hasFocus()` на мобильных платформах.
   - Не ломайте безопасные отступы `--safe-top/right/bottom/left` (приходят из `WindowInsetsCompat`) и не включайте агрессивный `QualityGovernor` на мобильном.
8. **Дисковое пространство при локальной сборке Rust:**
   - `rust/target` и `rust/apps/tauri-app/target` могут занимать >10 ГБ; на машинах с ограниченным SSD используйте `--config 'build.incremental=false'` и очищайте `target/` после проверок.

---

## 5. Команды разработки, проверки и тестирования

### Фронтенд (Node 24.7+)

```bash
npm install
npm run typecheck                        # tsc -p tsconfig.web.json --noEmit
npm run lint                             # eslint .
npm test                                 # node --test "src/**/*.test.ts" (8 тест-файлов)
npm run dev                              # Vite dev-сервер для Tauri (http://localhost:5173)
npm run build                            # Сборка UI в out/renderer (vite.tauri.config.ts)
```

Файлы unit-тестов фронтенда (`npm test`):
- `src/shared/`: `fitTiming.test.ts`, `platform.test.ts`, `prefs.test.ts`, `roomSync.test.ts`
- `src/renderer/src/lib/`: `autopilot.test.ts`, `autopilot-telemetry.test.ts`, `smart-shuffle.test.ts`, `topup-controller.test.ts`

### Rust-ядро и Tauri-оболочка (Rust 1.85+)

```bash
# Проверка форматирования, клиппи и тестов всех 14 крейтов ядра
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
cargo clippy --manifest-path rust/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --manifest-path rust/Cargo.toml --workspace

# Проверка десктопной оболочки Tauri
cargo clippy --manifest-path rust/apps/tauri-app/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path rust/apps/tauri-app/Cargo.toml

# Запуск десктопного Tauri-приложения в dev-режиме (опционально с локальным сервером)
SC_API=http://127.0.0.1:8099 npx @tauri-apps/cli dev    # из rust/apps/tauri-app
```

### Локальный эталонный сервер (`server/api/`)

Выполнять **только против локального сервера**, никогда против `api.uniplayer.org` или `*.sslip.io`:

```bash
cd server/api
DATA_DIR=./data-dev PORT=8099 TRUST_PROXY=0 \
  ADMIN_TOKEN=dev-admin-token-0123456789 \
  ADMIN_TOKEN_LYRICS=dev-lyrics-token-0123456789 \
  ADMIN_TOKEN_WORKSHOP=dev-workshop-token-0123456789 \
  SCP_ACCOUNT_PEPPER=dev-account-pepper-0123456789abcdef \
  node src/main.ts

# В другом терминале — smoke-тест и тесты комнат/векторов:
ADMIN_TOKEN=dev-admin-token-0123456789 \
  ADMIN_TOKEN_LYRICS=dev-lyrics-token-0123456789 \
  ADMIN_TOKEN_WORKSHOP=dev-workshop-token-0123456789 \
  node server/api/test/smoke.ts http://127.0.0.1:8099
node --test server/api/test/rooms.test.ts
node scripts/sync-vectors.ts
```
