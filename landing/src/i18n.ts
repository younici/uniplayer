/**
 * Every string on the page, in English, Ukrainian and Russian. The copy follows the landing-page-design rules: no
 * hyphens in running text, sentence case, no em dashes, and only facts taken from the app's README and code.
 */
export type Lang = "en" | "uk" | "ru";

export const LANGS: readonly { code: Lang; short: string; label: string }[] = [
  { code: "uk", short: "UK", label: "Українська" },
  { code: "en", short: "EN", label: "English" },
  { code: "ru", short: "RU", label: "Русский" },
];

const en = {
  seo: {
    title: "UniPlayer Music, a free SoundCloud music player for Windows, macOS and Linux",
    description: "UniPlayer Music is a free, open source SoundCloud music player for Windows, macOS and Linux. No ads, lyrics that light up word by word, and rooms to listen with friends.",
  },
  skip: "Skip to content",
  nav: { features: "Features", how: "How it works", download: "Download", faq: "FAQ", github: "GitHub", menu: "Menu", close: "Close menu", language: "Language" },
  hero: {
    title: ["SoundCloud on your desktop,", "without the ads"],
    sub: "UniPlayer Music is a free, open source SoundCloud music player for Windows, macOS and Linux. Lyrics light up word by word, and friends can listen along with you.",
    other: "Other systems",
    shotAlt: "UniPlayer home screen with the queue on the right and the player at the bottom",
  },
  cta: {
    downloadFor: (os: string) => `Download for ${os}`,
    desktop: "Get the desktop app",
    fromGithub: "Download from GitHub",
    mobileSoon: "iPhone and Android versions are coming soon",
    failed: "Couldn't load the release list. Every build is on the GitHub releases page.",
    meta: (v: string, size: string, kind: string) => `${v} · ${size} · ${kind}`,
  },
  proof: {
    license: "Open source, GPL 3.0",
    downloads: (n: string) => `${n} downloads on GitHub`,
    platforms: "Windows, macOS, Linux",
  },
  features: {
    eyebrow: "Features",
    title: "Everything SoundCloud has, plus what it never added",
    items: [
      {
        title: "Lyrics that follow the song",
        body: "Words come from Better Lyrics, Unison and LRCLIB, many timed word by word. Click a line to jump there. Plain lyrics can be timed on your computer by the Whisper speech model, and the audio never leaves your machine.",
        alt: "Full screen player with a large cover and lyrics lit up line by line",
      },
      {
        title: "Listen together",
        body: "In a listening room everyone hears the same track at the same second, with shared play, pause and seek. Create a room in one click and share the link so friends can join right away.",
        note: "Listening rooms need a subscription paid with Telegram Stars.",
        alt: "A listening room with friends next to the home screen",
      },
      {
        title: "Make it look like yours",
        body: "Save up to 10 local themes with your own colors, panel opacity, blur and custom image, GIF, video or Steam Wallpaper Engine background. Browse the online Workshop, save and like community looks, or publish yours with Steam Wallpaper Engine backgrounds.",
        note: "Free tier includes 10 local themes, 2 Workshop downloads and 2 published themes; Premium unlocks unlimited downloads and up to 10 published themes.",
        alt: "Themes tab with saved local presets and appearance controls",
      },
    ],
    small: [
      { title: "One library on every device", body: "Likes, your own playlists and lyrics sync between computers. They are encrypted on the device before they leave it, so the server can't read them." },
      { title: "Bring your playlists over", body: "Paste a link from Spotify, Yandex Music, YouTube Music or VK and every track is looked up on SoundCloud." },
      { title: "Protected tracks still play", body: "When SoundCloud streams a track only with DRM or as a 30 second preview, UniPlayer plays another upload of the same recording, matched by its sound." },
      { title: "Made for long sessions", body: "Crossfade, an equalizer with 10 bands, honest shuffle, autopilot with similar tracks, a sleep timer, media keys and global hotkeys." },
    ],
  },
  tagline: "Press play and the words light up as they are sung. No ads between the songs, ever.",
  how: {
    eyebrow: "How it works",
    title: "Listening in three steps",
    steps: [
      { title: "Download the app", body: "Pick the build for your system below. It installs like any other app and keeps your settings across updates." },
      { title: "Sign in to SoundCloud", body: "Sign in right inside the app, or use the one click browser helper. Your sign in stays on your computer and syncs encrypted if you use a UniPlayer account." },
      { title: "Your music is already there", body: "Likes, playlists, albums, stations and the feed of people you follow open right away. You can also listen without signing in." },
    ],
  },
  download: {
    eyebrow: "Download",
    title: "Get UniPlayer for your system",
    sub: "Builds come straight from the latest GitHub release.",
    yours: "Your system",
    soon: "Soon",
    missing: "Not in this release",
    all: "All releases and changelogs",
    loading: "Loading the latest release",
    platforms: {
      windows: { name: "Windows", note: "Windows 10 and 11" },
      mac: { name: "macOS", note: "macOS 13 Ventura or newer" },
      linux: { name: "Linux", note: "x64, any distribution" },
      mobile: { name: "iPhone and Android", note: "Mobile versions are on the way", noteAndroidReady: "Android 7.0 or newer; iPhone coming soon" },
    },
    builds: {
      "win-setup": "Installer",
      "win-portable": "Portable",
      "mac-arm": "Apple Silicon",
      "mac-x64": "Intel",
      "linux-appimage": "AppImage",
      "linux-deb": "Debian and Ubuntu",
      "ios-ipa": "iPhone (IPA)",
      "android-apk": "Android (APK)",
    },
    ios: "iPhone",
    android: "Android",
  },
  privacy: {
    eyebrow: "Privacy",
    title: "What leaves your computer",
    items: [
      { title: "Synced data is sealed", body: "Your likes, playlists and lyrics are encrypted on the device. UniPlayer's server stores them but can't read them." },
      { title: "Workshop stays safe", body: "Online themes store only your chosen colors, panel settings and a Steam Wallpaper Engine link. Custom local images and videos never leave your computer." },
      { title: "Sound stays local", body: "Lyrics timing runs on your computer. Discord status goes to the Discord app over a local connection, not through the server." },
    ],
  },
  faq: {
    eyebrow: "FAQ",
    title: "Questions people ask",
    items: [
      { q: "Is UniPlayer free?", a: "Yes. Playback, likes, playlists, lyrics, sync, up to 10 local themes, 2 Workshop downloads and 2 published Workshop themes cost nothing and show no ads. Premium via Telegram Stars unlocks unlimited Workshop downloads, up to 10 published themes and listening rooms." },
      { q: "Is it an official SoundCloud app?", a: "No. UniPlayer is an independent app and isn't made by or affiliated with SoundCloud. It talks to SoundCloud the way soundcloud.com does, so SoundCloud has to be reachable on your network." },
      { q: "Do I need a SoundCloud account?", a: "No. Without signing in you can search, listen, make playlists on your computer and open any public profile. Sign in to see your own likes and playlists." },
      { q: "Why does Windows or macOS warn me before the first launch?", a: "The builds aren't code signed. On Windows, click More info and then Run anyway. On macOS, run xattr -cr \"/Applications/UniPlayer.app\" in Terminal once, or press Open Anyway in System Settings, Privacy and Security." },
      { q: "Does it update itself?", a: "The Windows installer and the Linux AppImage update themselves. On macOS, with the .deb package and with the portable build, the app tells you when a new version is out." },
      { q: "Can I edit my SoundCloud playlists?", a: "SoundCloud's bot protection doesn't let apps change playlists there, so playlists you make in UniPlayer live on your computer. Export them to a file, or sync them with a UniPlayer account." },
      { q: "Which Macs are supported?", a: "Apple Silicon and Intel Macs on macOS 13 Ventura or newer. Lyrics timing with the speech model needs Apple Silicon; everything else works on Intel too." },
      { q: "When do the mobile versions come out?", a: "iPhone and Android versions are in the works. This page will link them as soon as they are ready." },
      { q: "Where is the source code?", a: "On GitHub under the GPL 3.0 license. You can read it, build it yourself and send changes." },
    ],
  },
  final: {
    title: "Ready to press play?",
    sub: "Free download for Windows, macOS and Linux.",
    github: "View source on GitHub",
  },
  notFound: {
    code: "404",
    title: "This page doesn't exist",
    body: "The link might be outdated, or the address has a typo.",
    back: "Back to UniPlayer",
  },
  footer: {
    unofficial: "UniPlayer Music is an unofficial app. It isn't made by or affiliated with SoundCloud; SoundCloud is a trademark of SoundCloud Ltd.",
    source: "Source code",
    releases: "Releases",
    license: "License",
    terms: "Terms",
    security: "Security",
    privacy: "Privacy",
  },
};

