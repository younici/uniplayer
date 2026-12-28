# AGENTS-INFO.md: Оперативная сводка по проекту UniPlayer (`v4.3.4`)

> Документ-сводка для быстрого входа внешних ИИ-агентов (Codex, Claude, Gemini и др.) в текущее состояние проекта: что уже работает, где лежат ключевые узлы и какие зоны открыты для аудита и улучшений.
>
> Базовые правила и запреты проекта: [`AGENTS.md`](AGENTS.md). Полная техническая карта модулей: [`INFO.md`](INFO.md), [`rust/MAP.md`](rust/MAP.md), [`rust/DECISIONS.md`](rust/DECISIONS.md).

---

## 1. Текущее состояние репозитория и релизов

- **Актуальный релиз:** `v4.3.4` (`fb00bfa`), ветки `main` и `rust-v4` синхронизированы с `origin`.
- **CI (`v4.3.4`):** полностью зелёный (`Rust v4 Check` + `Rust v4 Build`), опубликованы все 16 артефактов:
  - **Windows:** `UniPlayer_*_x64-setup.exe`, `UniPlayer_*_x64_en-US.msi` (+ `.sig`);
  - **macOS (Apple Silicon):** `UniPlayer_*_aarch64.dmg`, `UniPlayer.app.tar.gz` (+ `.sig`);
  - **Linux:** `UniPlayer_*_amd64.AppImage`, `UniPlayer_*_amd64.deb` (+ `.sig`);
  - **Android:** `UniPlayer-*-android-arm64.apk`;
  - **Фиды обновлений:** `latest.json` (подписанный Tauri updater + верхнеуровневый блок `"android": { url, sha256 }`) и legacy `latest*.yml` (мост обновления со старого Electron v3).
- **Стек:**
  - **Ядро:** Rust `1.85+` (edition `2024`), 14 платформонезависимых крейтов в `rust/crates/` (`unsafe_code`, `clippy::all`, `unwrap_used`, `expect_used`, `panic` = `deny` вне тестов). Ни один крейт ядра не зависит от `tauri` (контролируется в CI).
  - **Оболочка:** Tauri v2 (`rust/apps/tauri-app/`, отдельный workspace).
  - **Android-плагин:** `rust/plugins/android-media/` (Kotlin + Rust).
  - **UI:** React 19 + TypeScript + Tailwind 4 + Zustand + TanStack Query (`src/renderer/src/`, общий UI для Desktop и Android), три языка (`src/renderer/src/i18n/{en,ru,uk}.ts`).
  - **Сервер:** открытый reference API в `server/api/` (Node 24, `node:sqlite`, без зависимостей) + Caddy forward proxy в `server/caddy/`. Продакшн работает на приватном `uniplayer-server` — **никогда не тестировать против `api.uniplayer.org` и `*.sslip.io`**.
  - **Архив:** старый Electron v3.x находится в `old/` (только для справки).

---

## 2. Что реализовано и стабилизировано (`v4.2.x → v4.3.4`)

### 2.1. Аудиодвижки и DSP
- **Desktop (`uniplayer-audio` + `desktop-audio`):** `symphonia + cpal`, собственный HLS M3U8-стример, dual-deck crossfade, 10-полосный biquad EQ, нормализация громкости (`quiet` / `normal` / `loud`), FFT-спектр.
- **Android (`rust/plugins/android-media`):** нативный AndroidX Media3/ExoPlayer `MediaSessionService` (`UniPlayerMediaService.kt`), аппаратный 10-полосный `Equalizer`, `LoudnessEnhancer`, синхронизация состояния и таймлайна в `UniPlayerMediaPlugin.kt`, `WindowInsetsCompat` для безопасных отступов.
- **Whisper AI (`desktop-whisper`):** вынесен за опциональную десктопную Cargo-фичу (на Android не компилируется), отключается/настраивается пользователем в отдельной вкладке настроек.

