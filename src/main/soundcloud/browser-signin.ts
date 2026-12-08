import { randomBytes, timingSafeEqual } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import onestCyr400 from "@fontsource/onest/files/onest-cyrillic-400-normal.woff2?asset";
import onestCyr600 from "@fontsource/onest/files/onest-cyrillic-600-normal.woff2?asset";
import onestLat400 from "@fontsource/onest/files/onest-latin-400-normal.woff2?asset";
import onestLat600 from "@fontsource/onest/files/onest-latin-600-normal.woff2?asset";
import logoFile from "../../../assets/app-icon-small.svg?asset";
import { app, shell } from "electron";
import { lang, m } from "../i18n";
import { log } from "../system/log";
import { parseFlexibleToken, parseFriendFromArgs, parseNonceFromArgs, parseTokenFromArgs, PROTOCOL, TOKEN } from "./browser-signin-url";

export { parseFlexibleToken, PROTOCOL, TOKEN };

/** The CSRF nonce from a `uniplayer://signin?nonce=…&token=…` link among arguments, if present. */
export const nonceFromArgs = parseNonceFromArgs;

/** Whether `nonce` matches the active browser sign-in session's CSRF nonce. */
export function matchesActiveNonce(nonce: string | null): boolean {
  return !!nonce && safeNonceEqual(nonce, activeNonce);
}

/**
 * Sign-in through the user's own browser: a local `127.0.0.1` helper page with a bookmarklet and a console-copy
 * fallback. When the bookmarklet is clicked on `soundcloud.com`, it probes `/ping` on the loopback server and hands
 * `oauth_token` to `/callback`, or falls back to `uniplayer://signin?token=...` if the server is not running.
 *
 * A callback with a matching CSRF `nonce` while the app is waiting (15 minutes) signs in right away; a stale or
 * missing `nonce` (e.g. a bookmark saved from an earlier session) asks the user via an OS dialog first.
 */
const WAIT_MS = 15 * 60_000;
const GRACE_MS = 5_000;
const PORTS = [45821, 45822, 45823, 0] as const;
const PIXEL_GIF = Buffer.from("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7", "base64");

export type BrowserSignInResult = { ok: boolean; username?: string | null; error?: string };
type SignInHandler = (token: string, trusted: boolean) => Promise<BrowserSignInResult>;

let waitingUntil = 0;
let activeNonce = "";
let activeServer: Server | null = null;
let activePort = 0;
let expireTimer: ReturnType<typeof setTimeout> | null = null;
let graceTimer: ReturnType<typeof setTimeout> | null = null;
let completed: { username: string | null } | null = null;
let quitHooked = false;
let signInHandler: SignInHandler | null = null;

export function setBrowserSignInHandler(handler: SignInHandler) {
  signInHandler = handler;
}

const handlerArgs = (): [string, string[]] =>
  // in development the app runs as "electron <project folder>" (a test profile goes along: Windows starts the link
  // without SKY_PROFILE); a portable build is the outer .exe, not the unpacked copy in the temp folder that is gone
  // after it quits
  process.defaultApp
    ? [process.execPath, [app.getAppPath(), ...(process.env.SKY_PROFILE ? [`--sky-profile=${process.env.SKY_PROFILE.replace(/[^\w-]/g, "")}`] : [])]]
    : [process.env.PORTABLE_EXECUTABLE_FILE ?? process.execPath, []];

export function waitingForBrowser() {
  return Date.now() < waitingUntil;
}

/** uniplayer:// links open this app: a sign-in from the browser, a friend's link. Set at every start (installed). */
export function registerLinks() {
  if (process.platform === "darwin") {
    if (process.defaultApp) {
      app.setAsDefaultProtocolClient(PROTOCOL, process.execPath, [app.getAppPath()]);
    } else {
      app.setAsDefaultProtocolClient(PROTOCOL);
    }
  } else {
    const [exe, args] = handlerArgs();
    app.setAsDefaultProtocolClient(PROTOCOL, exe, args);
  }
}

/** The code from a friend link (`uniplayer://friend/SKY-XXXXX`) among a new instance's arguments, if there is one. */
export const friendFromArgs = parseFriendFromArgs;

/** The token from a `uniplayer://signin?token=…` link among a new instance's arguments, if there is one. */
export function tokenFromArgs(argv: string[]): string | null {
  return parseTokenFromArgs(argv, (msg) => log("main", msg));
}

