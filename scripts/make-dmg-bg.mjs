/**
 * Generates the macOS `.dmg` installer background (`build/dmg-background.png`, 660×440) with
 * clear drag-to-Applications guidance and the one-time first-launch Terminal command (`xattr -cr`).
 *
 * Run: `node scripts/make-dmg-bg.mjs`
 */
import { mkdirSync } from "node:fs";
import sharp from "sharp";

const W = 660;
const H = 440;

// Layout coordinates mirror `bundle.macOS.dmg` in `rust/apps/tauri-app/tauri.conf.json`:
//   appPosition:               (180, 148)
//   applicationFolderPosition: (480, 148)
const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}" viewBox="0 0 ${W} ${H}">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#14141b"/>
      <stop offset="100%" stop-color="#0b0b0f"/>
    </linearGradient>
    <radialGradient id="glow" cx="50%" cy="22%" r="55%">
      <stop offset="0%" stop-color="#b2a0e6" stop-opacity="0.16"/>
      <stop offset="100%" stop-color="#b2a0e6" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="card" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#ffffff" stop-opacity="0.06"/>
      <stop offset="100%" stop-color="#ffffff" stop-opacity="0.03"/>
    </linearGradient>
  </defs>

  <rect width="${W}" height="${H}" fill="url(#bg)"/>
  <rect width="${W}" height="${H}" fill="url(#glow)"/>

  <!-- Header -->
  <text x="330" y="42" text-anchor="middle" fill="#f3f3f7" font-family="-apple-system, BlinkMacSystemFont, 'SF Pro Display', 'Helvetica Neue', sans-serif" font-size="18" font-weight="600" letter-spacing="-0.2">
    UniPlayer
  </text>
  <text x="330" y="64" text-anchor="middle" fill="#9a9aa8" font-family="-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Helvetica Neue', sans-serif" font-size="12" font-weight="400">
    1. Drag UniPlayer into Applications  ·  Перетащите UniPlayer в Программы
  </text>

  <!-- Subtle drop-zone pedestals behind Finder icons at (180, 148) and (480, 148) -->
  <rect x="118" y="84" width="124" height="128" rx="18" fill="#ffffff" fill-opacity="0.025" stroke="#ffffff" stroke-opacity="0.07" stroke-width="1"/>
  <rect x="418" y="84" width="124" height="128" rx="18" fill="#ffffff" fill-opacity="0.025" stroke="#ffffff" stroke-opacity="0.07" stroke-width="1"/>

  <!-- Arrow from App (180, 148) to Applications (480, 148) -->
  <g stroke="#b2a0e6" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" fill="none" opacity="0.85">
    <line x1="278" y1="148" x2="380" y2="148"/>
    <polyline points="369,138 381,148 369,158"/>
  </g>

  <!-- First-launch Gatekeeper instruction card -->
  <rect x="28" y="248" width="604" height="164" rx="14" fill="url(#card)" stroke="#ffffff" stroke-opacity="0.11" stroke-width="1"/>

  <text x="48" y="274" fill="#f3f3f7" font-family="-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Helvetica Neue', sans-serif" font-size="12.5" font-weight="600">
    2. First launch on macOS  ·  Первый запуск (если macOS пишет «повреждено» / «пошкоджено»)
  </text>
  <text x="48" y="294" fill="#a5a5b5" font-family="-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Helvetica Neue', sans-serif" font-size="11.5">
    Open Terminal and run this command once after copying to Applications:
  </text>
  <text x="48" y="311" fill="#a5a5b5" font-family="-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Helvetica Neue', sans-serif" font-size="11.5">
    Откройте Терминал и выполните один раз после переноса в Программы:
  </text>

  <!-- Copyable command box -->
  <rect x="48" y="325" width="564" height="38" rx="9" fill="#07070a" stroke="#b2a0e6" stroke-opacity="0.38" stroke-width="1"/>
  <text x="330" y="349" text-anchor="middle" fill="#e6defc" font-family="'SF Mono', Menlo, Monaco, Consolas, monospace" font-size="13.5" font-weight="600">
    xattr -cr /Applications/UniPlayer.app
  </text>

  <text x="330" y="392" text-anchor="middle" fill="#818192" font-family="-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Helvetica Neue', sans-serif" font-size="10.8">
    Needed only once · Future updates install automatically inside Settings → App → Updates
  </text>
</svg>`;

mkdirSync("build", { recursive: true });
await sharp(Buffer.from(svg)).png({ compressionLevel: 9 }).toFile("build/dmg-background.png");
console.log("Generated build/dmg-background.png (660x440)");