### 2.2. Авторизация SoundCloud и сохранность сессий (`v4.2.2`, `v4.3.4`)
- **Desktop (`rust/apps/tauri-app/src/sc_auth.rs`):**
  - `auth:window`: изолированное (`incognito`) Tauri-окно WebView с `https://soundcloud.com/signin`, чтение `oauth_token` через `win.cookies()` внутри `spawn_blocking` (обходим дедлок WebView2 на Windows и баг `cookies_for_url` с ведущей точкой `.soundcloud.com` в WKWebView на macOS), авто-переключение в системный браузер при переходе на Google OAuth.
  - `auth:browser` / `auth:browserCancel`: локальный loopback HTTP-сервер на `127.0.0.1` (порты `45821–45823`), триязычная страница-помощник с перетаскиваемой закладкой **UniPlayer** и консольной командой, строгая проверка `Host` и CSRF-nonce, приём токена через `/callback` и диплинк `uniplayer://signin`.
- **Android (`SoundCloudSignInActivity.kt`, `UniPlayerMediaPlugin.kt`, `android_bridge.rs`):**
  - Нативная полноэкранная `AppCompatActivity` с `WebView`, сторонними cookies, очищенным мобильным User-Agent (без `; wv`), safe-area отступами и отслеживанием `CookieManager` → сохранение токена в `EncryptedSharedPreferences` и событие `auth:changed`.
- **Защита от случайных разлогинов (`v4.2.2`):**
  - Правило двух последовательных `401` (интервал 1200 мс) в `uniplayer-sc`, игнор `403`, fallback `.vault-key` в `rust/apps/tauri-app/src/keyring_cipher.rs`, синхронная запись `.commit()` в Android Keystore.

### 2.3. Офлайн-плейлисты (`v4.3.0`)
- **Ядро:** атомарное ref-counted хранилище (`rust/crates/uniplayer-library/src/offline.rs`), загрузчик progressive/HLS с поддержкой отмены и очистки осиротевших файлов (`rust/crates/uniplayer-runtime/src/offline.rs`), offline-first `data:stream` → `file://`, офлайн-фолбэки для `data:playlist`, `data:playlistTracks`, `data:sourceIds`, `data:tracks`.
- **UI:** кнопка скачивания с 4 состояниями и круговым SVG-прогрессом (`OfflineDownloadButton.tsx`), вкладка «Скачанные» в плейлистах, бейджи на треках/карточках, управление кэшем в настройках.

### 2.4. Autopilot v3 и офлайн-нон-стоп (`v4.3.0`)
- **Паритет TS ↔ Rust:** `src/renderer/src/lib/autopilot.ts` + `topup-controller.ts` ↔ `rust/crates/uniplayer-queue/src/autopilot.rs`.
- Дедупликация `related` + `track-station` по `seedId`, классификатор семейств жанров (включая RU/SC-поджанры), асимметричный штраф виральных хабов, фильтр алфавита/аутлайеров, softmax-сэмплинг с инжектируемым RNG, ускоренная реакция на быстрый скип артиста (подчищает оставшиеся треки артиста из очереди).
- Офлайн-режим: канал `offline:tracks` + `fallbackOffline` в `topup-controller.ts` ранжируют локально скачанные треки без спин-ретраев по сети.

### 2.5. Автообновления, упаковка и платформы (`v4.3.1–v4.3.3`)
- **Desktop:** 1-клик подписанный Tauri updater (`update:installNow`).
- **Android (`rust/apps/tauri-app/src/updater.rs`, `UniPlayerUpdateFileProvider.kt`):** проверка `latest.json` (включая фон раз в 6 часов), allowlist HTTPS-хостов GitHub, потоковый прогресс, лимит 250 MiB, SHA-256 верификация, запуск системного установщика APK через `FileProvider` + авто-продолжение после выдачи `REQUEST_INSTALL_PACKAGES`.
- **macOS:** нативные traffic lights, скругления окна, drag-region, `RunEvent::Reopen` по клику на Dock (`rust/apps/tauri-app/tauri.macos.conf.json`), DMG-фон с инструкцией `xattr -cr` (`scripts/make-dmg-bg.mjs`).
- **Android иконка:** перегенерирована под `108dp` adaptive icon safe-zone (`scripts/make-android-icons.mjs`).

### 2.6. Синхронизация, Connect и социалка
- E2E-шифрованный синк (`SCS1` AES-256-GCM + Argon2id + HLC CRDT), мультидевайс-управление в стиле Spotify Connect (`/v1/connect/*`), комнаты прослушивания (SSE), Мастерская тем, подписки с привязкой к аккаунту, адаптивная мобильная оболочка (`MobileShell.tsx`).

---

## 3. Известные хвосты, риски и точки для аудита / предложений