function safeNonceEqual(a: string, b: string): boolean {
  if (!a || !b) return false;
  const bufA = Buffer.from(a);
  const bufB = Buffer.from(b);
  if (bufA.length !== bufB.length) return false;
  return timingSafeEqual(bufA, bufB);
}

function closeServer() {
  if (expireTimer) {
    clearTimeout(expireTimer);
    expireTimer = null;
  }
  if (graceTimer) {
    clearTimeout(graceTimer);
    graceTimer = null;
  }
  const srv = activeServer;
  activeServer = null;
  activePort = 0;
  activeNonce = "";
  completed = null;
  if (srv) {
    try {
      srv.close();
    } catch {
      /* already closed */
    }
  }
}

function finishWithGrace(username: string | null) {
  waitingUntil = 0;
  completed = { username };
  if (expireTimer) {
    clearTimeout(expireTimer);
    expireTimer = null;
  }
  if (graceTimer) clearTimeout(graceTimer);
  graceTimer = setTimeout(closeServer, GRACE_MS);
  graceTimer.unref();
}

export async function startBrowserSignIn(): Promise<void> {
  registerLinks();
  closeServer();
  activeNonce = randomBytes(16).toString("base64url");
  waitingUntil = Date.now() + WAIT_MS;

  if (!quitHooked) {
    quitHooked = true;
    app.once("will-quit", stopBrowserSignIn);
  }

  const srv = createServer((req, res) => {
    void handleRequest(req, res).catch((err) => {
      log("main", `login: browser sign-in handler error: ${err instanceof Error ? err.message : String(err)}`);
      if (!res.headersSent) {
        res.writeHead(500, { "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" });
        res.end("Internal error");
      } else {
        res.end();
      }
    });
  });
  const port = await listenLoopback(srv);
  activeServer = srv;
  activePort = port;
  expireTimer = setTimeout(stopBrowserSignIn, WAIT_MS);
  expireTimer.unref();

  log("main", `login: browser sign-in server listening on 127.0.0.1:${port}`);
  void shell.openExternal(`http://127.0.0.1:${port}/start/${activeNonce}`);
}

/** Signed in: the wait is over, close the loopback server. */
export function finishBrowserSignIn() {
  waitingUntil = 0;
  closeServer();
}

export function stopBrowserSignIn() {
  waitingUntil = 0;
  closeServer();
}

function listenLoopback(srv: Server): Promise<number> {
  return new Promise((resolve, reject) => {
    let idx = 0;
    const tryNext = () => {
      const port = PORTS[idx++];
      if (port === undefined) {
        reject(new Error("Could not bind loopback sign-in server"));
        return;
      }
      const onError = () => {
        srv.removeListener("listening", onListening);
        tryNext();
      };
      const onListening = () => {
        srv.removeListener("error", onError);
        const addr = srv.address();
        resolve(typeof addr === "object" && addr ? addr.port : port);
      };
      srv.once("error", onError);
      srv.once("listening", onListening);
      srv.listen(port, "127.0.0.1");
    };
    tryNext();
  });
}

function sendHtml(res: ServerResponse, status: number, html: string) {
  res.writeHead(status, {
    "Content-Type": "text/html; charset=utf-8",
    "Cache-Control": "no-store",
    "Referrer-Policy": "no-referrer",
  });
  res.end(html);
}

