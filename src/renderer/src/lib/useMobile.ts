import { useSyncExternalStore } from "react";
import { isMobile } from "@shared/platform";

/** Media query matching narrow viewports where the touch-first mobile shell is shown. */
export const MOBILE_QUERY = "(max-width: 768px)";

function subscribeMobileViewport(listener: () => void): () => void {
  const mql = window.matchMedia(MOBILE_QUERY);
  mql.addEventListener("change", listener);
  return () => mql.removeEventListener("change", listener);
}

function getMobileViewport(): boolean {
  return isMobile() || window.matchMedia(MOBILE_QUERY).matches;
}

/** Returns true on mobile OSes (Android/iOS) or viewports matching `MOBILE_QUERY`. */
export function useIsMobile(): boolean {
  return useSyncExternalStore(subscribeMobileViewport, getMobileViewport, () => false);
}
