<div align="center">

<img src=".github/assets/icon.png" width="72" alt="" />

# UniPlayer Music

**A SoundCloud music player for Windows, macOS and Linux: no ads, lyrics word by word, and friends to listen with.**

[Website](https://uniplayer.org) •
[Download](../../releases/latest) •
[Features](#features) •
[Install](#install) •
[Good to know](#good-to-know)

[![Latest release](https://img.shields.io/github/v/release/younici/uniplayer?style=flat-square&label=release&labelColor=111114&color=3a3a41)](../../releases/latest)
[![Downloads](https://img.shields.io/github/downloads/younici/uniplayer/total?style=flat-square&labelColor=111114&color=3a3a41)](../../releases)
![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011-3a3a41?style=flat-square&labelColor=111114)
![macOS](https://img.shields.io/badge/macOS-Apple%20Silicon%20%2F%20Intel-3a3a41?style=flat-square&labelColor=111114)
![Linux](https://img.shields.io/badge/Linux-AppImage%20%2F%20deb-3a3a41?style=flat-square&labelColor=111114)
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

**Together**
- **Listening rooms:** invite friends and everyone hears the same track at the same second. Pause is shared; the host
  puts on tracks or a whole playlist, the others suggest theirs; the host can hand the room over, and when the queue
  runs out similar tracks keep it going.
- **Send tracks to friends:** friend codes (no accounts), an Inbox, what your friends are listening to right now, and an
  invite link to send in any messenger.
- **On Home:** what your friends are playing and what people listen to on UniPlayer (anonymous).

**Lyrics**
- From [Better Lyrics](https://betterlyrics.org) (often timed word by word), its community catalog Unison and
  [LRCLIB](https://lrclib.net); click a line to jump there.
- Words that come without timings can be matched to the song on your computer (Settings → Playback → Lyrics; an
  optional speech model, the sound never leaves your PC). Timings made for another upload are moved to fit this one.
- **Full screen player:** a big cover with a spectrum around it or along the bottom, and the words lighting up as
  they're sung.

**The look**
- Dark glass over a living background that takes the colours of the cover, or uses the cover itself, your own image, GIF, video or **Steam Wallpaper Engine** wallpaper.
- Your own interface colour and accent, blur, dim, panel opacity; lighter effects for slow PCs.
- **Themes tab:** save up to **10 local themes** (including persistent copies of your custom backgrounds) and switch between them in one click.
- **Online Workshop:** browse, like, apply and save community themes into your local collection. Free users can download up to **2** themes and publish up to **2** themes; **Premium** (via `@uniplayer_music_bot` with Telegram Stars, entered in **Settings → Premium**) unlocks unlimited Workshop downloads, up to **10** published themes and Listening Rooms. For content safety, online Workshop backgrounds are restricted to **Steam Wallpaper Engine**.
- **Languages:** English, Ukrainian (`Українська`) and Russian (`Русский`).

**Your music**
- Likes, playlists, albums, stations, history, the feed of people you follow, any public profile; pin playlists and
  profiles to the sidebar.
- **Your own playlists:** make them, add to them, reorder, and rename them on your computer with no sign-in needed.
  Copy any SoundCloud playlist to change it, save the queue as one, or export them to a file and back.
- **Bring your playlists over** from Spotify, Yandex Music, YouTube Music and VK Music (or a list of lines): paste a
  link, and every track is looked up on SoundCloud.
- **Honest shuffle** over the whole playlist or all your likes; **autopilot** keeps playing similar tracks.
- **Protected tracks:** when SoundCloud only streams a track with DRM or as a 30-second preview, UniPlayer plays
  another upload of the same recording, checked by its sound (marked `ALT`).
- Seek on the waveform, a queue you can drag, crossfade, a 10-band equalizer, output device, sleep timer.

**On your computer**
- Media keys, the system's media controls, tray / menu bar icon, global hotkeys, notifications, start with the system.
- **Windows:** ⏮ ⏯ ⏭ under the taskbar preview.
- **macOS:** the window's own buttons; closing the window keeps the music playing (the Dock icon brings it back).
- Updates itself (Windows installer, Linux AppImage), or tells you a new version is out (macOS, .deb, portable).
  Nothing moves while the window is hidden; only the sound keeps going.

---

## Install

### Windows
1. Download `uniplayer-setup-v….exe` (installer) or `uniplayer-portable-v….exe` from the [latest release](../../releases/latest).
2. The app isn't code-signed, so Windows may say "Windows protected your PC": click **More info → Run anyway**.

### macOS
Needs **macOS 13 Ventura or newer** (the Electron it's built on no longer runs on macOS 12).

1. Download `uniplayer-v…-arm64.dmg` (Apple Silicon: M1 and newer) or `uniplayer-v…-x64.dmg` (Intel) from the
   [latest release](../../releases/latest).
2. Open the `.dmg` and drag **UniPlayer** into **Applications**.
3. The app isn't signed with a paid Apple certificate, so macOS blocks the first launch ("UniPlayer can't be
   opened", or "is damaged"). Open **Terminal** and run this once, then open UniPlayer as usual:
   ```bash
   xattr -cr "/Applications/UniPlayer.app"
   ```
   (Or, if macOS offers it: **System Settings → Privacy & Security**, scroll down, **Open Anyway** next to UniPlayer.)
4. Lyrics auto-sync (the speech model) needs Apple Silicon; everything else works on Intel Macs too.

### Linux
- **AppImage** (any distribution): download `uniplayer-v…-x86_64.AppImage`, make it executable
  (`chmod +x uniplayer-*.AppImage`) and run it. It adds itself to the app menu and updates itself.
- **Debian / Ubuntu:** download `uniplayer-v…-amd64.deb` and install it (`sudo apt install ./uniplayer-*.deb`).
- On GNOME the tray icon needs the AppIndicator extension.

### iPhone
[UniPlayer for iPhone](https://github.com/younici/uniplayer-ios) is the native iOS version, made by
[pipse363team](https://github.com/pipse363team).
1. Download `sc-player.ipa` from [its latest release](https://github.com/younici/uniplayer-ios/releases/latest).
2. It isn't signed, so install it with **Sideloadly**, **AltStore** or **SideStore** and a free Apple ID (re-sign it
   every 7 days), or with your own certificate.
3. Unlike the computer version it has no route of its own to SoundCloud: where SoundCloud is blocked, it needs your
   own VPN.

### Sign in
Click **Sign in to SoundCloud** to open SoundCloud inside UniPlayer and sign in automatically (the window closes as soon as you're in). For Google or Apple sign-in, or if SoundCloud's bot check blocks the embedded window, use **Sign in with your browser** (opens a local `127.0.0.1` helper page that works in portable builds too) or **Paste token**. Without signing in you can still search, listen, make playlists and open any public profile.

If you sign into a UniPlayer account, your SoundCloud session syncs end-to-end encrypted (`AES-256-GCM` in the `secrets` vault document) across your other computers and mobile devices (iOS and Android), so you only sign in once.

New versions install over the old one; your sign-in, settings and playlists stay.

---

## Good to know

- Some tracks are only streamed encrypted (DRM). If no other upload of the same recording exists, the track says
  `SoundCloud only` and opens on soundcloud.com.
- SoundCloud's bot protection doesn't let apps change playlists on SoundCloud, so the playlists you make here are kept
  on your computer (export them now and then, since they don't travel with your SoundCloud account).
- If SoundCloud changes its site, the app shows an error with **Retry**; if that doesn't help, check for a
  [new version](../../releases/latest). Something broken? Settings → Account → **Report a problem**.
- Settings → Network: **Automatic** uses your own connection, and UniPlayer's own route to SoundCloud only when
  SoundCloud doesn't open over it. The community guide for SoundCloud in Russia with zapret:
  [«Как починить SoundCloud с помощью zapret»](https://github.com/Flowseal/zapret-discord-youtube/issues/7449)
  (by kkkwkswd).

---

## Thanks

- **[Better Lyrics](https://betterlyrics.org):** UniPlayer shows lyrics from Better Lyrics and from Unison, its
  community catalog, with the permission of its author. Many of them are timed word by word, so the words light up
  as they are sung. Thank you!
- **[LRCLIB](https://lrclib.net):** the open lyrics database.
- **[Whisper](https://github.com/openai/whisper)** by OpenAI (MIT): the speech model that matches plain lyrics to the
  song on your computer.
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
