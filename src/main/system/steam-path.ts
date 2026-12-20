import { execFile } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { isAbsolute, join, posix, relative, win32 } from "node:path";

/** The item id in a workshop link ("…/sharedfiles/filedetails/?id=123", "steam://url/CommunityFilePage/123"), or the id itself. */
export function workshopId(link: string): string | null {
  const s = link.trim();
  if (/^\d{5,15}$/.test(s)) return s;
  const steamUrl = /^steam:\/\/url\/CommunityFilePage\/(\d{5,15})(?:[/?#].*)?$/i.exec(s);
  if (steamUrl) return steamUrl[1]!;
  try {
    const u = new URL(/^steamcommunity\.com\//i.test(s) ? `https://${s}` : s);
    if (!/(^|\.)steamcommunity\.com$/i.test(u.hostname)) return null;
    const id = u.searchParams.get("id");
    return id && /^\d{5,15}$/.test(id) ? id : null;
  } catch {
    return null;
  }
}

/** Default Steam directory per operating system. */
export function defaultSteamPath(platform = process.platform, home = homedir()): string {
  if (platform === "darwin") return posix.join(home, "Library/Application Support/Steam");
  if (platform === "linux") return posix.join(home, ".local/share/Steam");
  return "C:\\Program Files (x86)\\Steam";
}

/** Linux: where Steam lives — the usual link, the folder itself, the Flatpak's */
const linuxSteamPaths = (home: string) => [posix.join(home, ".steam/steam"), posix.join(home, ".local/share/Steam"), posix.join(home, ".var/app/com.valvesoftware.Steam/.local/share/Steam")];

/** Parse library folders from Steam's libraryfolders.vdf (both modern "path" and legacy numeric entries). */
export function parseLibraryFolders(vdf: string, platform = process.platform): string[] {
  const folders: string[] = [];
  const norm = (raw: string) => {
    const unescaped = raw.replace(/\\\\/g, "\\").trim();
    return platform === "win32" ? unescaped.replace(/\//g, "\\") : unescaped;
  };
  for (const m of vdf.matchAll(/"path"\s+"([^"]+)"/gi)) {
    const p = norm(m[1]!);
    if (p) folders.push(p);
  }
  for (const m of vdf.matchAll(/"\d+"\s+"([A-Za-z]:\\[^"]+|\/[^"]+)"/g)) {
    const p = norm(m[1]!);
    if (p) folders.push(p);
  }
  return folders;
}

function queryRegValue(key: string, value: string): Promise<string | null> {
  return new Promise((done) => {
    const regBin = process.env.SystemRoot ? join(process.env.SystemRoot, "System32", "reg.exe") : "reg";
    execFile(regBin, ["query", key, "/v", value], { windowsHide: true }, (err, out) => {
      const m = !err && new RegExp(`${value}\\s+REG_\\w+\\s+(.+)`, "i").exec(out);
      done(m ? m[1]!.trim().replace(/\//g, "\\") : null);
    });
  });
}

export async function querySteamRegistry(): Promise<string | null> {
  const candidates: [string, string][] = [
    ["HKCU\\Software\\Valve\\Steam", "SteamPath"],
    ["HKLM\\SOFTWARE\\WOW6432Node\\Valve\\Steam", "InstallPath"],
    ["HKLM\\SOFTWARE\\Valve\\Steam", "InstallPath"],
  ];
  let fallback: string | null = null;
  for (const [key, value] of candidates) {
    const found = await queryRegValue(key, value);
    if (!found) continue;
    if (existsSync(found)) return found;
    fallback ??= found;
  }
  return fallback;
}

export async function resolveSteamPath(platform = process.platform, home = homedir()): Promise<string | null> {
  if (platform === "darwin") {
    const macPath = defaultSteamPath("darwin", home);
    return existsSync(macPath) ? macPath : null;
  }
  if (platform === "linux") return linuxSteamPaths(home).find((p) => existsSync(p)) ?? null;
  return querySteamRegistry();
}

/** Every Steam library folder on this computer (the main one, and those listed in libraryfolders.vdf). */
export async function steamLibraries(platform = process.platform, home = homedir()): Promise<string[]> {
  const seen = new Map<string, string>();
  const add = (p: string | null | undefined) => {
    if (!p) return;
    const trimmed = p.trim().replace(/[\\/]+$/, "");
    if (!trimmed) return;
    const key = platform === "win32" ? trimmed.toLowerCase() : trimmed;
    if (!seen.has(key)) seen.set(key, trimmed);
  };

  add(await resolveSteamPath(platform, home));
  add(defaultSteamPath(platform, home));
  if (platform === "win32") {
    add("C:\\Program Files (x86)\\Steam");
    add("C:\\Program Files\\Steam");
  }

  for (const root of [...seen.values()]) {
    for (const rel of [
      ["config", "libraryfolders.vdf"],
      ["steamapps", "libraryfolders.vdf"],
    ]) {
      try {
        const vdf = readFileSync(join(root, ...rel), "utf8");
        for (const folder of parseLibraryFolders(vdf, platform)) add(folder);
      } catch {
        /* no libraryfolders.vdf at this location */
      }
    }
  }
  return [...seen.values()].filter((r) => existsSync(r));
}

/** Parse Wallpaper Engine's project.json, tolerating a UTF-8 BOM written on Windows. */
export function parseProjectJson(raw: string): { type?: unknown; file?: unknown; title?: unknown } {
  return JSON.parse(raw.replace(/^\uFEFF/, "")) as { type?: unknown; file?: unknown; title?: unknown };
}

/** Verify that `file` resolves strictly inside `root` regardless of drive-letter casing or path separators. */
export function isInsideDir(root: string, file: string, platform = process.platform): boolean {
  const rel = platform === "win32" ? win32.relative(root, file) : relative(root, file);
  const abs = platform === "win32" ? win32.isAbsolute(rel) : isAbsolute(rel);
  return !!rel && !rel.startsWith("..") && !abs;
}