async function handleRequest(req: IncomingMessage, res: ServerResponse) {
  const host = req.headers.host ?? "";
  if (!/^127\.0\.0\.1:\d+$/.test(host)) {
    res.writeHead(403, { "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" });
    res.end("Forbidden");
    return;
  }
  const rawUrl = req.url ?? "/";
  let url: URL;
  try {
    url = new URL(rawUrl, `http://127.0.0.1:${activePort || 45821}`);
  } catch {
    res.writeHead(400, { "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" });
    res.end("Bad request");
    return;
  }

  if (url.pathname === "/favicon.ico") {
    res.writeHead(204, { "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" });
    res.end();
    return;
  }

  if (req.method === "GET" && url.pathname === "/ping") {
    res.writeHead(200, {
      "Content-Type": "image/gif",
      "Cache-Control": "no-store",
      "Referrer-Policy": "no-referrer",
    });
    res.end(PIXEL_GIF);
    return;
  }

  if (req.method === "GET" && url.pathname.startsWith("/status/")) {
    const reqNonce = url.pathname.slice("/status/".length);
    if (!safeNonceEqual(reqNonce, activeNonce)) {
      res.writeHead(404, { "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" });
      res.end("Not found");
      return;
    }
    res.writeHead(200, {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "no-store",
      "Referrer-Policy": "no-referrer",
    });
    res.end(JSON.stringify({ done: !!completed, username: completed?.username ?? null }));
    return;
  }

  if (req.method === "GET" && url.pathname.startsWith("/start/")) {
    const reqNonce = url.pathname.slice("/start/".length);
    if (!safeNonceEqual(reqNonce, activeNonce)) {
      res.writeHead(404, { "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" });
      res.end("Not found");
      return;
    }
    sendHtml(res, 200, helperPage(activePort, activeNonce));
    return;
  }

  if (req.method === "GET" && url.pathname === "/callback") {
    const reqNonce = url.searchParams.get("nonce") ?? "";
    const rawToken = url.searchParams.get("token") ?? "";
    const token = parseFlexibleToken(rawToken);
    if (!token) {
      sendHtml(res, 400, resultPage(false, m().signInFailed));
      return;
    }
    const trusted = waitingForBrowser() && safeNonceEqual(reqNonce, activeNonce);
    if (!signInHandler) {
      sendHtml(res, 500, resultPage(false, m().signInFailed));
      return;
    }
    const result = await signInHandler(token, trusted);
    if (result.ok) {
      finishWithGrace(result.username ?? null);
      sendHtml(res, 200, resultPage(true, m().signInDone(result.username ?? null)));
    } else {
      sendHtml(res, 200, resultPage(false, result.error ?? m().signInFailed));
    }
    return;
  }

  res.writeHead(404, { "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" });
  res.end("Not found");
}

// ---- Studio dark-glass helper & callback pages -----------------------------------------------------------------------

const FONT = `"sc-onest", "Onest", "Segoe UI", system-ui, sans-serif`;
const LATIN = "U+0000-00FF,U+0131,U+0152-0153,U+02BB-02BC,U+02C6,U+02DA,U+02DC,U+2000-206F,U+20AC,U+2122,U+2191,U+2193,U+2212,U+2215,U+FEFF,U+FFFD";
const CYRILLIC = "U+0301,U+0400-045F,U+0490-0491,U+04B0-04B1,U+2116";
type Font = { weight: string; range: string; b64: string };
let fonts: Font[] | null = null;

const onest = (): Font[] =>
  (fonts ??= [
    [onestLat400, "400", LATIN],
    [onestLat600, "600", LATIN],
    [onestCyr400, "400", CYRILLIC],
    [onestCyr600, "600", CYRILLIC],
  ].flatMap(([file, weight, range]) => {
    try {
      return [{ weight: weight!, range: range!, b64: readFileSync(file!).toString("base64") }];
    } catch {
      return [];
    }
  }));

let logoSvg: string | null = null;
const logo = (): string => {
  try {
    logoSvg ??= readFileSync(logoFile, "utf8").replace(/<!--[\s\S]*?-->/g, "").replace(/\s*\n\s*/g, "");
  } catch {
    logoSvg = "";
  }
  return logoSvg;
};

function escapeHtml(s: string): string {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");
}

