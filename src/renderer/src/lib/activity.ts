import { useSyncExternalStore } from "react";
import type { WindowActivity } from "@shared/ipc";
import { isMobile } from "@shared/platform";
import { on } from "./sky";

/**
 * Is anyone looking? main reports the window state (active / blurred / hidden); the page's own visibility covers the
 * rest. It lives on <html data-activity>, where CSS pauses animations, and canvas/JS loops subscribe here.
 */
let hasMainActivity = false;
let fromMain: WindowActivity = "active";

function computeActivity(): WindowActivity {
  if (document.visibilityState !== "visible") return "hidden";
  if (hasMainActivity) return fromMain;
  // Android WebView frequently reports document.hasFocus() === false while visible on screen.
  if (isMobile()) return "active";
  return document.hasFocus() ? "active" : "blurred";
}

let current: WindowActivity = computeActivity();
const listeners = new Set<() => void>();

function update() {
  const next = computeActivity();
  if (next === current) return;
  current = next;
  document.documentElement.dataset.activity = current;
  listeners.forEach((l) => l());
}

export function initActivity() {
  document.documentElement.dataset.activity = current;
  on("win:activity", (a) => {
    hasMainActivity = true;
    fromMain = a;
    update();
  });
  document.addEventListener("visibilitychange", update);
  window.addEventListener("focus", update);
  window.addEventListener("blur", update);
  window.addEventListener("pageshow", update);
  window.addEventListener("pagehide", update);
  // dev only: pretend the window is in front (window.__activity("active")), for driving the page from DevTools
  if (import.meta.env.DEV)
    Object.assign(window, {
      __activity: (a: WindowActivity) => {
        hasMainActivity = true;
        fromMain = a;
        update();
      },
    });
}

export const getActivity = () => current;

export function subscribeActivity(cb: () => void) {
  listeners.add(cb);
  return () => listeners.delete(cb);
}

export function useActivity() {
  return useSyncExternalStore(subscribeActivity, getActivity);
}
