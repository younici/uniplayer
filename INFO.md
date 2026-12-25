# INFO.md: Техническая справка по проекту UniPlayer для ИИ-агентов

> Обязательные правила работы, запреты (live-сервер, DRM/антибот, секреты, пуш/релизы) и базовые соглашения находятся в [`AGENTS.md`](AGENTS.md) (на него также ссылается [`CLAUDE.md`](CLAUDE.md)). Этот документ дополняет их подробной картой архитектуры, модулей, контрактов и технических деталей всего репозитория.

---

## 1. Общее описание и стек

**UniPlayer** (`package.json`: `"name": "uniplayer"`, актуальная версия указана в `package.json`, лицензия `GPL-3.0-only`) — кроссплатформенный (Windows, macOS 13+, Linux) неофициальный десктопный клиент SoundCloud с собственным легковесным бэкендом (`server/`).

### Технологический стек

| Слой | Технологии и версии (из `package.json` и `server/api/package.json`) |
|---|---|
| Оболочка и сборка | Electron `44.7.2`, `electron-vite` `6.0.0`, Vite `8.3.4`, `electron-builder` `26.15.3`, `electron-updater` `6.8.9` |
| Язык | TypeScript `6.0.3` (`strict: true`, `noUncheckedIndexedAccess: true`), ESM (`"type": "module"`) |
| UI (Renderer) | React `19.3.1`, Tailwind CSS `4.3.3` (`@tailwindcss/vite`), Zustand `5.0.15`, `@tanstack/react-query` `5.104.2`, `@tanstack/react-virtual` `3.14.19`, `framer-motion` `14.2.0` |
| Аудио и медиа | `hls.js` `1.7.3` (`hls.js/light` для AAC HLS), Web Audio API (10-полосный EQ + анализатор спектра), `music-metadata` `12.2.1`, `mediabunny` `^1.62.1` |
| Локальный ML (Auto-sync текстов) | `@huggingface/transformers` `4.3.1` + `onnxruntime-node` `1.30.0` (отдельный `utilityProcess`, модели Whisper `base` / `small`) |
| Криптография синхронизации | Node `crypto` (AES-256-GCM, HKDF, SHA-256/HMAC) + `hash-wasm` `4.12.0` (Argon2id WASM в Electron) |
| Сервер (`server/`) | Node.js `>=24.7` (запуск `.ts` напрямую без npm-зависимостей, `node:crypto` `argon2Sync` для тестов синка), встроенный `node:sqlite`, Caddy (HTTPS + forward proxy с ACL) |
| Линтинг и тесты | ESLint `10.12.0` (`eslint.config.mjs`), `node --test "src/**/*.test.ts"` |

---

## 2. Архитектура процессов и границы безопасности

Проект строго разделён на процессы Electron и серверный API:

1. **Main Process (`src/main/`)**
   - Имеет полный доступ к Node.js, ФС (`app.getPath("userData")`), сети (`electron.net`, `session`), `safeStorage`, трею, глобальным хоткеям и дочерним процессам.
   - Общается со всеми внешними сервисами: SoundCloud `api-v2`, LRCLIB, Better Lyrics, Unison, сервисами импорта, GitHub Releases и сервером `uni player`.
   - Изолирует SoundCloud-сессию в отдельной partition (`persist:soundcloud`, `scSession()`).

2. **Preload (`src/preload/index.ts`)**
   - Собирается в CJS (`out/preload/index.cjs`), так как в окне включён `sandbox: true`.
   - Экспонирует в `window.sky` только методы из `SkyBridge` (`platform`, `invoke`, `on`, `pathOf`), проверяя каждый канал по allowlist `INVOKE_CHANNELS` и `EVENT_CHANNELS` из `src/shared/ipc.ts`.

3. **Renderer Process (`src/renderer/src/`)**
   - Работает при `sandbox: true`, `contextIsolation: true`, `nodeIntegration: false`, `backgroundThrottling: false`.
   - В production-сборке инжектится строгий `Content-Security-Policy` (`electron.vite.config.ts`).
   - Не имеет прямого доступа к дискам, токенам, секретам или адресу встроенного прокси: всё идёт через `window.sky.invoke(...)` (обёрнуто в `src/renderer/src/lib/sky.ts` → `call()` / `on()`).

4. **Shared (`src/shared/`)**
   - Общие типы, интерфейсы провайдера и **единый IPC-контракт** (`src/shared/ipc.ts`).
   - В `src/shared/ipc.ts` есть compile-time проверка `_channelsComplete`: если канал добавлен в `InvokeMap` или `EventMap`, но забыт в `INVOKE_CHANNELS` или `EVENT_CHANNELS`, TypeScript не скомпилируется.

5. **Lyrics Worker (`src/main/lyrics-sync/worker.ts`)**
   - Отдельная точка входа в `electron.vite.config.ts` (`lyrics-worker`), запускаемая через Electron `utilityProcess`.
   - Загружает `@huggingface/transformers` + нативный `onnxruntime-node` (подменяя `sharp` на заглушку `src/main/lyrics-sync/no-sharp.ts`, чтобы не тянуть обработку изображений).
   - Выгружается через `IDLE_MS = 10_000` после последнего задания, так как держит 300–500 МБ ОЗУ.

