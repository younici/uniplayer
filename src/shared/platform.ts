interface PlatformGlobals {
  process?: { platform?: string };
  sky?: { platform?: string };
  window?: { sky?: { platform?: string }; __TAURI_INTERNALS__?: unknown };
  navigator?: { userAgent?: string; platform?: string; maxTouchPoints?: number };
}

function getPlatformGlobals(): PlatformGlobals {
  return globalThis as unknown as PlatformGlobals;
}

function getUserAgent(userAgent?: string): string {
  if (userAgent !== undefined) return userAgent;
  return getPlatformGlobals().navigator?.userAgent ?? "";
}

function getPlatformName(platform?: string): string | undefined {
  if (platform) return platform;
  const g = getPlatformGlobals();
  return g.process?.platform ?? g.sky?.platform ?? g.window?.sky?.platform;
}

/** Returns true when running on macOS (`darwin`). */
export function isMac(platform?: string): boolean {
  const name = getPlatformName(platform);
  if (name) return name === "darwin";
  const ua = getUserAgent();
  if (ua) return /Macintosh|Mac OS X/.test(ua);
  return false;
}

/** Returns true when running on Windows (`win32`). */
export function isWindows(platform?: string): boolean {
  const name = getPlatformName(platform);
  if (name) return name === "win32";
  const ua = getUserAgent();
  if (ua) return /Windows/i.test(ua);
  return false;
}

/** Returns true when running on Android. */
export function isAndroid(userAgent?: string): boolean {
  return /Android/i.test(getUserAgent(userAgent));
}

/** Returns true when running on iOS or iPadOS. */
export function isIos(userAgent?: string): boolean {
  const ua = getUserAgent(userAgent);
  if (/iPhone|iPad|iPod/i.test(ua)) return true;
  if (userAgent === undefined) {
    const nav = getPlatformGlobals().navigator;
    if (nav?.platform === "MacIntel" && (nav.maxTouchPoints ?? 0) > 1) return true;
  }
  return false;
}

/** Returns true when running on a mobile OS (Android or iOS/iPadOS). */
export function isMobile(userAgent?: string): boolean {
  return isAndroid(userAgent) || isIos(userAgent);
}

/** Returns true when hosted inside a Tauri v2 WebView. */
export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/**
 * Returns true on platforms where WebView compositing makes heavy `backdrop-filter`
 * and 30 fps background canvases expensive (Android WebView and Linux WebKitGTK).
 */
export function shouldAutoLite(platform?: string, userAgent?: string): boolean {
  const ua = getUserAgent(userAgent);
  if (isAndroid(ua)) return true;
  const name = getPlatformName(platform);
  const isLinux = name ? name === "linux" : /Linux/i.test(ua) && !/Android/i.test(ua);
  if (!isLinux) return false;
  if (isTauri()) return true;
  return /AppleWebKit/i.test(ua) && !/(Chrome|Chromium|Edg|Electron)\//i.test(ua);
}
