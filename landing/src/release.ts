/**
 * The latest UniPlayer release, read from GitHub's public API in the browser. One request lists recent releases: the
 * newest published one gives the download links, and the asset counters of all of them give the download total. The
 * answer is kept in sessionStorage for 1 minute, so moving around the page or reloading doesn't spend the visitor's
 * 60 unauthenticated GitHub requests per hour.
 */
export const REPO = "younici/uniplayer";
export const REPO_URL = `https://github.com/${REPO}`;
export const RELEASES_URL = `${REPO_URL}/releases/latest`;

export type BuildId = "win-setup" | "win-portable" | "mac-arm" | "mac-x64" | "linux-appimage" | "linux-deb" | "ios-ipa" | "android-apk";
export type Os = "windows" | "mac" | "linux" | "ios" | "android" | "unknown";

export interface Build {
  id: BuildId;
  url: string;
  size: number;
}

export interface Release {
  version: string;
  builds: Partial<Record<BuildId, Build>>;
  downloads: number;
}

/** Which asset is which build: matches both Electron (`scripts/dist.mjs`) and Tauri v2 bundle names. */
const PATTERNS: [BuildId, RegExp][] = [
  ["win-setup", /setup.*\.exe$/i],
  ["win-portable", /portable.*\.exe$/i],
  ["mac-arm", /(?:arm64|aarch64)\.dmg$/i],
  ["mac-x64", /x64\.dmg$/i],
  ["linux-appimage", /\.AppImage$/i],
  ["linux-deb", /\.deb$/i],
  ["ios-ipa", /\.ipa$/i],
  ["android-apk", /\.apk$/i],
];

/** Files people download, not update feeds (latest.yml, latest.json, .sig, .blockmap) or updater archives. */
const COUNTED = /\.(exe|msi|dmg|AppImage|deb|ipa|apk)$/i;

interface GhAsset {
  name: string;
  browser_download_url: string;
  size: number;
  download_count: number;
}
interface GhRelease {
  tag_name: string;
  draft: boolean;
  prerelease: boolean;
  assets: GhAsset[];
}

const CACHE_KEY = "uniplayer-release";
const CACHE_MS = 60_000;

export async function fetchRelease(signal?: AbortSignal): Promise<Release> {
  try {
    const cached = JSON.parse(sessionStorage.getItem(CACHE_KEY) ?? "null") as { at: number; release: Release } | null;
    if (cached && Date.now() - cached.at < CACHE_MS) return cached.release;
  } catch {
    /* a broken cache entry is simply fetched again */
  }
  const res = await fetch(`https://api.github.com/repos/${REPO}/releases?per_page=30`, {
    headers: { Accept: "application/vnd.github+json" },
    cache: "no-cache",
    signal,
  });
  if (!res.ok) throw new Error(`GitHub answered ${res.status}`);
  const list = (await res.json()) as GhRelease[];
  const latest = list.find((r) => !r.draft && !r.prerelease);
  if (!latest) throw new Error("No published release yet");
  const builds: Release["builds"] = {};
  for (const a of latest.assets) {
    const match = PATTERNS.find(([, re]) => re.test(a.name));
    if (match && !builds[match[0]]) builds[match[0]] = { id: match[0], url: a.browser_download_url, size: a.size };
  }
  const downloads = list.reduce((n, r) => n + r.assets.filter((a) => COUNTED.test(a.name)).reduce((m, a) => m + a.download_count, 0), 0);
  const release: Release = { version: latest.tag_name, builds, downloads };
  try {
    sessionStorage.setItem(CACHE_KEY, JSON.stringify({ at: Date.now(), release }));
  } catch {
    /* private mode: no cache, still works */
  }
  return release;
}

/** The visitor's system from the user agent. iPadOS reports itself as a Mac, so a Mac with a touch screen is an iPad. */
export function detectOs(): Os {
  const ua = navigator.userAgent;
  if (/iPhone|iPad|iPod/i.test(ua) || (/Macintosh/i.test(ua) && navigator.maxTouchPoints > 1)) return "ios";
  if (/Android/i.test(ua)) return "android";
  if (/Windows/i.test(ua)) return "windows";
  if (/Macintosh|Mac OS X/i.test(ua)) return "mac";
  if (/Linux|X11|CrOS/i.test(ua)) return "linux";
  return "unknown";
}

interface UaData {
  getHighEntropyValues(hints: string[]): Promise<{ architecture?: string }>;
}

/**
 * Whether a Mac is Intel. Chromium browsers can say so; Safari and Firefox can't, and then Apple Silicon is assumed,
 * since every Mac sold since 2020 has it. The other build stays one click away in the download section.
 */
export async function isIntelMac(): Promise<boolean> {
  const data = (navigator as Navigator & { userAgentData?: UaData }).userAgentData;
  if (!data) return false;
  try {
    const { architecture } = await data.getHighEntropyValues(["architecture"]);
    return architecture === "x86";
  } catch {
    return false;
  }
}

/** The build the hero button offers for a system, or null when unknown. */
export function primaryBuild(os: Os, intel: boolean): BuildId | null {
  if (os === "windows") return "win-setup";
  if (os === "mac") return intel ? "mac-x64" : "mac-arm";
  if (os === "linux") return "linux-appimage";
  if (os === "ios") return "ios-ipa";
  if (os === "android") return "android-apk";
  return null;
}

export const formatSize = (bytes: number) => `${Math.round(bytes / 1_000_000)} MB`;
