import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

function shortVersion(): string {
  const { version } = JSON.parse(readFileSync("package.json", "utf8")) as { version: string };
  const [major, minor = "0", patch = "0"] = version.split(".");
  if (patch !== "0") return `v${major}.${minor}.${patch}`;
  if (minor !== "0") return `v${major}.${minor}`;
  return `v${major}`;
}

/**
 * Standalone Vite config for building the React renderer into `out/renderer` for Tauri v2
 * (Desktop + Android) without requiring Electron.
 */
export default defineConfig({
  root: resolve("src/renderer"),
  base: "./",
  resolve: {
    alias: {
      "@shared": resolve("src/shared"),
      "@": resolve("src/renderer/src"),
      "@assets": resolve("assets"),
    },
  },
  plugins: [react(), tailwindcss()],
  define: {
    __APP_VERSION__: JSON.stringify(shortVersion()),
  },
  build: {
    outDir: resolve("out/renderer"),
    emptyOutDir: true,
    minify: true,
  },
});