function pageShell(pageLang: string, title: string, body: string): string {
  return `<!doctype html>
<html lang="${pageLang}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>${escapeHtml(title)}</title>
<style>
${onest()
  .map((f) => `  @font-face { font-family: "sc-onest"; font-weight: ${f.weight}; unicode-range: ${f.range}; src: url(data:font/woff2;base64,${f.b64}) format("woff2"); }`)
  .join("\n")}
  :root { color-scheme: dark; }
  * { box-sizing: border-box; }
  body {
    margin: 0; min-height: 100vh; display: grid; place-items: center; padding: 40px 16px;
    color: #ececef; font: 500 15px/1.55 ${FONT}; letter-spacing: -0.003em;
    background:
      radial-gradient(900px 600px at 18% 0%, rgba(178, 160, 230, 0.16), transparent 65%),
      radial-gradient(700px 500px at 100% 100%, rgba(110, 90, 190, 0.12), transparent 60%),
      #050506;
  }
  main { width: 100%; max-width: 620px; }
  .bar-hint { position: fixed; top: 10px; left: 22px; display: inline-flex; align-items: center; gap: 6px; padding: 5px 11px; border-radius: 999px; background: rgba(178, 160, 230, 0.12); border: 1px solid rgba(178, 160, 230, 0.25); color: rgb(206, 194, 244); font-size: 12px; pointer-events: none; }
  .brand { display: flex; align-items: center; gap: 9px; margin: 0 0 14px 4px; font-weight: 600; font-size: 13px; }
  .brand svg { width: 22px; height: 22px; border-radius: 5px; }
  .card { padding: 28px 28px 22px; border-radius: 10px; background: rgba(14, 14, 17, 0.72); border: 1px solid rgba(255, 255, 255, 0.075); backdrop-filter: blur(30px); box-shadow: 0 24px 70px rgba(0, 0, 0, 0.45); }
  h1 { font-size: 24px; font-weight: 600; letter-spacing: -0.02em; line-height: 1.2; margin: 0 0 8px; }
  .lead { color: #9b9ba4; margin: 0 0 22px; }
  ol { list-style: none; padding: 0; margin: 0; counter-reset: step; }
  li { position: relative; padding: 0 0 22px 44px; counter-increment: step; transition: opacity 0.2s; }
  li::before {
    content: counter(step); position: absolute; left: 0; top: -1px; width: 28px; height: 28px; border-radius: 50%;
    display: grid; place-items: center; font-size: 13px; font-weight: 600; color: rgb(178, 160, 230);
    background: rgba(178, 160, 230, 0.1); box-shadow: inset 0 0 0 1px rgba(178, 160, 230, 0.35); transition: all 0.2s;
  }
  li:not(:last-child)::after { content: ""; position: absolute; left: 14px; top: 34px; bottom: 6px; width: 1px; background: rgba(255, 255, 255, 0.08); }
  li.done { opacity: 0.65; }
  li.done::before { content: "✓"; color: #b7f4c9; background: rgba(183, 244, 201, 0.14); box-shadow: inset 0 0 0 1px rgba(183, 244, 201, 0.4); }
  li.active::before { color: #0b0b0d; background: rgb(178, 160, 230); box-shadow: 0 0 16px rgba(178, 160, 230, 0.45); }
  b { font-weight: 600; }
  .muted { color: #9b9ba4; font-size: 13px; }
  a { color: rgb(178, 160, 230); text-decoration: none; }
  a:hover { text-decoration: underline; }
  .btn, .bookmark {
    display: inline-flex; align-items: center; gap: 8px; margin: 10px 0 4px; padding: 9px 16px; border-radius: 7px; border: 0;
    background: #ececef; color: #0b0b0d; font: 600 13.5px/1.2 ${FONT}; cursor: pointer; text-decoration: none; transition: background 0.15s;
  }
  .btn:hover, .bookmark:hover { background: #fff; text-decoration: none; }
  .bookmark { border-radius: 999px; padding: 9px 18px; cursor: grab; box-shadow: 0 0 0 1px rgba(255, 255, 255, 0.15), 0 8px 20px rgba(0, 0, 0, 0.35); }
  kbd { display: inline-block; padding: 0 6px; border-radius: 5px; background: rgba(255, 255, 255, 0.06); box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.12); font: 500 12px/1.6 ${FONT}; color: #ececef; }
  details { margin: 8px 0 0; padding: 12px 14px; border-radius: 8px; background: rgba(255, 255, 255, 0.03); border: 1px solid rgba(255, 255, 255, 0.075); }
  summary { cursor: pointer; font-size: 13px; font-weight: 600; color: #cfc9e6; }
  pre { margin: 10px 0 8px; padding: 10px 12px; border-radius: 6px; background: rgba(0, 0, 0, 0.35); border: 1px solid rgba(255, 255, 255, 0.08); font: 400 12px/1.45 ui-monospace, Consolas, monospace; overflow-x: auto; color: #ececef; }
  .foot { margin: 16px 0 0; padding-top: 16px; border-top: 1px solid rgba(255, 255, 255, 0.075); }
  .ok { color: #b7f4c9; }
  .err { color: #f6b3b3; }
</style></head>
<body><main>
  <div class="brand">${logo()}UniPlayer</div>
  <div class="card" id="card">${body}</div>
</main></body></html>`;
}