6. **Кастомные протоколы Electron** (регистрируются до `ready` в `src/main/system/background.ts` через `registerBackgroundScheme()`):
   - `scbg://file/<name>` и `scbg://import/<token>`: пользовательские фоны (изображения/GIF/видео, до 300 МБ) из `userData/backgrounds` и временный импорт видео из Steam Wallpaper Engine, с поддержкой HTTP Range (`206 Partial Content`) для перемотки видео и `videoFit`.
   - `sclocal://file/<id>` и `sclocal://cover/<id>`: локальные аудиофайлы и извлечённые обложки из `local-covers/<id>.jpg`.
   - `uniplayer://`: deep-link протокол (браузерный вход в SoundCloud, инвайты друзей `uniplayer://friend/SKY-XXXXX`).

---

## 3. Структура репозитория и карта модулей

### 3.1. Корень и конфигурация

| Файл / папка | Назначение |
|---|---|
| `AGENTS.md`, `CLAUDE.md` | Правила разработки для людей и ИИ-агентов |
| `README.md`, `SECURITY.md`, `LICENSE` | Документация, политика безопасности (запрет тестов на `*.sslip.io`), GPL-3.0 |
| `electron.vite.config.ts` | Конфигурация main, preload, renderer; инжект `__SC_PROXY__`, `__SC_API__`, `__APP_VERSION__`, CSP; алиасы `@shared`, `@`, `@assets`, `sharp` |
| `tsconfig.json`, `tsconfig.node.json`, `tsconfig.web.json` | Раздельная проверка типов для Node/main/preload/shared и Web/renderer/shared |
| `eslint.config.mjs` | ESLint 10 + `typescript-eslint` + `eslint-plugin-react-hooks` (игнорирует `out/**`, `dist/**`, `node_modules/**`, `design/**`) |
| `proxy.local.json`, `server.local.json` | Git-ignored build-time конфиги встроенного прокси и адреса API-сервера |
| `assets/`, `resources/`, `build/` | SVG/PNG иконки, шрифты (`midnight-creepy`, `space-grotesk`, `onest`, `special-elite`, `pt-mono`), текстуры облаков/шума, кнопки панели задач Windows (`thumb-*.png`) |
| `design/` | Прототипы дизайна, HTML/CJS генераторы логотипов и редизайна (игнорируются ESLint) |
| `.github/workflows/build.yml` | CI-сборка macOS (`.dmg`, `.zip` для arm64/x64) и Linux (`.AppImage`, `.deb` для x64) с smoke-проверкой запуска за 25 с |

### 3.2. `src/shared/`: общий контракт

| Файл | Что содержит |
|---|---|
| `ipc.ts` | `InvokeMap`, `EventMap`, `INVOKE_CHANNELS`, `EVENT_CHANNELS`, `SkyBridge`, `Prefs`, `PREFS_DEFAULTS`, `withPrefDefaults()`, `Look`, `SpectrumLook`, `EQ_BANDS`, `RendererState` |
| `types.ts` | Доменные сущности (`Track`, `Playlist`, `User`, `StreamInfo`, `Lyrics`, `SyncStatus`, `ScImportStatus`, `ImportItem`, `ImportMatch`, `AppErrorInfo`), `LOCAL_TRACK_BASE = 9_000_000_000_000_000`, `isLocalTrack()`, `artwork()` |
| `provider.ts` | Интерфейс `MusicProvider`, `SearchKind`, `MAX_SOURCE_IDS = 10_000` |
| `social.ts` | Типы мессенджера (`SocialTrack`, `SocialProfile`, `Friend`, `Message`, `SocialUpdate`), комнат (`Room`, `RoomOp`, `RoomState`, `RoomInvite`), Мастерской тем (`ThemeLook`, `WsTheme`, `WsThemeFull`, `WsReported`, `ModRoles`) |
| `roomSync.ts` | Чистая математика рассинхрона в комнатах: `roomPosition()`, `correction()` (дрейф в ±5% скорости, прыжок `seek` за пределами порога `FAR = 1.5` / `SETTLING_FAR = 0.3`, `SEEK_LEAD = 0.12`) |
| `fitTiming.ts` | Подгонка существующих таймингов текста под другую загрузку трека (`scale * t + shift`) |
| `platform.ts` | Определение macOS (`isMac()`) в main, preload и renderer |

### 3.3. `src/main/`: Electron Main Process

- **Запуск, окно, i18n, демо**:
  - `boot.ts` — фиксирует `scriptStartMs` для профилирования времени старта.
  - `index.ts` — обработка single-instance lock, аргументов запуска и `scplayer://`, миграция `userData` со старого имени `"sky player"`, `SKY_PROFILE`, `SKY_DEMO=1`, `memorySaver` (`app.disableHardwareAcceleration()` до `ready`), регистрация всех IPC-хендлеров с валидацией аргументов, восстановление при проблемах с ключом `safeStorage` (`restartForKey()`), инициализация подсистем.
  - `windows/main-window.ts` — создание frameless `BrowserWindow` (`1240×800`, min `900×600`), настройка titleBarOverlay (Windows `TITLEBAR_HEIGHT = 48`), `trafficLightPosition` (macOS), `frame: false` (Linux), отслеживание `win:activity` (`active` / `blurred` / `hidden`), блокировка посторонней навигации.
  - `demo.ts` — `DemoProvider` для разработки без сети (`SKY_DEMO=1`).
  - `i18n.ts` — системные сообщения main-процесса (ошибки импорта, прокси, диалоги).