export type Dict = typeof en;

const ru: Dict = {
  seo: {
    title: "UniPlayer Music, бесплатный музыкальный плеер SoundCloud для Windows, macOS и Linux",
    description: "UniPlayer Music это бесплатный музыкальный плеер SoundCloud с открытым кодом для Windows, macOS и Linux. Без рекламы, с текстами по словам и комнатами для друзей.",
  },
  skip: "Перейти к содержимому",
  nav: { features: "Возможности", how: "Как начать", download: "Скачать", faq: "Вопросы", github: "GitHub", menu: "Меню", close: "Закрыть меню", language: "Язык" },
  hero: {
    title: ["SoundCloud на компьютере,", "без рекламы"],
    sub: "UniPlayer Music это бесплатный музыкальный плеер SoundCloud с открытым кодом для Windows, macOS и Linux. Слова песни загораются в такт, а друзья могут слушать вместе с вами.",
    other: "Другие системы",
    shotAlt: "Главный экран UniPlayer: очередь справа, плеер внизу",
  },
  cta: {
    downloadFor: (os: string) => `Скачать для ${os}`,
    desktop: "Скачать для компьютера",
    fromGithub: "Скачать с GitHub",
    mobileSoon: "Версии для iPhone и Android скоро появятся",
    failed: "Не удалось загрузить список релизов. Все сборки есть на странице релизов GitHub.",
    meta: (v: string, size: string, kind: string) => `${v} · ${size} · ${kind}`,
  },
  proof: {
    license: "Открытый код, GPL 3.0",
    downloads: (n: string) => `${n} скачиваний на GitHub`,
    platforms: "Windows, macOS, Linux",
  },
  features: {
    eyebrow: "Возможности",
    title: "Всё, что есть в SoundCloud, и то, чего там нет",
    items: [
      {
        title: "Слова идут вместе с песней",
        body: "Тексты приходят из Better Lyrics, Unison и LRCLIB, многие размечены по словам. Нажмите на строку, чтобы перейти к ней. Текст без таймингов можно разметить прямо на компьютере моделью Whisper, звук при этом никуда не уходит.",
        alt: "Полноэкранный плеер с большой обложкой и подсвеченным текстом",
      },
      {
        title: "Слушайте вместе",
        body: "В комнате все слышат один трек в одну и ту же секунду, с общими паузой и перемоткой. Создайте комнату в один клик и поделитесь ссылкой, чтобы друзья сразу подключились.",
        note: "Для комнат нужна подписка, она оплачивается в Telegram Stars.",
        alt: "Комната прослушивания с друзьями рядом с главным экраном",
      },
      {
        title: "Оформление под себя",
        body: "Сохраняйте до 10 локальных тем со своими цветами, прозрачностью панелей, размытием и фоном из файла или Steam Wallpaper Engine. В онлайн Мастерской можно лайкать, сохранять чужие темы и публиковать свои с фонами из Steam Wallpaper Engine.",
        note: "Бесплатно доступны 10 локальных тем, 2 скачивания и 2 публикации в Мастерской; Премиум снимает лимит скачиваний и расширяет публикации до 10.",
        alt: "Вкладка «Темы» с локальными пресетами и настройками оформления",
      },
    ],
    small: [
      { title: "Одна библиотека на всех устройствах", body: "Лайки, свои плейлисты и тексты синхронизируются между компьютерами. Они шифруются на устройстве до отправки, сервер не может их прочитать." },
      { title: "Перенос плейлистов", body: "Вставьте ссылку из Spotify, Яндекс Музыки, YouTube Music или VK, и каждый трек найдётся на SoundCloud." },
      { title: "Защищённые треки тоже играют", body: "Если SoundCloud отдаёт трек только с DRM или 30 секундами превью, UniPlayer играет другую загрузку той же записи, сверенную по звуку." },
      { title: "Для долгого прослушивания", body: "Кроссфейд, эквалайзер на 10 полос, честное перемешивание, автопилот с похожими треками, таймер сна, медиаклавиши и глобальные хоткеи." },
    ],
  },
  tagline: "Нажмите play, и слова загораются в такт песне. Никакой рекламы между треками.",
  how: {
    eyebrow: "Как начать",
    title: "Три шага до музыки",
    steps: [
      { title: "Скачайте приложение", body: "Выберите сборку для своей системы ниже. Ставится как обычное приложение, настройки сохраняются при обновлениях." },
      { title: "Войдите в SoundCloud", body: "Войдите прямо в приложении или через помощник в браузере в один клик. Данные входа остаются на компьютере и шифруются при синхронизации." },
      { title: "Музыка уже на месте", body: "Лайки, плейлисты, альбомы, станции и лента подписок открываются сразу. Слушать можно и без входа." },
    ],
  },
  download: {
    eyebrow: "Скачать",
    title: "UniPlayer для вашей системы",
    sub: "Сборки берутся прямо из последнего релиза на GitHub.",
    yours: "Ваша система",
    soon: "Скоро",
    missing: "Нет в этом релизе",
    all: "Все релизы и списки изменений",
    loading: "Загружаю последний релиз",
    platforms: {
      windows: { name: "Windows", note: "Windows 10 и 11" },
      mac: { name: "macOS", note: "macOS 13 Ventura и новее" },
      linux: { name: "Linux", note: "x64, любой дистрибутив" },
      mobile: { name: "iPhone и Android", note: "Мобильные версии в работе", noteAndroidReady: "Android 7.0 и новее; версия для iPhone скоро" },
    },
    builds: {
      "win-setup": "Установщик",
      "win-portable": "Портативная",
      "mac-arm": "Apple Silicon",
      "mac-x64": "Intel",
      "linux-appimage": "AppImage",
      "linux-deb": "Debian и Ubuntu",
      "ios-ipa": "iPhone (IPA)",
      "android-apk": "Android (APK)",
    },
    ios: "iPhone",
    android: "Android",
  },
  privacy: {
    eyebrow: "Приватность",
    title: "Что уходит с вашего компьютера",
    items: [
      { title: "Синхронизация зашифрована", body: "Лайки, плейлисты и тексты шифруются на устройстве. Сервер UniPlayer их хранит, но прочитать не может." },
      { title: "Мастерская безопасна", body: "Онлайн темы хранят только выбранные цвета, настройки панелей и ссылку на Steam Wallpaper Engine. Локальные картинки и видео не покидают ваш компьютер." },
      { title: "Звук остаётся у вас", body: "Разметка текста работает на компьютере. Статус в Discord идёт в приложение Discord по локальному каналу, мимо сервера." },
    ],
  },
  faq: {
    eyebrow: "Вопросы",
    title: "Частые вопросы",
    items: [
      { q: "UniPlayer бесплатный?", a: "Да. Воспроизведение, лайки, плейлисты, тексты, синхронизация, до 10 локальных тем, 2 скачивания и 2 публикации в Мастерской бесплатны и без рекламы. Премиум через Telegram Stars открывает безлимитные скачивания из Мастерской, до 10 публикаций и комнаты прослушивания." },
      { q: "Это официальное приложение SoundCloud?", a: "Нет. UniPlayer является независимым приложением, оно не создано SoundCloud и не связано с ним. Оно обращается к SoundCloud так же, как soundcloud.com, поэтому SoundCloud должен открываться в вашей сети." },
      { q: "Нужен ли аккаунт SoundCloud?", a: "Нет. Без входа можно искать, слушать, собирать плейлисты на компьютере и открывать любой публичный профиль. Войдите, чтобы видеть свои лайки и плейлисты." },
      { q: "Почему Windows или macOS предупреждает при первом запуске?", a: "Сборки не подписаны сертификатом. В Windows нажмите «Подробнее», затем «Выполнить в любом случае». На macOS один раз выполните в Терминале xattr -cr \"/Applications/UniPlayer.app\" или нажмите «Всё равно открыть» в Системных настройках, раздел «Конфиденциальность и безопасность»." },
      { q: "Обновляется ли он сам?", a: "Установщик для Windows и AppImage для Linux обновляются сами. На macOS, в пакете .deb и в портативной сборке приложение сообщает о новой версии." },
      { q: "Можно ли менять плейлисты на SoundCloud?", a: "Защита SoundCloud от ботов не даёт приложениям менять там плейлисты, поэтому плейлисты из UniPlayer хранятся на компьютере. Экспортируйте их в файл или синхронизируйте через аккаунт UniPlayer." },
      { q: "Какие Mac поддерживаются?", a: "Mac на Apple Silicon и Intel с macOS 13 Ventura и новее. Разметке текстов моделью нужен Apple Silicon, всё остальное работает и на Intel." },
      { q: "Когда выйдут мобильные версии?", a: "Версии для iPhone и Android в работе. Ссылки появятся на этой странице, как только они будут готовы." },
      { q: "Где исходный код?", a: "На GitHub под лицензией GPL 3.0. Его можно читать, собирать самому и присылать изменения." },
    ],
  },
  final: {
    title: "Готовы нажать play?",
    sub: "Бесплатно для Windows, macOS и Linux.",
    github: "Исходный код на GitHub",
  },
  notFound: {
    code: "404",
    title: "Страница не найдена",
    body: "Возможно, ссылка устарела или в адресе есть опечатка.",
    back: "На главную UniPlayer",
  },
  footer: {
    unofficial: "UniPlayer Music является неофициальным приложением. Оно не создано SoundCloud и не связано с ним; SoundCloud является товарным знаком SoundCloud Ltd.",
    source: "Исходный код",
    releases: "Релизы",
    license: "Лицензия",
    terms: "Условия",
    security: "Безопасность",
    privacy: "Приватность",
  },
};

