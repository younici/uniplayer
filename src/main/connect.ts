import { app, net, type BrowserWindow } from "electron";
import { isLocalTrack, type ConnectCommand, type ConnectDevice, type ConnectPlayback, type ConnectState, type Track } from "@shared/types";
import { ScError } from "./soundcloud";
import { serverBase } from "./social";
import { getSecret } from "./store/secrets";
import { log } from "./system/log";
import { send } from "./windows/main-window";

/**
 * Multi-device playback control (Spotify Connect–style): keeps an SSE stream open to `/v1/connect/events` while an
 * account session is present, sanitizes and forwards live hub state and remote commands to the renderer, and relays
 * state pushes, commands and transfers back to the server.
 */

const EMPTY_STATE: ConnectState = {
  connected: false,
  selfId: null,
  activeDevice: null,
  devices: [],
  playback: null,
  now: 0,
};

let win: () => BrowserWindow | null = () => null;
let state: ConnectState = { ...EMPTY_STATE };
let stream: AbortController | null = null;
/** Bumped on every connect, reconnect or disconnect so older loops stop cleanly. */
let gen = 0;
let running = false;
let activeToken: string | null = null;
/** Avoids retrying a token after 401/404/501 until reconnectConnect() is called or the session changes. */
let stoppedToken: string | null = null;
let checkTimer: ReturnType<typeof setInterval> | null = null;

const publish = () => send(win(), "connect:state", { ...state });

function resetState() {
  state = { ...EMPTY_STATE };
  publish();
}

function stopForSession(session: string) {
  stoppedToken = session;
  stopStream();
  resetState();
}

function stopStream() {
  gen++;
  running = false;
  activeToken = null;
  stream?.abort();
  stream = null;
}

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.resolve();
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      resolve();
    };
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

// ---- payload sanitization (untrusted server/peer payloads) ---------------------------------------------------------

const posInt = (v: unknown): number | null =>
  typeof v === "number" && Number.isSafeInteger(v) && v > 0 ? v : null;
const nonNegFinite = (v: unknown, fallback = 0): number =>
  typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : fallback;
const repeatMode = (v: unknown): "off" | "all" | "one" =>
  v === "all" || v === "one" ? v : "off";

function safeHttpsUrl(v: unknown, maxLen = 500): string {
  if (typeof v !== "string" || !v || v.length > maxLen) return "";
  try {
    return new URL(v).protocol === "https:" ? v : "";
  } catch {
    return "";
  }
}

function safeHttpsOrNull(v: unknown, maxLen = 500): string | null {
  return safeHttpsUrl(v, maxLen) || null;
}

function sanitizeTrack(v: unknown): Track | null {
  if (!v || typeof v !== "object") return null;
  const t = v as Record<string, unknown>;
  const tid = posInt(t.id);
  if (tid === null || isLocalTrack(tid)) return null;
  const u = t.user && typeof t.user === "object" ? (t.user as Record<string, unknown>) : {};
  const playability = t.playability === "preview" || t.playability === "blocked" || t.playability === "drm" ? t.playability : "ok";
  return {
    id: tid,
    title: typeof t.title === "string" ? t.title.slice(0, 300) : "",
    artist: typeof t.artist === "string" ? t.artist.slice(0, 300) : "",
    user: {
      id: typeof u.id === "number" && Number.isSafeInteger(u.id) && u.id >= 0 ? u.id : 0,
      username: typeof u.username === "string" ? u.username.slice(0, 200) : "",
      permalinkUrl: safeHttpsUrl(u.permalinkUrl),
    },
    durationMs: Math.round(nonNegFinite(t.durationMs)),
    artworkUrl: safeHttpsOrNull(t.artworkUrl),
    waveformUrl: safeHttpsOrNull(t.waveformUrl),
    permalinkUrl: safeHttpsUrl(t.permalinkUrl),
    playability,
  };
}

function sanitizeDevice(v: unknown): ConnectDevice | null {
  if (!v || typeof v !== "object") return null;
  const d = v as Record<string, unknown>;
  const did = posInt(d.id);
  if (did === null) return null;
  return {
    id: did,
    name: typeof d.name === "string" ? d.name.slice(0, 100) : "",
    platform: typeof d.platform === "string" ? d.platform.slice(0, 32) : "",
    online: d.online === true,
    lastSeen: nonNegFinite(d.lastSeen),
  };
}

function sanitizePlayback(v: unknown): ConnectPlayback | null {
  if (!v || typeof v !== "object") return null;
  const o = v as Record<string, unknown>;
  const track = sanitizeTrack(o.track);
  const queue = Array.isArray(o.queue)
    ? o.queue.slice(0, 50).map(sanitizeTrack).filter((t): t is Track => t !== null)
    : [];
  const rawIdx = typeof o.index === "number" && Number.isFinite(o.index) ? Math.floor(o.index) : -1;
  return {
    track,
    queue,
    index: Math.max(-1, Math.min(queue.length - 1, rawIdx)),
    position: nonNegFinite(o.position),
    playing: o.playing === true,
    volume: typeof o.volume === "number" && Number.isFinite(o.volume) ? Math.max(0, Math.min(1, o.volume)) : 0.8,
    muted: o.muted === true,
    shuffle: o.shuffle === true,
    repeat: repeatMode(o.repeat),
    at: nonNegFinite(o.at, Date.now()),
  };
}