- **SoundCloud (`src/main/soundcloud/`)**:
  - `index.ts` — связывает `ClientId`, `SessionAuth`, `ScHttp`, `WebSessionProvider`, реализует `authStatus()`.
  - `web-session-provider.ts` — реализация `MusicProvider` поверх неофициального `api-v2` SoundCloud (с кэшем треков/плейлистов, метаданных потоков `streamMeta`, пагинацией, `getAlternatives()`).
  - `client-id.ts` — извлечение и кэширование (3 дня) публичного `client_id` из JS-бандлов `soundcloud.com`.
  - `http.ts` — HTTP-клиент над `scSession().fetch`, обработка 401/403/429/DataDome `verify`, перепривязка куки-токена.
  - `session.ts`, `session-auth.ts`, `browser-signin.ts`, `browser-signin-url.ts` — изолированная сессия, окно входа `auth:window` на `persist:soundcloud`, локальный loopback-сервер `127.0.0.1` для браузерного входа, парсер токенов `parseFlexibleToken` и окно проверки DataDome (`auth:check`) на `soundcloud.com`.
  - `stream.ts` — выбор транс coding-потока (HLS/progressive, high/low).
  - `mappers.ts`, `errors.ts` — маппинг сырых объектов SoundCloud в `@shared/types`, классификация ошибок `ErrorCode`.
  - `match.ts`, `alternatives.ts` — поиск и звуковое/метаданное ранжирование альтернативных загрузок для DRM/30-сек превью (`ALT`), кэш в `userData/alternatives.json` (30 дней для найденных, 24 ч для пустых, до 5000 записей).

- **Локальная библиотека и хранилища (`src/main/`)**:
  - `local-tracks.ts` — добавление аудиофайлов (`.mp3`, `.m4a`, `.aac`, `.flac`, `.ogg`, `.opus`, `.wav`, до 5000 файлов), чтение тегов и обложек через `music-metadata`, сохранение в `local-tracks.json` и `local-covers/`, выдача через `withLocalTracks()`.
  - `local-playlists.ts`, `playlist-parts.ts` — локальные плейлисты (`id` вида `local-<hex>`), копирование плейлистов SoundCloud с разбивкой по 500 треков (`MAX_TRACKS`), экспорт/импорт в JSON-файл.
  - `local-likes.ts` — локальные лайки треков (`local-likes.json`) и сохранённые/скрытые альбомы и плейлисты; обёртывает провайдер через `withLocalLikes()`.
  - `local-follows.ts` — локальная копия подписок (`follows.json`), наполняется автоимпортом из SoundCloud и синхронизируется между устройствами.
  - `local-history.ts` — локальная история прослушивания (`local-history.json`: до 300 треков, 100 плейлистов и 100 станций), синхронизируется между устройствами через CRDT-документ `history` (`src/main/sync/docs.ts`, `src/main/sync/engine.ts`, тесты `src/main/sync/history.test.ts`, настройка `syncHistory`, событие `history:changed`).
  - `store/index.ts`, `store/json-file.ts` — отложенная атомарная запись JSON (`settings.json` и др.).
  - `store/secrets.ts` — хранение чувствительных ключей (`sessionToken`, `socialSecret`, `vaultKey`, `accountSession`, `proxyPassword`, `moderatorToken`, `backupKey` и др.) в `secrets.bin` через `safeStorage` (DPAPI/Keychain/keyring, на Linux без keyring — fallback `basic_text`), с хранением `~old` версий аккаунтных секретов для автовосстановления.

- **Тексты песен и локальный Auto-sync**:
  - `lyrics.ts` — каскадный поиск текстов: 1) Better Lyrics (`betterlyrics.org`), 2) Unison, 3) LRCLIB (`lrclib.net`, лимит 3 одновременных запроса), плюс пользовательские (`own`) и одобренные модерацией (`community`). Парсинг LRC и очистка шумных названий треков SoundCloud.
  - `ttml.ts` — собственный парсер TTML без XML-зависимостей (строки, пословные/послоговые тайминги, фоновый вокал `ttm:role="x-bg"`).
  - `lyrics-sync/` (`index.ts`, `worker.ts`, `align.ts`, `timing.ts`, `model-files.ts`, `no-sharp.ts`) — загрузка моделей Whisper (`base` / `small`) в `userData/models` с проверкой SHA-256, выравнивание обычного текста или подгонка таймингов другого релиза (`fitTiming`), кэш результатов (версия `ALIGN_VERSION = 7`). Недоступно на Intel Mac (`darwin && x64`).