const uk: Dict = {
  seo: {
    title: "UniPlayer Music, безкоштовний музичний плеєр SoundCloud для Windows, macOS і Linux",
    description: "UniPlayer Music це безкоштовний музичний плеєр SoundCloud з відкритим кодом для Windows, macOS і Linux. Без реклами, з текстами за словами та кімнатами для друзів.",
  },
  skip: "Перейти до вмісту",
  nav: { features: "Можливості", how: "Як почати", download: "Завантажити", faq: "Питання", github: "GitHub", menu: "Меню", close: "Закрити меню", language: "Мова" },
  hero: {
    title: ["SoundCloud на комп'ютері,", "без реклами"],
    sub: "UniPlayer Music це безкоштовний музичний плеєр SoundCloud з відкритим кодом для Windows, macOS і Linux. Слова пісні підсвічуються в такт, а друзі можуть слухати разом із вами.",
    other: "Інші системи",
    shotAlt: "Головний екран UniPlayer: черга праворуч, плеєр унизу",
  },
  cta: {
    downloadFor: (os: string) => `Завантажити для ${os}`,
    desktop: "Завантажити для комп'ютера",
    fromGithub: "Завантажити з GitHub",
    mobileSoon: "Версії для iPhone та Android з'являться незабаром",
    failed: "Не вдалося завантажити список релізів. Усі збірки є на сторінці релізів GitHub.",
    meta: (v: string, size: string, kind: string) => `${v} · ${size} · ${kind}`,
  },
  proof: {
    license: "Відкритий код, GPL 3.0",
    downloads: (n: string) => `${n} завантажень на GitHub`,
    platforms: "Windows, macOS, Linux",
  },
  features: {
    eyebrow: "Можливості",
    title: "Усе, що є в SoundCloud, і те, чого там немає",
    items: [
      {
        title: "Слова йдуть разом із піснею",
        body: "Тексти надходять із Better Lyrics, Unison та LRCLIB, чимало з них розмічені за словами. Натисніть на рядок, щоб перейти до нього. Текст без таймінгів можна розмітити прямо на комп'ютері моделлю Whisper, і звук нікуди не передається.",
        alt: "Повноекранний плеєр із великою обкладинкою та підсвіченим текстом",
      },
      {
        title: "Слухайте разом",
        body: "У кімнаті всі чують один трек в одну секунду, зі спільними паузою та перемоткою. Створіть кімнату в один клік і поділіться посиланням, щоб друзі одразу підключилися.",
        note: "Для кімнат потрібна підписка, вона оплачується через Telegram Stars.",
        alt: "Кімната прослуховування з друзями поруч із головним екраном",
      },
      {
        title: "Оформлення під себе",
        body: "Зберігайте до 10 локальних тем зі своїми кольорами, прозорістю панелей, розмиттям та фоном із файлу або Steam Wallpaper Engine. В онлайн Майстерні можна лайкати, зберігати чужі теми та публікувати власні з фонами зі Steam Wallpaper Engine.",
        note: "Безкоштовно доступні 10 локальних тем, 2 завантаження та 2 публікації в Майстерні; Преміум відкриває безлімітні завантаження та до 10 публікацій.",
        alt: "Вкладка «Теми» з локальними пресетами та налаштуваннями оформлення",
      },
    ],
    small: [
      { title: "Одна бібліотека на всіх пристроях", body: "Лайки, власні плейлисти та тексти синхронізуються між комп'ютерами. Вони шифруються на пристрої до відправки, сервер не може їх прочитати." },
      { title: "Перенесення плейлистів", body: "Вставте посилання зі Spotify, Яндекс Музики, YouTube Music або VK, і кожен трек знайдеться на SoundCloud." },
      { title: "Захищені треки теж грають", body: "Коли SoundCloud віддає трек лише з DRM або 30 секундами прев'ю, UniPlayer вмикає інше завантаження того самого запису, звірене за звуком." },
      { title: "Для тривалого прослуховування", body: "Кросфейд, еквалайзер на 10 смуг, чесне перемішування, автопілот зі схожими треками, таймер сну, медіаклавіші та глобальні хоткеї." },
    ],
  },
  tagline: "Натисніть play, і слова засвічуються в такт пісні. Жодної реклами між треками.",
  how: {
    eyebrow: "Як почати",
    title: "Три кроки до музики",
    steps: [
      { title: "Завантажте застосунок", body: "Оберіть збірку для своєї системи нижче. Встановлюється як звичайна програма, налаштування зберігаються під час оновлень." },
      { title: "Увійдіть у SoundCloud", body: "Увійдіть прямо в застосунку або через помічник у браузері в один клік. Дані входу залишаються на комп'ютері та шифруються під час синхронізації." },
      { title: "Музика вже на місці", body: "Лайки, плейлисти, альбоми, станції та стрічка підписок відкриваються одразу. Слухати можна і без входу." },
    ],
  },
  download: {
    eyebrow: "Завантажити",
    title: "UniPlayer для вашої системи",
    sub: "Збірки беруться напряму з останнього релізу на GitHub.",
    yours: "Ваша система",
    soon: "Незабаром",
    missing: "Немає в цьому релізі",
    all: "Усі релізи та списки змін",
    loading: "Завантажую останній реліз",
    platforms: {
      windows: { name: "Windows", note: "Windows 10 і 11" },
      mac: { name: "macOS", note: "macOS 13 Ventura і новіші" },
      linux: { name: "Linux", note: "x64, довільний дистрибутив" },
      mobile: { name: "iPhone та Android", note: "Мобільні версії в роботі", noteAndroidReady: "Android 7.0 і новіші; версія для iPhone незабаром" },
    },
    builds: {
      "win-setup": "Встановлювач",
      "win-portable": "Портативна",
      "mac-arm": "Apple Silicon",
      "mac-x64": "Intel",
      "linux-appimage": "AppImage",
      "linux-deb": "Debian і Ubuntu",
      "ios-ipa": "iPhone (IPA)",
      "android-apk": "Android (APK)",
    },
    ios: "iPhone",
    android: "Android",
  },
  privacy: {
    eyebrow: "Приватність",
    title: "Що виходить із вашого комп'ютера",
    items: [
      { title: "Синхронізація зашифрована", body: "Лайки, плейлисти та тексти шифруються на пристрої. Сервер UniPlayer зберігає їх, але прочитати не може." },
      { title: "Майстерня безпечна", body: "Онлайн теми зберігають лише обрані кольори, налаштування панелей і посилання на Steam Wallpaper Engine. Локальні картинки та відео не покидають ваш комп'ютер." },
      { title: "Звук лишається у вас", body: "Розмітка тексту працює на комп'ютері. Статус у Discord іде до програми Discord локальним каналом, повз сервер." },
    ],
  },
  faq: {
    eyebrow: "Питання",
    title: "Часті запитання",
    items: [
      { q: "UniPlayer безкоштовний?", a: "Так. Відтворення, лайки, плейлисти, тексти, синхронізація, до 10 локальних тем, 2 завантаження й 2 публікації в Майстерні безкоштовні та без реклами. Преміум через Telegram Stars відкриває безлімітні завантаження з Майстерні, до 10 публікацій і кімнати прослуховування." },
      { q: "Це офіційний застосунок SoundCloud?", a: "Ні. UniPlayer є незалежним застосунком, він не створений SoundCloud і не пов'язаний із ним. Він звертається до SoundCloud так само, як soundcloud.com, тому SoundCloud має відкриватися у вашій мережі." },
      { q: "Чи потрібен акаунт SoundCloud?", a: "Ні. Без входу можна шукати, слухати, збирати плейлисти на комп'ютері та відкривати кожен публічний профіль. Увійдіть, щоб бачити свої лайки та плейлисти." },
      { q: "Чому Windows або macOS попереджає перед першим запуском?", a: "Збірки не підписані сертифікатом. У Windows натисніть «Докладніше», далі «Виконати в будь якому разі». На macOS один раз виконайте в Терміналі xattr -cr \"/Applications/UniPlayer.app\" або натисніть «Все одно відкрити» у Системних налаштуваннях, розділ «Приватність і безпека»." },
      { q: "Чи оновлюється він сам?", a: "Встановлювач для Windows і AppImage для Linux оновлюються самі. На macOS, у пакеті .deb та у портативній збірці програма повідомляє про нову версію." },
      { q: "Чи можна змінювати плейлисти на SoundCloud?", a: "Захист SoundCloud від ботів не дозволяє програмам змінювати там плейлисти, тому плейлисти з UniPlayer зберігаються на комп'ютері. Експортуйте їх у файл або синхронізуйте через акаунт UniPlayer." },
      { q: "Які Mac підтримуються?", a: "Mac на Apple Silicon та Intel із macOS 13 Ventura і новішими. Розмітці текстів моделлю потрібен Apple Silicon, усе інше працює й на Intel." },
      { q: "Коли вийдуть мобільні версії?", a: "Версії для iPhone та Android у роботі. Посилання з'являться на цій сторінці, щойно вони будуть готові." },
      { q: "Де вихідний код?", a: "На GitHub під ліцензією GPL 3.0. Його можна читати, збирати власноруч і надсилати зміни." },
    ],
  },
  final: {
    title: "Готові натиснути play?",
    sub: "Безкоштовно для Windows, macOS і Linux.",
    github: "Вихідний код на GitHub",
  },
  notFound: {
    code: "404",
    title: "Сторінку не знайдено",
    body: "Можливо, посилання застаріло або в адресі є помилка.",
    back: "На головну UniPlayer",
  },
  footer: {
    unofficial: "UniPlayer Music є неофіційним застосунком. Він не створений SoundCloud і не пов'язаний із ним; SoundCloud є товарним знаком SoundCloud Ltd.",
    source: "Вихідний код",
    releases: "Релізи",
    license: "Ліцензія",
    terms: "Умови",
    security: "Безпека",
    privacy: "Приватність",
  },
};

export const dicts: Record<Lang, Dict> = { en, uk, ru };

/** The visitor's language on the first visit: Ukrainian, Russian or English. */
export function initialLang(): Lang {
  try {
    const saved = localStorage.getItem("lang");
    if (saved === "en" || saved === "uk" || saved === "ru") return saved;
  } catch {
    /* storage unavailable in restricted contexts */
  }
  if (/^uk\b/i.test(navigator.language)) return "uk";
  return /^(ru|be)\b/i.test(navigator.language) ? "ru" : "en";
}
