<div align="center">

<img src=".github/assets/icon.png" width="72" alt="" />

# UniPlayer Music

**A SoundCloud music player for Windows, macOS, Linux and Android: no ads, lyrics word by word, multi-device playback, and friends to listen with.**

[Website](https://uniplayer.org) •
[Download](../../releases/latest) •
[Features](#features) •
[Install](#install) •
[Good to know](#good-to-know)

[![Latest release](https://img.shields.io/github/v/release/younici/uniplayer?style=flat-square&label=release&labelColor=111114&color=3a3a41)](../../releases/latest)
[![Downloads](https://img.shields.io/github/downloads/younici/uniplayer/total?style=flat-square&labelColor=111114&color=3a3a41)](../../releases)
![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011-3a3a41?style=flat-square&labelColor=111114)
![macOS](https://img.shields.io/badge/macOS-13%2B-3a3a41?style=flat-square&labelColor=111114)
![Linux](https://img.shields.io/badge/Linux-AppImage%20%2F%20deb-3a3a41?style=flat-square&labelColor=111114)
![Android](https://img.shields.io/badge/Android-APK-3a3a41?style=flat-square&labelColor=111114)
[![iPhone](https://img.shields.io/badge/iPhone-IPA-3a3a41?style=flat-square&labelColor=111114)](https://github.com/younici/uniplayer-ios)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-3a3a41?style=flat-square&labelColor=111114)](LICENSE)

<br/>

<img src=".github/assets/hero.jpg" alt="UniPlayer, the Home page over a living background" width="100%" />

</div>

---

## Preview

<div align="center">
  <table>
    <tr>
      <td align="center" width="50%">
        <img src=".github/assets/fullscreen.jpg" alt="The full screen player with lyrics lit word by word" />
        <br/>
        <sub><b>Lyrics, word by word</b></sub>
      </td>
      <td align="center" width="50%">
        <img src=".github/assets/rooms.jpg" alt="A listening room with friends next to the Home page" />
        <br/>
        <sub><b>Listen together</b></sub>
      </td>
    </tr>
    <tr>
      <td align="center" colspan="2">
        <img src=".github/assets/appearance.jpg" alt="Themes tab with saved local presets and appearance settings" width="50%" />
        <br/>
        <sub><b>Themes & Workshop</b></sub>
      </td>
    </tr>
  </table>
</div>

> [!NOTE]
> UniPlayer is an unofficial app, not affiliated with SoundCloud. It uses the same interface as soundcloud.com, so it
> needs SoundCloud to be reachable from your network.

---

## Features

**Together & across devices**
- **Listening rooms:** invite friends and everyone hears the same track at the same second. Pause is shared; the host
  puts on tracks or a whole playlist, the others suggest theirs; the host can hand the room over, and when the queue
  runs out similar tracks keep it going.
- **Multi-device playback (Connect):** see your other desktops and phones signed into the same UniPlayer account,
  control play/pause/seek/volume remotely, or hand playback over to another device.
- **Send tracks to friends:** friend codes (no accounts needed), an Inbox, what your friends are listening to right
  now, and an invite link to send in any messenger.
- **On Home:** what your friends are playing and what people listen to on UniPlayer (anonymous).

**Lyrics**
- From [Better Lyrics](https://betterlyrics.org) (often timed word by word), its community catalog Unison and
  [LRCLIB](https://lrclib.net); click or tap a line to jump there.
- Plain lyrics can be matched to the song locally on desktop (**Settings → AI voice-to-text**; an optional speech model
  you can turn off anytime — audio never leaves your computer). Timings made for another upload are shifted to fit this
  one.
- **Full screen player:** a big cover with a spectrum around it or along the bottom, and the words lighting up as
  they're sung.

**The look**
- Dark glass over a living background that picks up the colours of the cover, or uses the cover itself, your own image,
  GIF, video or **Steam Wallpaper Engine** wallpaper (desktop).
- Your own interface colour and accent, blur, dim, panel opacity; lighter effects for slower devices.
- **Themes tab:** save up to **10 local themes** (including local copies of your custom backgrounds) and switch between
  them in one click.
- **Online Workshop:** browse, like, apply and save community themes into your local collection. Free users can
  download up to **2** themes and publish up to **2** themes; **Premium** (via `@uniplayer_music_bot` with Telegram
  Stars, bound to your UniPlayer account in **Settings → Premium**) unlocks unlimited Workshop downloads, up to **10**
  published themes and Listening Rooms. Online Workshop backgrounds are limited to **Steam Wallpaper Engine**.
- **Languages:** English, Ukrainian (`Українська`) and Russian (`Русский`).

**Your music**
- Likes, playlists, albums, infinite stations, listening history (synced across devices), the feed of people you
  follow, any public profile; pin playlists and profiles to the sidebar.
- **Your own playlists:** create, reorder, and rename them locally with no sign-in needed. Copy any SoundCloud playlist
  to edit it, save the queue as one, or export and import them as JSON.
- **Bring your playlists over** from Spotify, Yandex Music, YouTube Music and VK Music (or a plain text list): paste a
  link, and every track is matched on SoundCloud.
- **Smart shuffle & Autopilot:** honest shuffle across your whole playlist or all likes; Autopilot keeps music playing
  with similar tracks and infinite stations.
- **Protected tracks:** when SoundCloud only streams a track with DRM or as a 30-second preview, UniPlayer looks for
  another upload of the same recording and checks it by audio (marked `ALT`).
- **Sound & playback:** waveform seek, draggable queue, crossfade, **volume normalization** (Quiet / Normal / Loud),
  10-band equalizer (desktop and Android), output device picker, and sleep timer.

**Built on Rust & Tauri v2**
- Native Rust audio engine (`symphonia` + `cpal`) on desktop and native **AndroidX Media3 / ExoPlayer** on Android,
  using far less memory and starting faster than the old Electron build.
- **Desktop:** media keys, system media controls, tray / menu bar icon, global hotkeys, Discord Rich Presence,
  notifications, start with the system, and **one-click signed auto-updates** (Windows, macOS, Linux AppImage).
- **Android:** background and lockscreen playback, Bluetooth and headset controls, native 10-band equalizer and
  loudness normalization, safe-area mobile layout, and encrypted local storage via Android Keystore.
- **Upgrading from v3.x:** the desktop app copies your settings, local library, themes, and saved sessions from
  UniPlayer v3 automatically on first launch without touching the old folder.

---

## Install

### Windows
1. Download `UniPlayer_…_x64-setup.exe` (installer) or `UniPlayer_…_x64_en-US.msi` from the
   [latest release](../../releases/latest).
2. The app isn't code-signed, so Windows may show "Windows protected your PC": click **More info → Run anyway**.

### macOS
Needs **macOS 13 Ventura or newer**.

1. Download `UniPlayer_…_aarch64.dmg` (Apple Silicon) from the [latest release](../../releases/latest).
2. Open the `.dmg` and drag **UniPlayer** into **Applications**.
3. The app isn't signed with a paid Apple Developer certificate, so macOS blocks the first launch ("UniPlayer can't be
   opened" or "is damaged"). Open **Terminal** and run this once, then open UniPlayer normally:
   ```bash
   xattr -cr "/Applications/UniPlayer.app"
   ```
   (Or open **System Settings → Privacy & Security**, scroll down, and click **Open Anyway** next to UniPlayer.)

### Linux
- **AppImage** (any distribution): download `UniPlayer_…_amd64.AppImage`, make it executable
  (`chmod +x UniPlayer_*.AppImage`) and run it. Supports one-click updates.
- **Debian / Ubuntu:** download `UniPlayer_…_amd64.deb` and install it (`sudo apt install ./UniPlayer_*.deb`).
- On GNOME, the tray icon needs the AppIndicator extension.

### Android
1. Download `UniPlayer-…-android-arm64.apk` from the [latest release](../../releases/latest).
2. Open the `.apk` on your phone and allow installing from this source if Android asks.
3. Supports background playback, lockscreen/Bluetooth controls, the built-in SoundCloud route option, and end-to-end
   encrypted sync with your desktop app.

### iPhone
[UniPlayer for iPhone](https://github.com/younici/uniplayer-ios) is the native iOS version, made by
[pipse363team](https://github.com/pipse363team).
1. Download `sc-player.ipa` from [its latest release](https://github.com/younici/uniplayer-ios/releases/latest).
2. It isn't signed, so install it with **Sideloadly**, **AltStore** or **SideStore** and a free Apple ID (re-sign it
   every 7 days), or with your own certificate.
3. Unlike the desktop and Android versions it has no built-in route to SoundCloud: where SoundCloud is blocked, use
   your own VPN.

### Sign in
Click **Sign in to SoundCloud** to sign in inside UniPlayer (on Android, via Chrome Custom Tabs) or use **Sign in with
your browser** / **Paste token** if SoundCloud's bot check gets in the way. Without signing in you can still search,
listen, build local playlists and browse public profiles.

If you sign into a **UniPlayer account**, your SoundCloud session, likes, local playlists, follows, listening history
and custom lyrics sync end-to-end encrypted (`AES-256-GCM`) across your computers and phones (Android and iOS), so you
only sign in once.

---

## Good to know

- Some tracks are only streamed encrypted (DRM). If no other upload of the same recording exists, the track shows
  `SoundCloud only` and opens on soundcloud.com.
- SoundCloud's bot protection blocks third-party edits to playlists on SoundCloud, so playlists you create here live in
  UniPlayer (synced via your UniPlayer account if enabled, and exportable to JSON anytime).
- If SoundCloud changes its site, the app shows an error with **Retry**; if that doesn't help, check for a
  [new version](../../releases/latest). Something broken? **Settings → Account → Report a problem**.
- **Settings → Network:** **Automatic** uses your own connection first and switches to UniPlayer's built-in route only
  when SoundCloud isn't reachable. Community guide for SoundCloud in Russia with zapret:
  [«Как починить SoundCloud с помощью zapret»](https://github.com/Flowseal/zapret-discord-youtube/issues/7449)
  (by kkkwkswd).

---

## Thanks

- **[Better Lyrics](https://betterlyrics.org):** UniPlayer shows lyrics from Better Lyrics and from Unison, its
  community catalog, with the permission of its author. Many of them are timed word by word, so the words light up
  as they are sung. Thank you!
- **[LRCLIB](https://lrclib.net):** the open lyrics database.
- **[Whisper](https://github.com/openai/whisper)** by OpenAI (MIT): the optional local speech model for matching plain
  lyrics to audio on desktop.
- **[ggrk52](https://github.com/ggrk52):** the macOS version.
- **[pipse363team](https://github.com/pipse363team):** [the iPhone version](https://github.com/younici/uniplayer-ios).
- The zapret guide for SoundCloud by kkkwkswd.

---

## License

Copyright © 2026 waterlil and the contributors.

UniPlayer is free software under the [GNU General Public License v3.0](LICENSE): you may use, study, change and share
it, and a changed version you share must stay open under the same license, with its source.

The name **UniPlayer** and its logo are not covered by the license (GPL-3.0 section 7e): a changed version you share
needs a name and logo of its own, so nobody takes it for this app.

---

<div align="center">
<sub>made by waterlil · SoundCloud is a trademark of SoundCloud Ltd.</sub>
</div>