- **Импорт плейлистов (`src/main/import/`)**:
  - `sources.ts`, `parse.ts`, `vk.ts` — парсинг ссылок и текстовых списков (`Artist — Title`) без авторизации пользователя: Yandex Music (`api.music.yandex.net`), Spotify (`open.spotify.com/embed` — до 100 треков или списком ссылок), YouTube Music (`music.youtube.com/youtubei`), VK Music (через окно/букмарклет). Поиск соответствий на SoundCloud (`import:match`).

- **Социальные функции, комнаты и синхронизация**:
  - `social.ts` — работа с сервером `uni player` (`__SC_API__` или `SC_API`): мессенджер по кодам `SKY-XXXXX` (`X-Instance` для нескольких устройств с одним кодом), обмен треками и локальными плейлистами, "слушаю сейчас", анонимный пинг и топ прослушиваний, Мастерская тем и модерация, хранение состояния в `social.json`.
  - `rooms.ts` — комнаты совместного прослушивания: SSE-поток `/v1/rooms/:id/events` с экспоненциальным реконнектом, измерение смещения часов сервера (медиана 5 запросов к `/v1/rooms/time`), переподключение к комнате при перезапуске (`room.json`).
  - `connect.ts` — управление воспроизведением между устройствами в стиле Spotify Connect: держит SSE-поток `/v1/connect/events` при активной сессии аккаунта, санитизирует входящие данные хаба и команды (`connect:state`, `connect:command`, `connect:transfer`) и ретранслирует снимки состояния и передачу управления на сервер.
  - `sync/` (`engine.ts`, `merge.ts`, `docs.ts`, `crypto.ts`, `argon2.ts`, `accounts.ts`, `sc-import.ts`, `import-core.ts`) — E2E-шифрованное хранилище (vault):
    - Документы CRDT (`likes`, `playlist` по документу на плейлист, `lyrics` в 16 шардах, `secrets`, `follows`, `history`), слияние по HLC-меткам `(at, by)` и tombstone-удалениям (живут 180 дней).
    - Шифрование AES-256-GCM с форматом `"SCS1"`, ключи из кода восстановления (32 символа Crockford base32) либо из пароля (Argon2id + HKDF → `authKey` и `kek` для обёртки DEK).
    - Автоматический фоновый импорт лайков/плейлистов/подписок из SoundCloud в аккаунт `uni player` (`sc-import.ts`, раз в 6 часов при двойном входе).

- **Системные модули (`src/main/system/`)**:
  - `proxy.ts` — режимы прокси `auto`, `system`, `direct`, `custom`, `builtin`. В режиме `builtin`/`auto` пропускает напрямую хосты из списка `DIRECT` (GitHub, LRCLIB, Better Lyrics, HuggingFace, Yandex, Spotify, YouTube, Steam и адрес своего API-сервера), отправляя через встроенный прокси только SoundCloud и его антибот-домены.
  - `net-trouble.ts`, `netcheck.ts` — автоматическое переключение на встроенный прокси в режиме `auto` и сетевая диагностика.
  - `updater.ts`, `updater-check.ts` — автообновление через `electron-updater` (GitHub `younici/uniplayer`, проверка каждые 6 ч; portable-версия только уведомляет).
  - `background.ts`, `steam-wallpaper.ts`, `steam-path.ts` — выбор фонов и поиск видео-обоев Wallpaper Engine в локальной библиотеке Steam Workshop.
  - `tray.ts`, `thumbar.ts`, `hotkeys.ts`, `autostart.ts`, `discord.ts` (RPC через локальный pipe/socket без сервера), `notify.ts`, `track-popup.ts`, `linux.ts` (интеграция AppImage в меню/схемы), `log.ts`, `diagnostics.ts` (отчёт для багрепортов).

### 3.4. `src/renderer/src/`: React UI и аудиодвижок

- **Точка входа**: `main.tsx` (гидратация настроек, запуск подсистем, регистрация `window.__sc` в dev/`?sc-debug`, запуск `initAnimationClock`) и `App.tsx` (оболочка `s-shell`: `StudioTitleBar`, `StudioSidebar`, `ScreenFor`, `StudioQueue`, `StudioPlayerBar`, `NowPlaying`, модалки и тосты).
- **Аудиодвижок (`audio/engine.ts`, `audio/prefs.ts`)**:
  - Два `<audio>`-элемента (`Deck`) для плавного crossfade.
  - Динамическая подгрузка `hls.js/light` для HLS-потоков, однократное переполучение протухшего signed stream URL на лету с сохранением позиции.
  - Web Audio (`AudioContext`, 10-полосный `BiquadFilterNode` для `EQ_BANDS`) создаётся лениво только при включении эквалайзера и уходит в `suspend()` через 1.5 с паузы.