function helperPage(port: number, nonce: string): string {
  const l = lang();
  const modKey = process.platform === "darwin" ? "Cmd" : "Ctrl";
  const t = {
    en: {
      title: "UniPlayer — sign in with your browser",
      barHint: "↑ Bookmarks bar",
      h1: "Sign in with your browser",
      lead: "It takes a minute, and next time it's one click.",
      dragNotice: "Drag it up to the bookmarks bar instead of clicking.",
      step1a: "<b>Drag this pill to your bookmarks bar</b> (don't click it here):",
      step1b: `No bookmarks bar? Press <kbd>${modKey}</kbd>+<kbd>Shift</kbd>+<kbd>B</kbd>.`,
      step2a: "<b>Open SoundCloud</b> and sign in as usual:",
      step2Btn: "Open soundcloud.com/signin",
      step2b: 'Already signed in? Just open <a href="https://soundcloud.com/" target="_blank" rel="noopener noreferrer">soundcloud.com</a>.',
      step3: "<b>On soundcloud.com, click the “UniPlayer” bookmark.</b> It sends your sign-in straight back to UniPlayer on this computer.",
      noBarTitle: "Without bookmarks bar",
      noBarHint: `On soundcloud.com, open DevTools Console (<kbd>${modKey}</kbd>+<kbd>Shift</kbd>+<kbd>J</kbd>), paste this command to copy your token, then click <b>Paste token</b> in UniPlayer:`,
      copyCmd: "Copy command",
      copiedCmd: "Copied",
      doneNamed: "Signed in as @{user} — you can close this tab.",
      donePlain: "Signed in — you can close this tab.",
      footer: "The bookmark only passes your SoundCloud sign-in to UniPlayer on this computer; it sends nothing anywhere else. Treat it like a password: don't share screenshots of the address it opens.",
    },
    ru: {
      title: "UniPlayer — вход через браузер",
      barHint: "↑ Панель закладок",
      h1: "Вход через браузер",
      lead: "Это займёт минуту, а в следующий раз — в один клик.",
      dragNotice: "Перетащите на панель закладок, а не нажимайте здесь.",
      step1a: "<b>Перетащите эту кнопку на панель закладок</b> (не нажимайте здесь):",
      step1b: `Нет панели закладок? Нажмите <kbd>${modKey}</kbd>+<kbd>Shift</kbd>+<kbd>B</kbd>.`,
      step2a: "<b>Откройте SoundCloud</b> и войдите как обычно:",
      step2Btn: "Открыть soundcloud.com/signin",
      step2b: 'Уже вошли? Просто откройте <a href="https://soundcloud.com/" target="_blank" rel="noopener noreferrer">soundcloud.com</a>.',
      step3: "<b>На soundcloud.com нажмите закладку «UniPlayer».</b> Она сразу передаст вход в UniPlayer на этом компьютере.",
      noBarTitle: "Без панели закладок",
      noBarHint: `На soundcloud.com откройте консоль разработчика (<kbd>${modKey}</kbd>+<kbd>Shift</kbd>+<kbd>J</kbd>), вставьте эту команду, чтобы скопировать токен, затем нажмите <b>Вставить токен</b> в UniPlayer:`,
      copyCmd: "Скопировать команду",
      copiedCmd: "Скопировано",
      doneNamed: "Вы вошли как @{user} — эту вкладку можно закрыть.",
      donePlain: "Вы вошли — эту вкладку можно закрыть.",
      footer: "Закладка лишь передаёт ваш вход SoundCloud в UniPlayer на этом компьютере; она никуда ничего не отправляет. Относитесь к ней как к паролю: не делитесь снимками экрана адреса, который она открывает.",
    },
    uk: {
      title: "UniPlayer — вхід через браузер",
      barHint: "↑ Панель закладок",
      h1: "Вхід через браузер",
      lead: "Це займе хвилину, а наступного разу — в один клік.",
      dragNotice: "Перетягніть на панель закладок, а не натискайте тут.",
      step1a: "<b>Перетягніть цю кнопку на панель закладок</b> (не натискайте тут):",
      step1b: `Немає панелі закладок? Натисніть <kbd>${modKey}</kbd>+<kbd>Shift</kbd>+<kbd>B</kbd>.`,
      step2a: "<b>Відкрийте SoundCloud</b> і увійдіть як зазвичай:",
      step2Btn: "Відкрити soundcloud.com/signin",
      step2b: 'Уже ввійшли? Просто відкрийте <a href="https://soundcloud.com/" target="_blank" rel="noopener noreferrer">soundcloud.com</a>.',
      step3: "<b>На soundcloud.com натисніть закладку «UniPlayer».</b> Вона одразу передасть вхід до UniPlayer на цьому комп'ютері.",
      noBarTitle: "Без панелі закладок",
      noBarHint: `На soundcloud.com відкрийте консоль розробника (<kbd>${modKey}</kbd>+<kbd>Shift</kbd>+<kbd>J</kbd>), вставте цю команду, щоб скопіювати токен, а потім натисніть <b>Вставити токен</b> у UniPlayer:`,
      copyCmd: "Скопіювати команду",
      copiedCmd: "Скопійовано",
      doneNamed: "Ви ввійшли як @{user} — цю вкладку можна закрити.",
      donePlain: "Ви ввійшли — цю вкладку можна закрити.",
      footer: "Закладка лише передає ваш вхід SoundCloud до UniPlayer на цьому комп'ютері; вона нікуди нічого не надсилає. Ставтеся до неї як до пароля: не діліться знімками екрана адреси, яку вона відкриває.",
    },
  }[l];

  const callbackBase = `http://127.0.0.1:${port}/callback?nonce=${encodeURIComponent(nonce)}&token=`;
  const deepLinkBase = `${PROTOCOL}://signin?nonce=${encodeURIComponent(nonce)}&token=`;
  const bookmarklet = `(()=>{if(!/(^|\\.)soundcloud\\.com$/.test(location.hostname)){location.href="https://soundcloud.com/signin";return}const m=document.cookie.match(/(?:^|;\\s*)oauth_token=([^;]+)/);if(!m){location.href="https://soundcloud.com/signin";return}const t=encodeURIComponent(m[1]),i=new Image();let d=0;const f=()=>{if(d)return;d=1;location.href="${deepLinkBase}"+t};const k=setTimeout(f,400);i.onload=()=>{if(d)return;d=1;clearTimeout(k);location.href="${callbackBase}"+t};i.onerror=()=>{clearTimeout(k);f()};i.src="http://127.0.0.1:${port}/ping?_="+Date.now()})()`;
  const href = `javascript:${encodeURIComponent(bookmarklet)}`;
  const consoleCmd = `copy((document.cookie.match(/(?:^|;\\s*)oauth_token=([^;]+)/)||[])[1]||"")`;

  const body = `
  <div class="bar-hint">${t.barHint}</div>
  <h1>${t.h1}</h1>
  <p class="lead">${t.lead}</p>
  <ol>
    <li id="step1" class="active">${t.step1a}<br>
      <a class="bookmark" id="bm" href="${href}" onclick="alert('${t.dragNotice}');return false">UniPlayer</a><br>
      <span class="muted">${t.step1b}</span></li>
    <li id="step2">${t.step2a}<br>
      <a class="btn" href="https://soundcloud.com/signin" target="_blank" rel="noopener noreferrer">${t.step2Btn}</a><br>
      <span class="muted">${t.step2b}</span></li>
    <li id="step3">${t.step3}</li>
  </ol>
  <details>
    <summary>${t.noBarTitle}</summary>
    <p class="muted">${t.noBarHint}</p>
    <pre id="cmd">${escapeHtml(consoleCmd)}</pre>
    <button type="button" class="btn" id="copyBtn" onclick="navigator.clipboard.writeText(document.getElementById('cmd').textContent).then(()=>{this.textContent='${t.copiedCmd}'})">${t.copyCmd}</button>
  </details>
  <p class="muted foot">${t.footer}</p>
  <script>
    const bm = document.getElementById("bm");
    bm.addEventListener("dragend", () => {
      document.getElementById("step1").className = "done";
      document.getElementById("step2").className = "active";
    });
    const poll = setInterval(async () => {
      try {
        const res = await fetch("/status/${encodeURIComponent(nonce)}", { cache: "no-store" });
        if (!res.ok) return;
        const data = await res.json();
        if (!data.done) return;
        clearInterval(poll);
        const msg = data.username ? ${JSON.stringify(t.doneNamed)}.replace("{user}", data.username) : ${JSON.stringify(t.donePlain)};
        const h1 = document.createElement("h1");
        h1.className = "ok";
        h1.textContent = msg;
        document.getElementById("card").replaceChildren(h1);
      } catch {}
    }, 1200);
  </script>`;

  return pageShell(l, t.title, body);
}

function resultPage(ok: boolean, message: string): string {
  const l = lang();
  const title = ok ? "UniPlayer" : m().signIn;
  const closeScript = ok ? `<script>setTimeout(()=>{try{window.close()}catch{}},1500)</script>` : "";
  const body = `
  <h1 class="${ok ? "ok" : "err"}">${escapeHtml(message)}</h1>${closeScript}`;
  return pageShell(l, title, body);
}
