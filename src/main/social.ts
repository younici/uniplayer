import { randomBytes, randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { hostname } from "node:os";
import { join as joinPath } from "node:path";
import { app, nativeImage, net, Notification, type BrowserWindow } from "electron";
import type { Look } from "@shared/ipc";
import type { Friends, Message, ModRoles, RoomInvite, SocialProfile, SocialStatus, SocialTrack, SocialUpdate, SubscriptionPlan, SubscriptionStatus, ThemeLook, WsPage, WsReported, WsSort, WsThemeFull, SharedPlaylist } from "@shared/social";
import { ScError } from "./soundcloud";
import { prefs } from "./store";
import { writeFileAtomic } from "./store/atomic";
import { getSecret, setSecret } from "./store/secrets";
import { readBackground, saveBackground } from "./system/background";
import { log } from "./system/log";
import { appIcon, showWindow } from "./system/tray";
import { send } from "./windows/main-window";

/**
 * uni player's own server (server/README.md): the messenger, the workshop, the user count. The address comes with the
 * build (server.local.json); in development SC_API may point at a local one. The device's secret is kept encrypted;
 * the page never sees it or the server's address beyond picture links.
 */
const BASE = (!app.isPackaged && process.env.SC_API?.replace(/\/$/, "")) || __SC_API__;

let win: () => BrowserWindow | null = () => null;
let profile: SocialProfile | null = null;
let friends: Friends | null = null;
let timer: ReturnType<typeof setInterval> | null = null;

// ---- small local state: where the last poll stopped, the install id for the count -------------------------------

interface Local {
  since: number;
  v: number;
  install: string;
  pinged: string;
  /**
   * This app among others under the same friend code (an account's PC and phone share it): X-Instance. Random and of
   * its own, so it ties to nothing else (not even the install id the user count uses).
   */
  instance: string;
  /** distinct online workshop theme ids downloaded on this machine (used for free 2-download cap when unjoined) */
  installedThemes?: string[];
}
const localPath = () => joinPath(app.getPath("userData"), "social.json");
let local: Local | null = null;

function loc(): Local {
  if (local) return local;
  try {
    local = { since: 0, v: -1, install: "", pinged: "", instance: "", ...(JSON.parse(readFileSync(localPath(), "utf8")) as Partial<Local>) };
  } catch {
    local = { since: 0, v: -1, install: "", pinged: "", instance: "" };
  }
  if (!local.install || !/^[A-Za-z0-9_-]{16,64}$/.test(local.instance ?? "")) {
    local.install ||= randomUUID();
    local.instance = randomBytes(16).toString("base64url");
    saveLocal();
  }
  return local;
}
function saveLocal() {
  if (!local) return;
  try {
    writeFileAtomic(localPath(), JSON.stringify(local));
  } catch {
    /* next time */
  }
}

// ---- requests -----------------------------------------------------------------------------------------------------

export async function api<T>(
  method: string,
  path: string,
  opts: { body?: unknown; raw?: Buffer; auth?: boolean; timeout?: number; admin?: string; headers?: Record<string, string>; binary?: boolean } = {},
): Promise<T> {
  if (!BASE) throw new ScError("unavailable", "no server in this build");
  // what this app can do: the server sends room invitations only to apps that can join
  const headers: Record<string, string> = { "user-agent": `uniplayer/${app.getVersion()}`, "x-sc-features": "rooms" };
  const secret = getSecret("socialSecret");
  if (!opts.admin) {
    if (opts.auth !== false && secret) {
      headers.authorization = `Bearer ${secret}`;
      headers["x-instance"] = instanceTag();
    }
    const subToken = getSecret("subscriptionToken");
    if (subToken && !opts.headers?.["x-sub-token"]) {
      headers["x-sub-token"] = subToken;
      headers["x-sub-device"] = instanceTag();
    }
  } else {
    headers.authorization = `Admin ${opts.admin}`;
  }
  if (opts.body !== undefined) headers["content-type"] = "application/json";
  Object.assign(headers, opts.headers);
  let res: Response;
  try {
    res = await net.fetch(BASE + path, {
      method,
      headers,
      body: opts.raw ? new Uint8Array(opts.raw) : opts.body !== undefined ? JSON.stringify(opts.body) : undefined,
      signal: AbortSignal.timeout(opts.timeout ?? 15_000),
    });
  } catch {
    throw new ScError("offline", "UniPlayer's server didn't answer");
  }
  // the backup's sealed bytes
  if (opts.binary && res.ok) return (await res.arrayBuffer()) as T;
  const text = await res.text();
  const data = text && res.headers.get("content-type")?.includes("json") ? (JSON.parse(text) as unknown) : null;
  if (res.ok) return data as T;
  const message = (data as { error?: string } | null)?.error ?? `HTTP ${res.status}`;
  if (res.status === 401 && secret && !opts.admin && !path.startsWith("/v1/subscription/")) {
    // the server doesn't know this device (its data was reset, or the profile was deleted elsewhere)
    setSecret("socialSecret", null);
    profile = null;
  }
  const code =
    res.status === 401
      ? "unauthorized"
      : res.status === 402
        ? "subscription"
        : res.status === 409 && message === "device_limit_reached"
          ? "device_limit_reached"
          : res.status === 429
            ? "rate_limited"
            : res.status === 404
              ? "not_found"
              : "unknown";
  throw new ScError(code, message);
}

export const joined = () => !!BASE && !!getSecret("socialSecret");
/** this app's X-Instance tag (sent with the friend code's secret) */
export const instanceTag = () => loc().instance;
/** the friend code's secret, for the backup (main/backup) */
export const friendSecret = () => getSecret("socialSecret");
/** A friend code from a backup becomes this computer's (the old one, if any, stays among the sealed old secrets). */
export async function adoptFriendSecret(secret: string) {
  setSecret("socialSecret", secret);
  profile = null;
  friends = null;
  await status().catch(() => undefined);
}
/** the server's address and the device's secret, for a room's event stream (main/rooms.ts) */
export const serverBase = () => BASE;
export const myCode = () => profile?.code ?? "";
export const friendName = (code: string) => friends?.friends.find((f) => f.code === code)?.name || code;
const needProfile = () => {
  if (!joined()) throw new ScError("unauthorized", "no profile yet");
};

// ---- the messenger ------------------------------------------------------------------------------------------------

export async function status(): Promise<SocialStatus> {
  if (!BASE) return { available: false, profile: null };
  if (joined() && !profile) {
    try {
      profile = await api<SocialProfile>("GET", "/v1/me");
    } catch (e) {
      // offline: show what we know (the code is in the secret's profile cache next time)
      if (!(e instanceof ScError) || e.code !== "unauthorized") throw e;
    }
  }
  return { available: true, profile };
}

export async function join(name: string): Promise<SocialStatus> {
  if (joined()) return status();
  const r = await api<{ code: string; secret: string; name: string }>("POST", "/v1/register", { body: { name }, auth: false });
  setSecret("socialSecret", r.secret);
  profile = { code: r.code, name: r.name, shareNow: false };
  Object.assign(loc(), { since: 0, v: -1 });
  saveLocal();
  startPolling();
  return { available: true, profile };
}

export async function updateProfile(patch: { name?: string; shareNow?: boolean }): Promise<SocialStatus> {
  needProfile();
  profile = await api<SocialProfile>("PUT", "/v1/me", { body: patch });
  return { available: true, profile };
}

export async function leave(): Promise<SocialStatus> {
  if (joined()) await api("DELETE", "/v1/me");
  setSecret("socialSecret", null);
  profile = null;
  friends = null;
  Object.assign(loc(), { since: 0, v: -1 });
  saveLocal();
  return { available: !!BASE, profile: null };
}

export async function getFriends(): Promise<Friends> {
  needProfile();
  return (friends = await api<Friends>("GET", "/v1/friends"));
}

export async function friendAction(kind: "add" | "accept" | "remove", code: string): Promise<Friends> {
  needProfile();
  const c = encodeURIComponent(code.trim());
  friends =
    kind === "add"
      ? await api<Friends>("POST", "/v1/friends", { body: { code } })
      : kind === "accept"
        ? await api<Friends>("POST", `/v1/friends/${c}/accept`)
        : await api<Friends>("DELETE", `/v1/friends/${c}`);
  return friends;
}

/** `playlist`: one of my own playlists goes with it, `track` being its first track (what older apps show) */
export async function sendTrack(codes: string[], track: SocialTrack, playlist?: SharedPlaylist): Promise<number[]> {
  needProfile();
  return (await api<{ ids: number[] }>("POST", "/v1/send", { body: { to: codes, track, ...(playlist ? { playlist } : {}) } })).ids;
}

export async function chat(code: string, before?: number): Promise<Message[]> {
  needProfile();
  const r = await api<{ messages: Message[] }>("GET", `/v1/chat/${encodeURIComponent(code)}${before ? `?before=${before}` : ""}`);
  return r.messages;
}

export async function recent(): Promise<Message[]> {
  if (!joined()) return [];
  return (await api<{ messages: Message[] }>("GET", "/v1/recent")).messages;
}

export async function seen(code: string) {
  needProfile();
  await api("POST", `/v1/chat/${encodeURIComponent(code)}/seen`);
}

export async function setState(id: number, state: "heard" | "liked" | "queued" | "saved") {
  needProfile();
  await api("POST", `/v1/messages/${id}/state`, { body: { state } });
}

let lastNow = "";
export async function now(track: SocialTrack | null) {
  if (!joined() || !profile?.shareNow) return;
  const key = track ? String(track.id) : "";
  if (key === lastNow) return;
  lastNow = key;
  await api("PUT", "/v1/me/now", { body: { track } }).catch(() => undefined);
}

// ---- polling and pop-ups ------------------------------------------------------------------------------------------

let polling = false;

export async function poll() {
  if (!joined() || polling) return;
  polling = true;
  try {
    const s = loc();
    const first = s.v === -1;
    const u = await api<SocialUpdate>("GET", `/v1/updates?since=${s.since}&v=${s.v}`);
    if (u.friends) {
      friends = u.friends;
      s.v = u.friends.v;
    }
    if (u.messages.length) {
      s.since = Math.max(s.since, ...u.messages.map((m) => m.id));
      // the very first poll after joining or reinstalling only catches up, without pop-ups
      if (!first) void popups(u.messages);
    }
    for (const inv of u.invites ?? []) {
      if (shownInvites.has(`${inv.room}:${inv.at}`)) continue;
      shownInvites.add(`${inv.room}:${inv.at}`);
      if (!first) invitePopup(inv);
    }
    saveLocal();
    send(win(), "social:update", u);
  } catch (e) {
    if (!(e instanceof ScError) || e.code !== "offline") log("main", `social poll: ${e instanceof Error ? e.message : String(e)}`);
  } finally {
    polling = false;
  }
}

async function popups(messages: Message[]) {
  const w = win();
  if (!prefs().socialPopups || !Notification.isSupported() || (w?.isVisible() && w.isFocused())) return;
  const byFriend = new Map<string, Message[]>();
  for (const m of messages) if (m.from) byFriend.set(m.from, [...(byFriend.get(m.from) ?? []), m]);
  for (const [code, list] of byFriend) {
    const who = friends?.friends.find((f) => f.code === code)?.name || code;
    const first = list[0]!.track;
    let icon = appIcon();
    if (first.artworkUrl && /^https:\/\/[a-z0-9.-]+\.sndcdn\.com\//.test(first.artworkUrl)) {
      try {
        const r = await net.fetch(first.artworkUrl.replace(/-(large|t\d+x\d+)\./, "-t300x300."), { signal: AbortSignal.timeout(4000) });
        if (r.ok) icon = nativeImage.createFromBuffer(Buffer.from(await r.arrayBuffer()));
      } catch {
        /* the app icon then */
      }
    }
    const n = new Notification({
      title: list.length > 1 ? `${who} sent you ${list.length} tracks` : `${who} sent you a track`,
      body: `${first.title} — ${first.artist}`,
      icon,
      silent: false,
    });
    n.on("click", () => {
      showWindow(win());
      send(win(), "social:open", code);
    });
    n.show();
  }
}

/** invitations already announced (this run): each pops up once */
const shownInvites = new Set<string>();

function invitePopup(inv: RoomInvite) {
  const w = win();
  if (!prefs().socialPopups || !Notification.isSupported() || (w?.isVisible() && w.isFocused())) return;
  const n = new Notification({
    title: `${inv.name || inv.by} invites you to listen together`,
    body: inv.track ? `Now: ${inv.track.title} — ${inv.track.artist}` : "Open UniPlayer to join",
    icon: appIcon(),
  });
  n.on("click", () => {
    showWindow(win());
    send(win(), "social:open", inv.by);
  });
  n.show();
}

// ---- what uni player is playing --------------------------------------------------------------------------------------

/** A track played for a while: its id to the server, anonymously (no device secret goes with it). */
export async function listened(trackId: number) {
  if (!BASE || !prefs().shareListening) return;
  await api("POST", "/v1/listening", { body: { id: trackId }, auth: false }).catch(() => undefined);
}

export async function listening(): Promise<{ id: number; at: number; plays: number }[]> {
  if (!BASE) return [];
  return (await api<{ tracks: { id: number; at: number; plays: number }[] }>("GET", "/v1/listening", { auth: false })).tracks;
}

/** Polls a little sooner when something is expected (an invitation just sent, a room just left). */
export function pollSoon() {
  setTimeout(() => void poll(), 1500);
}

function startPolling() {
  if (timer || !joined()) return;
  timer = setInterval(() => void poll(), 20_000);
  void poll();
}

// ---- the anonymous count ------------------------------------------------------------------------------------------

/** Count me as a user (Settings); the start check on GitHub's machines (SC_NO_COUNT) is nobody */
const counted = () => !!BASE && prefs().countMe && !process.env.SC_NO_COUNT;

async function ping() {
  if (!counted()) return;
  const s = loc();
  const today = new Date().toISOString().slice(0, 10);
  if (s.pinged === today) return;
  try {
    await api("POST", "/v1/ping", { body: { install: s.install, version: app.getVersion() }, auth: false });
    s.pinged = today;
    saveLocal();
  } catch {
    /* tomorrow, or on the next start */
  }
}

// ---- the workshop -------------------------------------------------------------------------------------------------

function sniffPreviewMime(buf: Buffer): string {
  if (buf.length >= 8 && buf[0] === 0x89 && buf[1] === 0x50 && buf[2] === 0x4e && buf[3] === 0x47) return "image/png";
  if (buf.length >= 12 && buf.subarray(0, 4).toString("ascii") === "RIFF" && buf.subarray(8, 12).toString("ascii") === "WEBP") return "image/webp";
  return "image/jpeg";
}

async function fetchPreviewDataUrl(id: string, admin?: string): Promise<string> {
  try {
    const bytes = await api<ArrayBuffer>("GET", `/v1/themes/${encodeURIComponent(id)}/preview`, { admin, binary: true, timeout: 15_000 });
    const buf = Buffer.from(bytes);
    return `data:${sniffPreviewMime(buf)};base64,${buf.toString("base64")}`;
  } catch {
    return "";
  }
}

export async function wsList(sort: WsSort, page: number, q: string, mine: boolean): Promise<WsPage> {
  const qs = new URLSearchParams({ sort, page: String(page), q, ...(mine ? { mine: "1" } : {}) });
  const r = await api<WsPage>("GET", `/v1/themes?${qs}`);
  const themes = await Promise.all(r.themes.map(async (t) => ({ ...t, previewUrl: await fetchPreviewDataUrl(t.id) })));
  const localInstalled = loc().installedThemes?.length ?? 0;
  const installCount = r.installCount ?? localInstalled;
  return { ...r, themes, installCount };
}

export async function wsGet(id: string): Promise<WsThemeFull> {
  const t = await api<WsThemeFull>("GET", `/v1/themes/${encodeURIComponent(id)}`);
  const installed = Boolean(t.installed || loc().installedThemes?.includes(id));
  return { ...t, installed, previewUrl: await fetchPreviewDataUrl(t.id) };
}

function themeLook(l: Look): ThemeLook {
  return {
    design: l.design,
    bg: l.bg,
    bgBlur: l.bgBlur,
    bgDim: l.bgDim,
    bgReact: l.bgReact,
    panelOpacity: l.panelOpacity,
    panelBlur: l.panelBlur,
    accent: l.accent,
    surface: l.surface,
    steamWorkshopId: l.bg === "file" && l.bgSource === "steam" ? (l.steamWorkshopId ?? "") : "",
  };
}

/** The picture of the look a theme is shown with: taken while the page has stepped aside (the background shows). */
let preview: Buffer | null = null;
export async function wsCapture() {
  const w = win();
  if (!w) throw new ScError("unknown", "no window");
  const shot = await w.webContents.capturePage();
  preview = shot.resize({ width: Math.min(1200, shot.getSize().width) }).toJPEG(84);
}

/** Publish the current look: the theme, its background (optional), then the picture taken by wsCapture. */
export async function wsPublish(t: { name: string; description: string; withBackground: boolean; video?: Uint8Array }): Promise<string> {
  needProfile();
  const look = prefs().look;
  if (t.withBackground && look.bg === "file") {
    if (look.bgSource !== "steam" || !/^\d{5,15}$/.test(look.steamWorkshopId ?? "")) {
      throw new ScError("unknown", "Online Workshop themes only allow Steam Wallpaper Engine backgrounds");
    }
  }
  // a big video comes fitted to 25 MB by the page (2K, shortened to a smooth loop when needed)
  const bg = !t.withBackground || look.bg !== "file" ? null : t.video ? { data: Buffer.from(t.video), ext: "mp4" } : readBackground(look.bgFile);
  if (bg && bg.data.length > 25 * 1024 * 1024) throw new ScError("unknown", "The background is too big for the workshop (25 MB at most)");
  const picture = preview;
  if (!picture) throw new ScError("unknown", "no picture of the look");
  preview = null;
  const publishedLook: ThemeLook = {
    ...themeLook(look),
    ...(look.bg === "file" && !bg ? { bg: "liquid", steamWorkshopId: "" } : {}),
  };
  const { id } = await api<{ id: string }>("POST", "/v1/themes", { body: { name: t.name, description: t.description, look: publishedLook, css: "" } });
  if (bg) await api("PUT", `/v1/themes/${id}/background`, { raw: bg.data, timeout: 120_000 });
  await api("PUT", `/v1/themes/${id}/preview`, { raw: picture, timeout: 60_000 });
  return id;
}

const EXT: Record<string, string> = { "image/png": "png", "image/jpeg": "jpg", "image/gif": "gif", "image/webp": "webp", "video/mp4": "mp4", "video/webm": "webm" };

/** Download a theme and its background; the look to apply (the machine's own "lite" stays). */
export async function wsInstall(id: string): Promise<Look> {
  const t = await wsGet(id);
  const localList = (loc().installedThemes ??= []);
  if (joined()) {
    // Enforce server-side 2-download free cap before downloading the background.
    await api("POST", `/v1/themes/${encodeURIComponent(id)}/install`);
  } else if (!t.mine && !localList.includes(id)) {
    const sub = await subStatus();
    if (!sub.active && localList.length >= 2) {
      throw new ScError("unknown", "install_limit_reached");
    }
  }
  const current = prefs().look;
  let file: Pick<Look, "bgFile" | "bgFileType" | "bgSource" | "steamWorkshopId"> = {
    bgFile: current.bgFile,
    bgFileType: current.bgFileType,
    bgSource: current.bgSource ?? "",
    steamWorkshopId: current.steamWorkshopId ?? "",
  };
  let bg = t.look.bg;
  if (t.background && EXT[t.background]) {
    const bytes = await api<ArrayBuffer>("GET", `/v1/themes/${encodeURIComponent(id)}/background`, { binary: true, timeout: 180_000 });
    const saved = saveBackground(Buffer.from(bytes), EXT[t.background]!);
    file = { bgFile: saved.file, bgFileType: saved.type, bgSource: "workshop", steamWorkshopId: t.look.steamWorkshopId ?? "" };
  } else if (bg === "file") bg = "liquid";
  if (!t.mine && !localList.includes(id)) {
    localList.push(id);
    saveLocal();
  }
  // themes from the old night design come in as studio ones
  return { ...current, ...t.look, design: "studio", surface: t.look.surface ?? "", bg, ...file, lite: current.lite };
}

export async function wsLike(id: string) {
  needProfile();
  const r = await api<{ likes: number; liked: boolean }>("POST", `/v1/themes/${encodeURIComponent(id)}/like`);
  return { likes: r.likes, liked: r.liked };
}

export async function wsReport(id: string, reason: string) {
  needProfile();
  await api("POST", `/v1/themes/${encodeURIComponent(id)}/report`, { body: { reason } });
}

/** `moderator`: someone else's theme, deleted with the moderator's key (Settings → Friends) */
export async function wsDelete(id: string, moderator = false) {
  const key = moderator ? getSecret("moderatorToken") : null;
  if (moderator && !key) throw new ScError("unauthorized", "no moderator key on this computer");
  if (!key) needProfile();
  await api("DELETE", `/v1/themes/${encodeURIComponent(id)}`, key ? { admin: key } : {});
}

// ---- lyrics people made -------------------------------------------------------------------------------------------

/** The approved lyrics of a track (null: none). Quick: the words wait for it. */
export async function approvedLyrics(trackId: number): Promise<{ lrc: string; by: string } | null> {
  if (!BASE) return null;
  try {
    return await api<{ lrc: string; by: string }>("GET", `/v1/lyrics/${trackId}`, { auth: false, timeout: 4000 });
  } catch (e) {
    if (e instanceof ScError && e.code === "not_found") return null;
    throw e;
  }
}

export async function suggestLyrics(body: { track: number; title: string; artist: string; durationMs: number; lrc: string }): Promise<string> {
  needProfile();
  return (await api<{ status: string }>("POST", "/v1/lyrics", { body })).status;
}

export async function lyricsStatus(trackId: number): Promise<string> {
  if (!joined()) return "";
  return (await api<{ status: string }>("GET", `/v1/lyrics/mine?track=${trackId}`)).status;
}

function moderatorKey() {
  const key = getSecret("moderatorToken");
  if (!key) throw new ScError("unauthorized", "no moderator key on this computer");
  return key;
}

export async function reviewLyrics() {
  return (await api<{ lyrics: { id: number; track: number; title: string; artist: string; durationMs: number; lrc: string; created: number; by: string; byCode: string; replaces: boolean }[] }>("GET", "/v1/admin/lyrics", { admin: moderatorKey() })).lyrics;
}

/** Sends this computer's messenger secret along, so the history shows which moderator decided. */
export async function decideLyrics(id: number, approve: boolean) {
  const device = getSecret("socialSecret");
  await api("POST", `/v1/admin/lyrics/${id}/${approve ? "approve" : "reject"}`, { admin: moderatorKey(), headers: device ? { "x-sc-device": device } : {} });
}

type Decided = { id: number; track: number; title: string; artist: string; durationMs: number; lrc: string; created: number; by: string; byCode: string; status: "approved" | "rejected" | "replaced"; decided: number; moderator: string; moderatorCode: string; key: string };

export async function lyricsHistory() {
  return (await api<{ lyrics: Decided[] }>("GET", "/v1/admin/lyrics/history", { admin: moderatorKey() })).lyrics;
}

// ---- moderation ---------------------------------------------------------------------------------------------------

/**
 * Reported and hidden themes for the moderator, the most reported first. A hidden theme's preview is served to the
 * moderator only, so it comes along as a data: picture (the page's <img> can't send the key).
 */
export async function wsReports(): Promise<WsReported[]> {
  const key = moderatorKey();
  const { themes } = await api<{ themes: Omit<WsReported, "previewUrl">[] }>("GET", "/v1/admin/themes", { admin: key });
  return Promise.all(
    themes.map(async (t) => ({ ...t, previewUrl: await fetchPreviewDataUrl(t.id, key) })),
  );
}

/** Hides a reported theme, or keeps it: shown again with its reports cleared. */
export async function wsModerate(id: string, hide: boolean) {
  await api("POST", `/v1/admin/themes/${encodeURIComponent(id)}/${hide ? "hide" : "keep"}`, { admin: moderatorKey() });
}

const NO_ROLES: ModRoles = { lyrics: false, workshop: false };
const rolesText = (r: ModRoles) => [r.lyrics && "lyrics", r.workshop && "workshop"].filter(Boolean).join(",");
const rolesOf = (s: string): ModRoles => ({ lyrics: s.split(",").includes("lyrics"), workshop: s.split(",").includes("workshop") });

/**
 * What a key may do, asked of the server. A server before 2.4 has no /admin/me: there the one key there was may do
 * everything, if it opens the workshop's reports. A wrong key is "not found" (thrown).
 */
async function askRoles(key: string, timeout?: number): Promise<ModRoles> {
  try {
    return await api<ModRoles>("GET", "/v1/admin/me", { admin: key, timeout });
  } catch (e) {
    if (!(e instanceof ScError && e.code === "not_found")) throw e;
    await api("GET", "/v1/admin/themes", { admin: key, timeout });
    return { lyrics: true, workshop: true };
  }
}

let rolesChecked = false;

/**
 * What this computer's moderator key may do. Asked of the server once a run (the owner may have changed or taken
 * the key back); offline, what it could do last time.
 */
export async function modRoles(): Promise<ModRoles> {
  const key = getSecret("moderatorToken");
  if (!key) return NO_ROLES;
  const kept = getSecret("moderatorRoles");
  if (rolesChecked && kept !== null) return rolesOf(kept);
  try {
    const r = await askRoles(key, 5000);
    setSecret("moderatorRoles", rolesText(r));
    rolesChecked = true;
    return r;
  } catch (e) {
    if (e instanceof ScError && e.code === "not_found") {
      // the server doesn't take this key any more
      setSecret("moderatorRoles", "");
      rolesChecked = true;
      return NO_ROLES;
    }
    // a key kept before roles were: it could do everything
    return kept === null ? { lyrics: true, workshop: true } : rolesOf(kept);
  }
}

/** Keeps the moderator's key after the server accepts it (a wrong one is "not found"); null forgets it. */
export async function setModerator(key: string | null): Promise<ModRoles> {
  if (!key) {
    setSecret("moderatorToken", null);
    setSecret("moderatorRoles", null);
    return NO_ROLES;
  }
  const r = await askRoles(key);
  setSecret("moderatorToken", key);
  setSecret("moderatorRoles", rolesText(r));
  rolesChecked = true;
  return r;
}

// ---- subscriptions (Telegram Stars) ---------------------------------------------------------------------------------

const INACTIVE_SUB = (available: boolean): SubscriptionStatus => ({
  available,
  active: false,
  plan: null,
  maxDevices: 0,
  usedDevices: 0,
  expiresAt: null,
});

export async function subStatus(): Promise<SubscriptionStatus> {
  if (!BASE) return INACTIVE_SUB(false);
  if (!getSecret("subscriptionToken")) return INACTIVE_SUB(true);
  try {
    const r = await api<{ active: boolean; plan: SubscriptionPlan | null; maxDevices: number; usedDevices: number; expiresAt: number | null }>(
      "GET",
      "/v1/subscription/status",
    );
    return { available: true, ...r };
  } catch {
    return INACTIVE_SUB(true);
  }
}

export async function subActivate(token: string): Promise<SubscriptionStatus> {
  const trimmed = token.trim();
  if (!trimmed) throw new ScError("unauthorized", "empty token");
  const r = await api<{ active: boolean; plan: SubscriptionPlan; maxDevices: number; usedDevices: number; expiresAt: number }>(
    "POST",
    "/v1/subscription/activate",
    {
      headers: { "x-sub-token": trimmed, "x-sub-device": instanceTag() },
      body: { deviceName: hostname().slice(0, 40) },
    },
  );
  setSecret("subscriptionToken", trimmed);
  return { available: true, ...r };
}

export async function subDisconnect(): Promise<SubscriptionStatus> {
  if (BASE && getSecret("subscriptionToken")) {
    await api("POST", "/v1/subscription/deactivate").catch(() => undefined);
  }
  setSecret("subscriptionToken", null);
  return INACTIVE_SUB(!!BASE);
}

// ---- start --------------------------------------------------------------------------------------------------------

/** "Still on", every 5 minutes while the app runs (Count me as a user): how many people use uni player at once. */
function stillOn() {
  if (!counted()) return;
  void api("POST", "/v1/online", { body: { install: loc().install }, auth: false, timeout: 10_000 }).catch(() => undefined);
}

export function initSocial(getWindow: () => BrowserWindow | null) {
  win = getWindow;
  if (!BASE) return;
  startPolling();
  setTimeout(() => void ping(), 30_000);
  setInterval(() => void ping(), 6 * 60 * 60_000);
  setTimeout(stillOn, 20_000);
  setInterval(stillOn, 5 * 60_000);
}