function sanitizeState(v: unknown): ConnectState | null {
  if (!v || typeof v !== "object") return null;
  const o = v as Record<string, unknown>;
  const devices = Array.isArray(o.devices)
    ? o.devices.map(sanitizeDevice).filter((d): d is ConnectDevice => d !== null)
    : [];
  return {
    connected: true,
    selfId: posInt(o.selfId),
    activeDevice: posInt(o.activeDevice),
    devices,
    playback: sanitizePlayback(o.playback),
    now: nonNegFinite(o.now),
  };
}

function sanitizeCommand(v: unknown): ConnectCommand | null {
  if (!v || typeof v !== "object") return null;
  const o = v as Record<string, unknown>;
  switch (o.op) {
    case "play":
    case "pause":
    case "toggle":
    case "next":
    case "prev":
      return { op: o.op };
    case "seek":
      if (typeof o.position !== "number" || !Number.isFinite(o.position)) return null;
      return { op: "seek", position: Math.max(0, o.position) };
    case "volume":
      if (typeof o.volume !== "number" || !Number.isFinite(o.volume)) return null;
      return {
        op: "volume",
        volume: Math.max(0, Math.min(1, o.volume)),
        ...(o.muted !== undefined ? { muted: o.muted === true } : {}),
      };
    case "shuffle":
      return { op: "shuffle", shuffle: o.shuffle === true };
    case "repeat":
      return { op: "repeat", repeat: repeatMode(o.repeat) };
    case "playTrack": {
      const track = sanitizeTrack(o.track);
      if (!track) return null;
      const queue = Array.isArray(o.queue)
        ? o.queue.slice(0, 50).map(sanitizeTrack).filter((t): t is Track => t !== null)
        : undefined;
      const maxIdx = queue ? Math.max(0, queue.length - 1) : 0;
      const index =
        typeof o.index === "number" && Number.isFinite(o.index)
          ? Math.max(0, Math.min(maxIdx, Math.floor(o.index)))
          : undefined;
      return { op: "playTrack", track, ...(queue ? { queue } : {}), ...(index !== undefined ? { index } : {}) };
    }
    case "queueAdd": {
      const track = sanitizeTrack(o.track);
      if (!track) return null;
      return { op: "queueAdd", track, ...(o.next !== undefined ? { next: o.next === true } : {}) };
    }
    case "transfer": {
      const playback = sanitizePlayback(o.playback);
      if (!playback) return null;
      return { op: "transfer", playback, fromDevice: posInt(o.fromDevice) };
    }
    default:
      return null;
  }
}

// ---- SSE streaming -------------------------------------------------------------------------------------------------

function parseSseBlock(block: string): { event: string; data: string } | null {
  let event = "message";
  const dataLines: string[] = [];
  for (const rawLine of block.split("\n")) {
    if (!rawLine || rawLine.startsWith(":")) continue;
    const colon = rawLine.indexOf(":");
    const field = colon < 0 ? rawLine : rawLine.slice(0, colon);
    let value = colon < 0 ? "" : rawLine.slice(colon + 1);
    if (value.startsWith(" ")) value = value.slice(1);
    if (field === "event") event = value;
    else if (field === "data") dataLines.push(value);
  }
  if (!dataLines.length) return null;
  return { event, data: dataLines.join("\n") };
}

function dispatchSseBlock(block: string) {
  const parsed = parseSseBlock(block);
  if (!parsed) return;
  try {
    const payload = JSON.parse(parsed.data) as unknown;
    if (parsed.event === "state") {
      const next = sanitizeState(payload);
      if (next) {
        state = next;
        publish();
      }
    } else if (parsed.event === "command") {
      const cmd = sanitizeCommand(payload);
      if (cmd) send(win(), "connect:command", cmd);
    }
  } catch (err) {
    log("main", `connect event parse failed: ${err instanceof Error ? err.message : String(err)}`);
  }
}