- **Zustand-сторы (`state/`)**:
  - `player.ts` — очередь, `pending` ID треков, честный shuffle (`original`), `autoFrom` (автопилот), управление заменами (`useSubs`, `ALT`-треки), синхронизация снимка плеера с main и комнатой (`roomPlayer`).
  - `nav.ts` — навигация по секциям с историей back/forward и сохранением последнего роута внутри секции (`last`).
  - `room.ts` — состояние комнаты прослушивания и подстройка скорости/позиции аудио через `@shared/roomSync`.
  - `connect.ts` — клиентская часть Spotify Connect–подобного удалённого управления: зеркалирует состояние из `src/main/connect.ts`, отправляет снимки воспроизведения с дебаунсом и применяет удалённые команды без эхо-петель.
  - `settings.ts`, `auth.ts`, `social.ts`, `likes.ts`, `import.ts`, `sleep.ts`, `ui.ts`, `dialog.ts`, `check.ts`, `viewState.ts`.
- **Autopilot v2 (`lib/autopilot.ts`)**: режимы `AutopilotMode`, нормализация названий и `primaryArtistKey`, фильтрация изменённых версий и немузыкального шума (`isAlteredVersion`), ранжирование кандидатов с учётом `playability`.
- **Данные и кэш (`api/queries.ts`)**: обёртки TanStack Query над IPC `data:*`.
- **Оформление и производительность**:
  - `lib/activity.ts` выставляет `<html data-activity="active|blurred|hidden">`; при `hidden` CSS-анимации, canvas/WebGL (`LivingBackdrop`, `Spectrum`) и фоновые циклы останавливаются.
  - `lib/animClock.ts` выравнивает декоративные CSS-анимации на единую сетку 24 fps (`1000 / 24` мс).
  - `lib/look.ts` и `lib/cover-tint.ts` извлекают палитру из обложки/фона методом k-means (40×40) и обновляют CSS-переменные только при изменении.
  - Локализация (`i18n/en.ts`, `i18n/ru.ts`, `i18n/uk.ts`, `i18n/index.ts`): все строки UI обязаны быть во всех трёх словарях (проверяется типом `Dict`).

### 3.5. `server/`: бэкенд и Caddy-прокси

- **`server/api/src/`** (Node 24, порт по умолчанию `8080`, БД SQLite `DATA_DIR/sc-player.db` в WAL-режиме):
  - `main.ts` — HTTP-сервер, rate limit на IP (`300` req/min).
  - `db.ts` — таблицы `devices`, `friends`, `messages`, `listening`, `pings`, `online`, `backups`, `themes`, `theme_votes`, `lyrics` (плюс таблицы аккаунтов/хранилища).
  - `routes.ts` — маршруты `/v1/health`, `/v1/invite/:code`, `/v1/register`, `/v1/me`, `/v1/friends*`, `/v1/send`, `/v1/updates`, `/v1/chat/*`, `/v1/messages/*`, `/v1/ping`, `/v1/online`, `/v1/backup/*`, `/v1/listening`, `/v1/stats`, `/v1/themes*` (валидация CSS тем и проверка байтов изображений/видео до 25 МБ; 3 репорта скрывают тему), `/v1/lyrics*`, `/v1/admin/*` (`ADMIN_TOKEN`, `ADMIN_TOKEN_LYRICS`, `ADMIN_TOKEN_WORKSHOP`).
  - `rooms.ts`, `room-routes.ts` — комнаты совместного прослушивания в памяти + SSE-стриминг `/v1/rooms/:id/events`.
  - `account.ts`, `vault.ts` — аккаунты `uni player` (соль, параметры Argon2id, HMAC от `authKey` с `SCP_ACCOUNT_PEPPER`, обёрнутый DEK, список устройств) и зашифрованные документы vault с оптимистичной блокировкой (`If-Match` / `409`).
  - `http.ts`, `instances.ts` — разбор тела запроса, ошибки, rate limiting, трекинг активных инстансов.
- **`server/caddy/Caddyfile`**:
  - Forward proxy с базовой авторизацией (`SCP_USER` / `SCP_PASS`), маскировкой (`probe_resistance {$SCP_SECRET_HOST}`), и жёстким ACL только на `soundcloud.com`, `*.soundcloud.com`, `*.sndcdn.com`, `*.soundcloud.cloud`, `*.datadome.co`, `*.captcha-delivery.com`, `lrclib.net`.
  - Reverse proxy на `api:8080` для `/v1/*` (`flush_interval -1` для SSE в `/v1/rooms/*/events`, `max_size 26MB` для загрузок тем).
  - Сжатие `zstd`/`gzip` только для JSON и `text/plain` (чтобы не буферизировать `text/event-stream`).

### 3.6. `scripts/`: вспомогательные утилиты

- `dist.mjs` — запускает `npm run lint`, `npm run build` и `electron-builder --publish never` с именами артефактов вида `sc-player-setup-v2.4.exe` / `sc-player-v2.4-arm64.dmg` / `sc-player-v2.4-x86_64.AppImage` и т. д.
- `sync-vectors.ts` — генерирует/проверяет `server/api/test/vectors.json` (кросс-проверка Argon2id из `node:crypto` и `hash-wasm` + криптовекторы для клиентов).
- `make-icon.mjs`, `make-clouds.mjs` — генерация PNG-иконок и спрайтов облаков/текстур.
- `stats.mjs` — статистика загрузок релизов из GitHub API (`npm run stats`).

### 3.7. Единый вход SoundCloud и кросс-девайсная синхронизация (Desktop + iOS/Android)