Ниже области, где ревью со стороны или точечные улучшения дадут наибольший эффект:

1. **Лендинг `https://uniplayer.org` не передеплоен с 9 декабря:**
   - Живой Cloudflare Pages всё ещё отдаёт бандл от коммита `dcec2b0` со старым регексом `/arm64\.dmg$/i`, из-за чего сайт не видит `UniPlayer_*_aarch64.dmg` (хотя в `landing/src/release.ts` это уже исправлено на `/(?:arm64|aarch64)\.dmg$/i`).
   - В репозитории нет workflow автодеплоя `landing/` на Cloudflare Pages; тексты в `landing/src/i18n.ts` местами отстали от v4 (упоминают, что Android «в работе», а macOS не обновляется сам).
2. **Дублирование исполнения Autopilot (TS vs Rust):**
   - Рантайм плеера сейчас вызывает TS-версию (`src/renderer/src/lib/autopilot.ts`), а Rust-порт (`uniplayer-queue/src/autopilot.rs`) поддерживается параллельно ради паритета и будущего нативного UI. Стоит рассмотреть перевод исполнения напрямую на Rust IPC, чтобы убрать двойную поддержку.
3. **Вход в SoundCloud через Google на Android (`SoundCloudSignInActivity`):**
   - Email/password, Apple и Facebook работают во встроенном Android `WebView`, но Google часто блокирует embedded WebView (`403 disallowed_useragent`) даже при удалении `; wv`. Нужно проверить на реальных устройствах и при необходимости добавить понятную подсказку (вход по email/паролю или синк через аккаунт UniPlayer).
4. **Крайние кейсы офлайн-плейлистов:**
   - Нет авто-докачки новых треков при обновлении скачанного плейлиста и нет предварительной проверки свободного места на диске.
   - На Android загрузка идёт из процесса приложения без выделенного `WorkManager` / Foreground Service — при свёрнутом экране на длинных плейлистах (200+ треков) ОС может усыпить процесс.
   - Требуется живая проверка точности `seek` по склеенным HLS-файлам (MPEG-TS / ADTS AAC) через `file://` в ExoPlayer и Symphonia.
5. **macOS без Apple Developer notarization и без Intel-сборки:**
   - Автообновления через Tauri updater подписаны minisign и работают в 1 клик, но первичная установка `.dmg` требует `xattr -cr` из-за Gatekeeper. Сборка выпускается только для `aarch64` (Apple Silicon).
6. **iOS-цель:**
   - В `rust/apps/tauri-app/src/lib.rs` для `target_os = "ios"` стоят заглушки (`NoopAudioBackend`, отсутствие Keychain `SecretVault` и `auth:window`). Ядро `rust/crates/` готово к UniFFI / SwiftUI, но платформенная реализация ещё не начата.
7. **Бандл фронтенда и документация:**
   - `npm run build` выдаёт 3 предупреждения Vite о смешанном static + dynamic import (`Login.tsx`, `Library.tsx`, `player.ts`) и крупные чанки `SteamImport` (~576 kB) / `index` (~567 kB).
   - `INFO.md` описывает состояние на `v4.2.3` — при следующем обновлении документации стоит перенести в него модули `v4.3.0–v4.3.4` (`offline.rs`, `sc_auth.rs`, `SoundCloudSignInActivity.kt`, Android updater).
8. **CI-покрытие Android на PR:**
   - `rust-v4-check.yml` проверяет `cargo check --target aarch64-linux-android` для крейтов ядра, но не компилирует `rust/apps/tauri-app` под Android и не прогоняет Gradle/Kotlin-проверку `rust/plugins/android-media` (они проверяются только при релизной сборке в `rust-v4-build.yml`).

---

## 4. Команды локальной проверки

```bash
# Фронтенд
npm run typecheck && npm run lint && npm test && npm run build

# Rust-ядро (14 крейтов)
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
cargo clippy --manifest-path rust/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --manifest-path rust/Cargo.toml --workspace

# Tauri-оболочка
cargo fmt --manifest-path rust/apps/tauri-app/Cargo.toml --all -- --check
cargo clippy --manifest-path rust/apps/tauri-app/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path rust/apps/tauri-app/Cargo.toml
```

> На машинах с ограниченным местом на SSD добавляйте `--config 'build.incremental=false'` и очищайте `rust/target` / `rust/apps/tauri-app/target` после прогона.