function startStream(session: string) {
  const base = serverBase();
  if (!base) return;
  stopStream();
  const mine = ++gen;
  running = true;
  activeToken = session;

  void (async () => {
    let wait = 1000;
    while (mine === gen) {
      const currentSession = getSecret("accountSession");
      if (!currentSession || currentSession !== session) {
        if (mine === gen) {
          stopStream();
          resetState();
        }
        return;
      }

      const ctl = new AbortController();
      stream = ctl;
      try {
        const res = await net.fetch(`${base}/v1/connect/events`, {
          headers: {
            "user-agent": `uniplayer/${app.getVersion()}`,
            "x-account-session": currentSession,
            accept: "text/event-stream",
          },
          signal: ctl.signal,
        });
        if (res.status === 401 || res.status === 404 || res.status === 501) {
          if (mine === gen) {
            if (res.status !== 401) log("main", `connect events unavailable: HTTP ${res.status}`);
            stopForSession(currentSession);
          }
          return;
        }
        if (!res.ok || !res.body) throw new Error(`connect events: HTTP ${res.status}`);

        wait = 1000;
        const reader = res.body.getReader();
        const dec = new TextDecoder();
        let buf = "";
        for (;;) {
          const { done, value } = await reader.read();
          if (mine !== gen) break;
          if (value) {
            buf += dec.decode(value, { stream: true });
            // Keep a trailing '\r' untouched until the next chunk arrives so '\r\n' split across chunks isn't doubled.
            buf = buf.replace(/\r\n/g, "\n").replace(/\r(?!$)/g, "\n");
          }
          if (done) {
            buf += dec.decode();
            buf = buf.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
          }
          let cut: number;
          while ((cut = buf.indexOf("\n\n")) >= 0) {
            const block = buf.slice(0, cut);
            buf = buf.slice(cut + 2);
            dispatchSseBlock(block);
          }
          if (done) break;
        }
      } catch (err) {
        if (mine !== gen) return;
        if (!(err instanceof Error && err.name === "AbortError")) {
          log("main", `connect stream: ${err instanceof Error ? err.message : String(err)}`);
        }
      }

      if (mine !== gen) return;
      if (state.connected) {
        state = { ...state, connected: false };
        publish();
      }
      await sleep(wait, ctl.signal);
      wait = Math.min(30_000, wait * 2);
    }
  })();
}

async function request(method: "PUT" | "POST", path: string, body: unknown, opts: { silentIfSignedOut?: boolean } = {}): Promise<void> {
  const base = serverBase();
  const session = getSecret("accountSession");
  if (!base) {
    if (opts.silentIfSignedOut) return;
    throw new ScError("unavailable", "no server in this build");
  }
  if (!session) {
    if (opts.silentIfSignedOut) return;
    throw new ScError("unauthorized", "not signed in");
  }
  let res: Response;
  try {
    res = await net.fetch(`${base}${path}`, {
      method,
      headers: {
        "user-agent": `uniplayer/${app.getVersion()}`,
        "x-account-session": session,
        "content-type": "application/json",
      },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(10_000),
    });
  } catch {
    throw new ScError("offline", "UniPlayer's server didn't answer");
  }
  if (res.status === 401) {
    stopForSession(session);
    throw new ScError("unauthorized", "session ended");
  }
  if (!res.ok) {
    const text = await res.text().catch(() => "");
    let message = `HTTP ${res.status}`;
    if (text && res.headers.get("content-type")?.includes("json")) {
      try {
        message = (JSON.parse(text) as { error?: string }).error ?? message;
      } catch {
        /* keep HTTP status message */
      }
    }
    throw new ScError(res.status === 404 ? "not_found" : res.status === 429 ? "rate_limited" : "unknown", message);
  }
}

/** Current cached Connect hub state. */
export const connectState = (): ConnectState => ({ ...state });

/** Starts (or restarts) the Connect SSE stream using the current account session, or disconnects when signed out. */
export function reconnectConnect(): void {
  stoppedToken = null;
  const session = getSecret("accountSession");
  if (!session || !serverBase()) {
    disconnectConnect();
    return;
  }
  startStream(session);
}

/** Stops the Connect SSE stream and resets cached state to disconnected. */
export function disconnectConnect(): void {
  stoppedToken = null;
  stopStream();
  resetState();
}

/** Initializes Connect SSE and periodically watches for an account session appearing or disappearing. */
export function initConnect(getWindow: () => BrowserWindow | null): void {
  win = getWindow;
  if (checkTimer) clearInterval(checkTimer);
  const session = getSecret("accountSession");
  if (session && serverBase()) startStream(session);
  checkTimer = setInterval(() => {
    const current = getSecret("accountSession");
    if (current && serverBase()) {
      if (current !== stoppedToken && (!running || activeToken !== current)) {
        startStream(current);
      }
    } else if (running || state.connected || state.selfId !== null) {
      disconnectConnect();
    }
  }, 15_000);
  checkTimer.unref?.();
}

/** Reports this device's playback snapshot to the Connect hub; `claim` takes over as the active device. */
export async function pushConnectState(playback: ConnectPlayback, claim = false): Promise<void> {
  await request("PUT", "/v1/connect/state", { playback, claim: claim === true }, { silentIfSignedOut: true });
}

/** Sends a playback control command to the active device (or a specific `targetDevice`). */
export async function sendConnectCommand(command: ConnectCommand, targetDevice?: number): Promise<void> {
  const body = targetDevice !== undefined ? { command, targetDevice } : { command };
  await request("POST", "/v1/connect/command", body);
}

/** Transfers active playback to `targetDevice` (or to this device when omitted). */
export async function transferConnect(targetDevice?: number): Promise<void> {
  const body = targetDevice !== undefined ? { targetDevice } : {};
  await request("POST", "/v1/connect/transfer", body);
}
