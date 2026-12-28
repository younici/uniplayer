/**
 * Generates properly padded Android adaptive launcher icons (foreground + full-bleed background +
 * legacy/round mipmaps + anydpi-v26 XMLs) from `assets/app-icon.png` so the UniPlayer crescent and
 * sound waves stay safely inside Android's 66/108 dp adaptive mask safe zone without clipping.
 *
 * Usage:
 *   node scripts/make-android-icons.mjs <android-res-dir> [--preview <output.png>]
 */
import { mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import sharp from "sharp";

const SOURCE = fileURLToPath(new URL("../assets/app-icon.png", import.meta.url));

// Android adaptive icon specification: 108dp canvas with 72dp visible mask (66dp safe circle = 61.1%).
const ADAPTIVE_DENSITIES = [
  { name: "mdpi", fg: 108, legacy: 48 },
  { name: "hdpi", fg: 162, legacy: 72 },
  { name: "xhdpi", fg: 216, legacy: 96 },
  { name: "xxhdpi", fg: 324, legacy: 144 },
  { name: "xxxhdpi", fg: 432, legacy: 192 },
];

const MASTER_SIZE = 1024;
// Inner crop removes the outer squircle border baked into `assets/app-icon.png` so Android's own
// launcher shape mask is the sole edge (zero double-border artifacts).
const INNER_CROP = { left: 112, top: 112, width: 800, height: 800 };
// Emblem occupies ~60% of `assets/app-icon.png` (and ~77% of the 800px inner crop). Scaling that
// inner crop to 620px inside 1024px puts the crescent+waves within ~47% of the 108dp canvas,
// which becomes a balanced ~70% of the visible 72dp launcher icon (safely inside the 66dp circle!).
const FOREGROUND_EMBLEM_SIZE = 540;

function makeBackgroundSvg(size) {
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 ${size} ${size}">
  <defs>
    <radialGradient id="bgGrad" cx="50%" cy="30%" r="75%">
      <stop offset="0%" stop-color="#232630"/>
      <stop offset="55%" stop-color="#13141a"/>
      <stop offset="100%" stop-color="#08080b"/>
    </radialGradient>
  </defs>
  <rect width="${size}" height="${size}" fill="url(#bgGrad)"/>
</svg>`;
}

function makeSoftCircleMaskSvg(size) {
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 ${size} ${size}">
  <defs>
    <radialGradient id="fade" cx="50%" cy="50%" r="50%">
      <stop offset="72%" stop-color="#ffffff" stop-opacity="1"/>
      <stop offset="100%" stop-color="#ffffff" stop-opacity="0"/>
    </radialGradient>
  </defs>
  <rect width="${size}" height="${size}" fill="url(#fade)"/>
</svg>`;
}

async function buildMasterLayers() {
  const bgBuffer = await sharp(Buffer.from(makeBackgroundSvg(MASTER_SIZE))).png().toBuffer();

  const innerResized = await sharp(SOURCE)
    .extract(INNER_CROP)
    .resize(FOREGROUND_EMBLEM_SIZE, FOREGROUND_EMBLEM_SIZE, { kernel: sharp.kernel.lanczos3 })
    .ensureAlpha()
    .toBuffer();

  const fadeMask = await sharp(Buffer.from(makeSoftCircleMaskSvg(FOREGROUND_EMBLEM_SIZE)))
    .png()
    .toBuffer();

  const featheredEmblem = await sharp(innerResized)
    .composite([{ input: fadeMask, blend: "dest-in" }])
    .png()
    .toBuffer();

  const offset = Math.round((MASTER_SIZE - FOREGROUND_EMBLEM_SIZE) / 2);
  const fgBuffer = await sharp({
    create: {
      width: MASTER_SIZE,
      height: MASTER_SIZE,
      channels: 4,
      background: { r: 0, g: 0, b: 0, alpha: 0 },
    },
  })
    .composite([{ input: featheredEmblem, left: offset, top: offset }])
    .png()
    .toBuffer();

  // Composed 72/108 visible crop for legacy ic_launcher / ic_launcher_round.
  const composedFull = await sharp(bgBuffer)
    .composite([{ input: fgBuffer, left: 0, top: 0 }])
    .png()
    .toBuffer();
  const visibleSize = Math.round((MASTER_SIZE * 72) / 108); // 683px
  const visibleOffset = Math.round((MASTER_SIZE - visibleSize) / 2);
  const legacySquareMaster = await sharp(composedFull)
    .extract({ left: visibleOffset, top: visibleOffset, width: visibleSize, height: visibleSize })
    .resize(512, 512, { kernel: sharp.kernel.lanczos3 })
    .png()
    .toBuffer();

  const roundMask = await sharp(
    Buffer.from(
      `<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512"><circle cx="256" cy="256" r="256" fill="#fff"/></svg>`,
    ),
  )
    .png()
    .toBuffer();
  const legacyRoundMaster = await sharp(legacySquareMaster)
    .ensureAlpha()
    .composite([{ input: roundMask, blend: "dest-in" }])
    .png()
    .toBuffer();

  return { bgBuffer, fgBuffer, composedFull, legacySquareMaster, legacyRoundMaster };
}

const ADAPTIVE_XML = `<?xml version="1.0" encoding="utf-8"?>
<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@mipmap/ic_launcher_background"/>
    <foreground android:drawable="@mipmap/ic_launcher_foreground"/>
</adaptive-icon>
`;

async function writePreview(composedFull, previewPath) {
  const tile = 256;
  const visible = Math.round((MASTER_SIZE * 72) / 108);
  const off = Math.round((MASTER_SIZE - visible) / 2);
  const base = await sharp(composedFull)
    .extract({ left: off, top: off, width: visible, height: visible })
    .resize(tile, tile)
    .ensureAlpha()
    .png()
    .toBuffer();

  const shapes = [
    `<svg width="${tile}" height="${tile}" xmlns="http://www.w3.org/2000/svg"><circle cx="128" cy="128" r="126" fill="#fff"/></svg>`,
    `<svg width="${tile}" height="${tile}" xmlns="http://www.w3.org/2000/svg"><rect x="2" y="2" width="252" height="252" rx="64" fill="#fff"/></svg>`,
    `<svg width="${tile}" height="${tile}" xmlns="http://www.w3.org/2000/svg"><rect x="2" y="2" width="252" height="252" rx="28" fill="#fff"/></svg>`,
  ];
  const masked = await Promise.all(
    shapes.map(async (s) =>
      sharp(base)
        .composite([{ input: await sharp(Buffer.from(s)).png().toBuffer(), blend: "dest-in" }])
        .png()
        .toBuffer(),
    ),
  );
  mkdirSync(path.dirname(previewPath), { recursive: true });
  await sharp({
    create: { width: 900, height: 320, channels: 4, background: { r: 28, g: 30, b: 36, alpha: 1 } },
  })
    .composite([
      { input: masked[0], left: 32, top: 32 },
      { input: masked[1], left: 322, top: 32 },
      { input: masked[2], left: 612, top: 32 },
    ])
    .png()
    .toFile(previewPath);
  console.log(`Preview written to ${previewPath}`);
}

const args = process.argv.slice(2);
const previewIdx = args.indexOf("--preview");
const previewPath = previewIdx >= 0 ? args[previewIdx + 1] : null;
const resDir = args.find((a, i) => !a.startsWith("--") && (previewIdx < 0 || i !== previewIdx + 1));

const { bgBuffer, fgBuffer, composedFull, legacySquareMaster, legacyRoundMaster } = await buildMasterLayers();

if (previewPath) {
  await writePreview(composedFull, previewPath);
}

if (resDir) {
  for (const d of ADAPTIVE_DENSITIES) {
    const dir = path.join(resDir, `mipmap-${d.name}`);
    mkdirSync(dir, { recursive: true });
    await sharp(bgBuffer).resize(d.fg, d.fg).png().toFile(path.join(dir, "ic_launcher_background.png"));
    await sharp(fgBuffer).resize(d.fg, d.fg).png().toFile(path.join(dir, "ic_launcher_foreground.png"));
    await sharp(legacySquareMaster).resize(d.legacy, d.legacy).png().toFile(path.join(dir, "ic_launcher.png"));
    await sharp(legacyRoundMaster).resize(d.legacy, d.legacy).png().toFile(path.join(dir, "ic_launcher_round.png"));
  }
  const anydpi = path.join(resDir, "mipmap-anydpi-v26");
  mkdirSync(anydpi, { recursive: true });
  writeFileSync(path.join(anydpi, "ic_launcher.xml"), ADAPTIVE_XML);
  writeFileSync(path.join(anydpi, "ic_launcher_round.xml"), ADAPTIVE_XML);
  console.log(`Generated Android adaptive icons in ${resDir}`);
}