- **Три пути входа на десктопе**:
  1. `auth:window` (`SessionAuth.signInWindow()`): открывает `https://soundcloud.com/signin` в изолированной сессии `persist:soundcloud`, отслеживает появление cookie `oauth_token` и автоматически закрывает окно после входа.
  2. Браузерный вход (`browser-signin.ts`): поднимает локальный HTTP-сервер строго на `127.0.0.1:45821` (с фолбэком `45822`, `45823`, `0`), проверяет CSRF `nonce` через `timingSafeEqual` и отдаёт `Cache-Control: no-store` / `Referrer-Policy: no-referrer`. Если `nonce` отсутствует или устарел (например, старая закладка), перед принятием токена запрашивается подтверждение через `dialog.showMessageBox`.
  3. `auth:token` / `auth:paste`: принимает токен напрямую или из буфера обмена (читается только по явному клику и очищается при успехе) через `parseFlexibleToken()` (`uniplayer://`, `scplayer://`, `127.0.0.1/callback`, `oauth_token=...` или голый токен).
- **Кросс-девайсная синхронизация и мобильные клиенты (iOS/Android)**:
  - Сессия SoundCloud хранится как LWW-регистр `secrets.scToken` в E2E-шифрованном документе `secrets` (`src/main/sync/docs.ts`, `AES-256-GCM`, формат `"SCS1"`): для `uniplayer-server` хранилище остаётся zero-knowledge. Локальный выход (`auth:logout`) сохраняет `ignoredScToken` в памяти, чтобы не разлогинивать другие устройства и не входить повторно при следующем синке.
  - Нативные клиенты используют те же два пути: iOS (`WKWebView`, отслеживающий cookie `oauth_token` на `.soundcloud.com` с сохранением в Keychain) и Android (`WebView` + `CookieManager` с сохранением в Keystore), а также общий vault-синк `secrets.scToken` через аккаунт UniPlayer.

---

## 4. Критические правила и подводные камни при изменениях

1. **Добавление IPC-канала**:
   - Добавить сигнатуру в `InvokeMap` или `EventMap` и имя канала в `INVOKE_CHANNELS` или `EVENT_CHANNELS` в `src/shared/ipc.ts`.
   - Зарегистрировать `handle("channel", ...)` в `src/main/index.ts` с обязательной проверкой типов входных аргументов (renderer считается недоверенным, `e.senderFrame.url` проверяется `isAppUrl`).
2. **Добавление нового внешнего домена в main/renderer**:
   - Если запрос не относится к SoundCloud и не является сервером `__SC_API__`, его домен **нужно добавить в массив `DIRECT`** в `src/main/system/proxy.ts` — иначе у пользователей с режимом прокси `builtin` или `auto` запрос упрётся в ACL Caddy и упадёт.
3. **Локальные треки и локальные плейлисты**:
   - Треки с компьютера имеют `id >= LOCAL_TRACK_BASE` (`isLocalTrack(id)`), плейлисты — `id` с префиксом `local-` (`isLocal(id)`).
   - Никогда не передавайте локальные треки в SoundCloud API, мессенджер (`socialTrack`), комнаты прослушивания (`roomOp`) или Discord cover URL.
4. **Трёхъязычность интерфейса**:
   - Любая новая строка UI добавляется одновременно в `src/renderer/src/i18n/en.ts`, `src/renderer/src/i18n/ru.ts` и `src/renderer/src/i18n/uk.ts`. Системные тексты main-процесса — в `src/main/i18n.ts`.
5. **Производительность и рендеринг**:
   - Не анимируйте наследуемые CSS custom properties на `<html>` каждый кадр.
   - Уважайте `win:activity` (`useActivity()`, `subscribeActivity()`, `[data-activity]`) и режим `memorySaver` / `look.lite`.
6. **Build-time константы и приватные файлы**:
   - `proxy.local.json` и `server.local.json` читаются в `electron.vite.config.ts` и встраиваются как `__SC_PROXY__` и `__SC_API__`. Без них приложение собирается с `null` (соответствующие настройки прокси/сервера просто скрываются).
   - Для локальной разработки с локальным сервером используйте переменную `SC_API=http://127.0.0.1:8099`.

---

## 5. Команды разработки, проверки и тестирования

### Клиентское приложение

```bash
npm install
npm run dev                      # Electron + Vite dev-режим
SKY_PROFILE=test npm run dev     # Изолированная папка userData ("uni player test")
SKY_DEMO=1 npm run dev           # Режим с мок-данными (DemoProvider) без сети
SC_API=http://127.0.0.1:8099 npm run dev  # Работа с локальным сервером
SKY_DEBUG_STORES=1 npm run start # Экспорт window.__sc в собранном приложении

npm run typecheck                # tsc для tsconfig.node.json и tsconfig.web.json
npm run lint                     # ESLint по всему проекту
npm test                         # Unit-тесты: node --test "src/**/*.test.ts"
npm run build                    # typecheck + electron-vite build → out/
npm run dist                     # lint + build + electron-builder → dist/
```

