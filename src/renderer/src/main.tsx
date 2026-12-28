import "./styles/fonts.css";
import "./styles/globals.css";
import "./styles/studio.css";
import "./styles/now-playing.css";
import "./styles/home.css";
import "./styles/studio-shell.css";
import { QueryClientProvider } from "@tanstack/react-query";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { queryClient } from "@/api/queries";
import { initAndroidBack } from "@/lib/androidBack";
import { initActivity, subscribeActivity } from "@/lib/activity";
import { watchLyricsSync } from "@/lib/lyricsSync";
import { initRoom, useRoom } from "@/state/room";
import { initConnectStore, useConnect } from "@/state/connect";
import { ask, useDialog } from "@/state/dialog";
import { isAndroid, isMac } from "@shared/platform";
import { initAnimationClock } from "@/lib/animClock";
import { applyQuality } from "@/lib/quality";
import { call } from "@/lib/sky";
import { useAuth } from "@/state/auth";
import { initAudioPrefs } from "@/audio/prefs";
import { initSystemBridge } from "@/lib/system";
import { initMediaSession } from "@/lib/media-session";
import { initKeys } from "@/lib/keys";
import { initReactive } from "@/lib/reactive";
import { initCoverTint } from "@/lib/cover-tint";
import { initLook } from "@/lib/look";
import { initSocial } from "@/state/social";
import { initLikes } from "@/state/likes";
import { initOffline, useOffline } from "@/state/offline";
import { initVolume, player, roomPlayer, usePlayer } from "@/state/player";
import { useNav } from "@/state/nav";
import { useUi } from "@/state/ui";
import { useSocial } from "@/state/social";
import { useSettings } from "@/state/settings";
import App from "./App";

async function boot() {
  // Block Chromium's default file-drop navigation when a file is dropped outside a drop target.
  window.addEventListener("dragover", (e) => e.preventDefault());
  window.addEventListener("drop", (e) => e.preventDefault());
  // macOS keeps its own window buttons at the top left: the title bars leave room for them (studio-shell.css)
  const plat = window.sky?.platform ?? (isAndroid() ? "android" : isMac() ? "darwin" : "web");
  document.documentElement.dataset.platform = plat;
  initActivity();
  initAndroidBack();
  watchLyricsSync();
  initRoom();
  initConnectStore();
  try {
    useSettings.getState().hydrate(await call("store:get"));
  } catch {
    /* defaults */
  }
  applyQuality(useSettings.getState().quality);
  initVolume();
  initAudioPrefs();
  initSystemBridge();
  initMediaSession();
  initKeys();
  initReactive();
  initCoverTint();
  initLook();
  initSocial();
  void useAuth.getState().init();
  initLikes();
  initOffline();

  // development (or a local smoke run): the stores, for driving the page from DevTools (window.__sc)
  if (import.meta.env.DEV || (location.hostname === "127.0.0.1" && location.search === "?sc-debug")) Object.assign(window, { __sc: { player, usePlayer, useNav, useUi, useSettings, useSocial, useOffline, queryClient, call, useRoom, roomPlayer, useConnect, useDialog, ask } });

  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <QueryClientProvider client={queryClient}>
        <App />
      </QueryClientProvider>
    </StrictMode>,
  );
  initAnimationClock(subscribeActivity);
}

void boot();
