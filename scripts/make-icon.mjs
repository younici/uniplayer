// Renders the UniPlayer app icon (assets/app-icon.png) to build/icon.png (512×512; electron-builder turns it into the
// Windows .ico and macOS .icns) and resources/icon.png (256×256 for the window, taskbar and tray). Run: node scripts/make-icon.mjs
import { mkdirSync } from "node:fs";
import sharp from "sharp";

mkdirSync("build", { recursive: true });
await sharp("assets/app-icon.png").resize(512, 512).png().toFile("build/icon.png");
// the window and the tray (bundled with main)
mkdirSync("resources", { recursive: true });
await sharp("assets/app-icon.png").resize(256, 256).png().toFile("resources/icon.png");
console.log("build/icon.png, resources/icon.png");

// the macOS menu bar: a black-on-clear "template" (macOS colours it), 16 pt and its @2x
await sharp("assets/tray-template.svg", { density: 600 }).resize(16, 16).png().toFile("resources/trayTemplate.png");
await sharp("assets/tray-template.svg", { density: 1200 }).resize(32, 32).png().toFile("resources/trayTemplate@2x.png");
console.log("resources/trayTemplate.png, @2x");

// the taskbar thumbnail buttons (⏮ ⏯ ⏭), 16 px and 32 px for scaled displays
for (const name of ["play", "pause", "next", "previous"]) {
  await sharp(`assets/thumbar/${name}.svg`, { density: 600 }).resize(16, 16).png().toFile(`resources/thumb-${name}.png`);
  await sharp(`assets/thumbar/${name}.svg`, { density: 1200 }).resize(32, 32).png().toFile(`resources/thumb-${name}@2x.png`);
}
console.log("resources/thumb-*.png");