### Существующие unit-тесты (`npm test`)
- `src/shared/`: `fitTiming.test.ts`, `platform.test.ts`, `prefs.test.ts`, `roomSync.test.ts`
- `src/main/`: `playlist-parts.test.ts`, `ttml.test.ts`, `import/parse.test.ts`, `lyrics-sync/align.test.ts`, `soundcloud/browser-signin.test.ts`, `soundcloud/match.test.ts`, `sync/import.test.ts`, `sync/sync.test.ts`, `system/steam-wallpaper.test.ts`, `system/updater.test.ts`

### Локальный сервер и серверные тесты (`server/api/`)

Требуется Node.js 24+:

```bash
cd server/api
DATA_DIR=./data-dev PORT=8099 TRUST_PROXY=0 \
  ADMIN_TOKEN=dev-admin-token-0123456789 \
  ADMIN_TOKEN_LYRICS=dev-lyrics-token-0123456789 \
  ADMIN_TOKEN_WORKSHOP=dev-workshop-token-0123456789 \
  SCP_ACCOUNT_PEPPER=dev-account-pepper-0123456789abcdef \
  node src/main.ts
```

Интеграционные и unit-проверки сервера (выполнять **только против локального сервера**, никогда против `*.sslip.io`):
```bash
# End-to-end smoke-тест API (использовать тестовые токены, с которыми поднят сервер)
ADMIN_TOKEN=dev-admin-token-0123456789 \
  ADMIN_TOKEN_LYRICS=dev-lyrics-token-0123456789 \
  ADMIN_TOKEN_WORKSHOP=dev-workshop-token-0123456789 \
  node server/api/test/smoke.ts http://127.0.0.1:8099

# Тесты комнат и криптовекторов
node --test server/api/test/rooms.test.ts
node scripts/sync-vectors.ts
```

---

## 6. Изменения текущей сессии (2026-12-07)

В ходе сессии серверная часть была переписана на Rust, а доступ к **Комнатам прослушивания** (`/v1/rooms*`) и **Мастерской тем** (`/v1/themes*`) переведён на токен-подписку с оплатой через **Telegram Stars (`XTR`)**.

### 6.1. Rust API-сервер (`server/api-rs/`)
Полная замена логики `server/api/` на Rust (`axum` + `sqlx` SQLite) с поддержкой платных подписок:
- **Структура модулей**:
  - `src/main.rs`, `src/state.rs`, `src/db.rs`, `src/http_util.rs`, `src/instances.rs`
  - `src/routes.rs`, `src/rooms.rs`, `src/room_routes.rs`, `src/account.rs`, `src/vault.rs`, `src/subscription.rs`
  - `Cargo.toml`, `Cargo.lock`, `Dockerfile` (multi-stage `rust:1-bookworm` → `debian:bookworm-slim`, запуск от `appuser` UID `10001`).
- **Подписки (`src/subscription.rs` и `src/db.rs`)**:
  - Таблицы БД: `subscriptions`, `subscription_devices`, `subscription_payments` (индекс `sub_devices_sub`).
  - Тарифы (`30` дней): `basic` — **75 ⭐ / 2 устройства**, `pro` — **125 ⭐ / 5 устройств**, `max` — **225 ⭐ / 10 устройств**.
  - Токены вида `scp_sub_...` хранятся в БД только как SHA-256 хэши (`token_hash`).
  - Клиентские эндпоинты: `POST /v1/subscription/activate`, `GET /v1/subscription/status`, `POST /v1/subscription/deactivate`. При превышении лимита устройств — `409 device_limit_reached`.
  - Внутренние эндпоинты бота (заголовок `Authorization: Bot <SUBSCRIPTION_BOT_SECRET>`, сравнение через `subtle::ConstantTimeEq`):
    - `GET /v1/internal/subscriptions/by-tg/{tg_user_id}`
    - `POST /v1/internal/subscriptions/activate` (идемпотентность по `chargeId`, продление/апгрейд без сброса токена, при даунгрейде выселяются самые старые устройства и их участники кикаются из активных комнат)
    - `POST /v1/internal/subscriptions/rotate` (перевыпуск токена, сброс привязанных устройств и кик из комнат)
    - `DELETE /v1/internal/subscriptions/by-tg/{tg_user_id}` (удаление подписки, немедленная инвалидация токена и кик из комнат).
  - Гейтинг в `src/room_routes.rs` и `src/routes.rs`: без активной подписки маршруты комнат (кроме `/v1/rooms/time` и `/v1/rooms/{id}/leave`) и пользовательские маршруты Мастерской (кроме `DELETE /v1/themes/{id}` и админ-запросов с `ADMIN_TOKEN`/`ADMIN_TOKEN_WORKSHOP`) возвращают `402 subscription_required`. Бесплатные функции (мессенджер, друзья, аккаунты/синк, лирика) остаются открытыми.
  - В `http_util.rs` и `invite_page` (`routes.rs`) добавлены заголовки `x-frame-options: DENY` и `referrer-policy: strict-origin-when-cross-origin`.
  - Переменные окружения: `SUBSCRIPTION_BOT_SECRET` (>= 32 символов), `SUBSCRIPTION_ENFORCE` (`1` по умолчанию и принудительно при `NODE_ENV=production`).

