import { app, type BrowserWindow } from "electron";
import electronUpdater from "electron-updater";
import type { UpdateStatus } from "@shared/ipc";
import { log } from "./log";
import { isPortableRelease } from "./updater-check";

const { autoUpdater } = electronUpdater;
const EVERY = 6 * 3600 * 1000;

/**
 * Updates from GitHub Releases (younici/uniplayer). The installed app downloads the new version when asked and
 * installs it on restart. A portable .exe can't replace itself, so it is only told that a new version exists (with a
 * link to the release). Off in development.
 */
let status: UpdateStatus = { state: "idle" };
let autoInstall = false;
let send: (s: UpdateStatus) => void = () => {};
let beforeInstall: () => void = () => {};
const portable = () => isPortableRelease();

function setStatus(next: UpdateStatus) {
  status = next;
  send(status);
}

function quitAndInstallNow() {
  beforeInstall();
  autoUpdater.quitAndInstall(false, true);
}

export function initUpdater(win: () => BrowserWindow | null, enabled: () => boolean, onBeforeInstall: () => void = () => {}) {
  beforeInstall = onBeforeInstall;
  send = (s) => {
    const w = win();
    if (w && !w.isDestroyed()) w.webContents.send("update:status", s);
  };
  if (!app.isPackaged) return;
  // the feed itself, not resources/app-update.yml: the portable .exe has no such file, so it never heard of a new
  // version ("update: ENOENT … app-update.yml"). Same as package.json → build.publish.
  autoUpdater.setFeedURL({ provider: "github", owner: "younici", repo: "uniplayer" });
  autoUpdater.autoDownload = false;
  autoUpdater.autoInstallOnAppQuit = true;
  autoUpdater.on("checking-for-update", () => setStatus({ state: "checking" }));
  autoUpdater.on("update-not-available", () => setStatus({ state: "none" }));
  autoUpdater.on("update-available", (info) => setStatus({ state: "available", version: info.version, portable: portable() }));
  autoUpdater.on("download-progress", (p) => {
    if (status.state === "available" || status.state === "downloading") setStatus({ state: "downloading", version: status.version, percent: Math.round(p.percent) });
  });
  autoUpdater.on("update-downloaded", (info) => {
    setStatus({ state: "ready", version: info.version });
    if (autoInstall) {
      autoInstall = false;
      quitAndInstallNow();
    }
  });
  autoUpdater.on("error", (err) => {
    autoInstall = false;
    // the first line only: electron-updater appends the response headers and a stack
    log("main", `update: ${err.message.split("\n")[0]}`);
    setStatus({ state: "error", message: err.message });
  });
  const auto = () => {
    if (enabled()) void check();
  };
  setTimeout(auto, 8000);
  setInterval(auto, EVERY);
}

export const updateStatus = () => status;

export async function check(): Promise<UpdateStatus> {
  if (!app.isPackaged) return { state: "none" };
  if (status.state === "downloading" || status.state === "ready") return status;
  try {
    await autoUpdater.checkForUpdates();
  } catch (err) {
    setStatus({ state: "error", message: (err as Error).message });
  }
  return status;
}

export function download() {
  if (status.state === "available" && !portable()) {
    setStatus({ state: "downloading", version: status.version, percent: 0 });
    void autoUpdater.downloadUpdate().catch((e) => {
      autoInstall = false;
      setStatus({ state: "error", message: e instanceof Error ? e.message : String(e) });
    });
  }
}

export function install() {
  if (status.state === "ready") quitAndInstallNow();
}

/** One-click update: downloads if needed and restarts to install immediately when done. */
export function installNow() {
  if (status.state === "ready") {
    quitAndInstallNow();
    return;
  }
  if (status.state === "downloading") {
    autoInstall = true;
    return;
  }
  if (status.state === "available" && !portable()) {
    autoInstall = true;
    setStatus({ state: "downloading", version: status.version, percent: 0 });
    void autoUpdater.downloadUpdate().catch((e) => {
      autoInstall = false;
      setStatus({ state: "error", message: e instanceof Error ? e.message : String(e) });
    });
  }
}