### 6.2. Telegram Stars бот на Rust (`server/tg-bot/`)
Первоначально созданная Node.js-версия бота переписана на Rust:
- **Файлы**: `Cargo.toml`, `Cargo.lock`, `Dockerfile` (multi-stage, `appuser` UID `10001`), `.env.example`, `.gitignore`, `src/main.rs`, `src/bot.rs`.
- **Зависимости**: `tokio`, `reqwest` (`rustls-tls`), `hmac`, `sha2`, `subtle`, `serde`/`serde_json`, `chrono`, `rand`, `hex`. Release-профиль: `opt-level = "z"`, `lto = true`, `strip = true` (итоговый бинарник `sc-player-tg-bot` — 1.8M).
- **Функциональность**:
  - Меню (`/start`, `/menu`), покупка/продление тарифов `basic`/`pro`/`max` за Telegram Stars (`currency: "XTR"`, `provider_token: ""`), просмотр статуса, пересоздание токена и удаление подписки (с явным предупреждением о невозврате Stars за неиспользованные дни).
  - HMAC-SHA256 подпись payload инвойсов (`sign_payload`/`verify_payload`) с проверкой через `subtle::ConstantTimeEq` и окном действия 1 час, строгая проверка `user_id > 0`, валюты `XTR` и суммы в `pre_checkout_query` и `successful_payment`.
  - Все ответы с динамикой рендерятся с `parse_mode: "HTML"` и экранированием `escape_html`; токены маскируются в логах.

### 6.3. Инфраструктура (`server/`)
- `server/docker-compose.yml`: в сервис `api` проброшены `SUBSCRIPTION_BOT_SECRET` и `SUBSCRIPTION_ENFORCE`, добавлен сервис `tg-bot` (`profiles: ["bot"]`). *(Примечание: в `docker-compose.yml` для `api` по-прежнему указано `build: ./api` — для деплоя Rust-сервера переключить на `build: ./api-rs`.)*
- `server/.env.example`: добавлены `SUBSCRIPTION_BOT_SECRET`, `SUBSCRIPTION_ENFORCE`, `TG_BOT_TOKEN`.

### 6.4. Electron-клиент (`src/`)
- `src/main/store/secrets.ts`: добавлен защищённый ключ `subscriptionToken` (`safeStorage`).
- `src/shared/types.ts`, `src/shared/social.ts`, `src/shared/ipc.ts`: добавлены коды ошибок `"subscription"` и `"device_limit_reached"`, типы `SubscriptionPlan`/`SubscriptionStatus` и IPC-каналы `sub:status`, `sub:activate`, `sub:disconnect`.
- `src/main/social.ts` и `src/main/rooms.ts`:
  - Автоподстановка заголовков `x-sub-token` и `x-sub-device` (`instanceTag()`) в запросы API и SSE-поток комнат `/v1/rooms/:id/events`, маппинг `402` в `"subscription"` (без сброса `socialSecret` при ошибке токена подписки) и `409 device_limit_reached`.
  - Превью и фоны Мастерской (`wsList`, `wsGet`, `wsReports`, `wsInstall`) загружаются через main-процесс с заголовками подписки (превью отдаются как `data:` URL, без передачи токена в URL).
  - Экспортированы `subStatus()`, `subActivate(token)` и `subDisconnect()`, зарегистрированы IPC-хендлеры в `src/main/index.ts`.
- `src/renderer/src/`:
  - Двуязычные строки в `i18n/en.ts`, `i18n/ru.ts` и маппинг ошибок в `i18n/index.ts`.
  - Компонент `components/settings/Subscription.tsx` подключён в `screens/Settings.tsx` (вкладка друзей).
  - Обработка отсутствия подписки с кнопкой перехода в Настройки добавлена в `screens/Workshop.tsx` и `components/room/RoomSheet.tsx`.

### 6.5. Проверки и аудит безопасности в сессии
- Проведён статический аудит по чеклистам `.agents/skills/vibesec/` и `.agents/skills/security-audit/` для API-сервера, клиента и Rust-бота (критических и высоких уязвимостей не выявлено).
- `cd server/api-rs && cargo test --offline && cargo build --release --offline`: **17/17** unit-тестов прошли, release-сборка успешна.
- `cd server/tg-bot && cargo test --offline && cargo build --release --offline`: **7/7** unit-тестов прошли, release-сборка без предупреждений.
- Сквозные E2E-тесты против собранных release-бинарников `sc-player-api` и `sc-player-tg-bot` (`SUBSCRIPTION_ENFORCE=1`): прошли (полный сценарий Stars-оплаты, лимиты устройств, ротация, удаление, SSE-кик участников).
- `node server/api/test/smoke.ts` против `sc-player-api` (`SUBSCRIPTION_ENFORCE=0`): прошёл (`smoke: all good`).
- Клиентские тесты `node --test` по `src/**/*.test.ts` (кроме `src/main/sync/sync.test.ts`): **74/74** прошли (`sync.test.ts` и `tsc` требуют предварительной установки `npm install` / `hash-wasm`).
