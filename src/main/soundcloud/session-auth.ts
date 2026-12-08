import { BrowserWindow, shell } from "electron";
import { getSecret, setSecret } from "../store/secrets";
import { log } from "../system/log";
import { TOKEN } from "./browser-signin-url";
import { presentAsChrome, scSession } from "./session";

const OAUTH_POPUP_HOSTS = /(^|\.)(soundcloud\.com|apple\.com|facebook\.com|fbcdn\.net)$/i;

function isAllowedOAuthPopup(to: string): boolean {
  if (!to || to === "about:blank") return true;
  try {
    const u = new URL(to);
    return u.protocol === "https:" && OAUTH_POPUP_HOSTS.test(u.hostname);
  } catch {
    return false;
  }
}

function isGoogleOAuth(to: string): boolean {
  try {
    const u = new URL(to);
    return /^accounts\.google\.[a-z.]+$/i.test(u.hostname) || (/\.google\.[a-z.]+$/i.test(u.hostname) && u.pathname.startsWith("/o/oauth2"));
  } catch {
    return false;
  }
}

/**
 * The SoundCloud sign-in: its token, stored encrypted (safeStorage), comes from the browser sign-in (the window inside
 * the app was taken away in 2.1.4 — SoundCloud's bot protection kept turning it down). The app's session also keeps the
 * site's `oauth_token` cookie, for the check window and after a restart.
 */
export class SessionAuth {
  token(): string | null {
    return getSecret("sessionToken");
  }

  /** After a restart: the cookie may still be there even if the encrypted copy was lost. */
  async restore(): Promise<boolean> {
    if (this.token()) return true;
    const [cookie] = await scSession().cookies.get({ name: "oauth_token" });
    if (cookie?.value) setSecret("sessionToken", cookie.value);
    return !!cookie?.value;
  }

  /** A token from the browser sign-in (checked by the caller). */
  useToken(token: string) {
    setSecret("sessionToken", token);
  }

  private checkWindow: BrowserWindow | null = null;
  private signInPending: { win: BrowserWindow; done: Promise<string | null> } | null = null;

  /**
   * Opens SoundCloud's sign-in page in an app window and watches for the `oauth_token` cookie.
   * The instant a valid token appears, it saves it, closes the window, and resolves with the token;
   * resolves with `null` if the user closes the window before signing in.
   */
  async signInWindow(parent: BrowserWindow | null, onGoogleFallback?: () => void): Promise<string | null> {
    if (this.signInPending && !this.signInPending.win.isDestroyed()) {
      this.signInPending.win.show();
      this.signInPending.win.focus();
      return this.signInPending.done;
    }
    const ses = scSession();
    const prevToken = this.token();
    const win = new BrowserWindow({
      parent: parent ?? undefined,
      width: 520,
      height: 740,
      minWidth: 420,
      minHeight: 560,
      center: true,
      title: "SoundCloud",
      autoHideMenuBar: true,
      backgroundColor: "#09090b",
      webPreferences: { partition: "persist:soundcloud", sandbox: true, contextIsolation: true, nodeIntegration: false },
    });

    const done = new Promise<string | null>((resolve) => {
      let settled = false;
      const children = new Set<BrowserWindow>();
      const closeChildren = () => {
        for (const child of children) {
          if (!child.isDestroyed()) child.close();
        }
        children.clear();
      };
      const finish = (token: string | null) => {
        if (settled) return;
        settled = true;
        ses.cookies.removeListener("changed", onCookie);
        this.signInPending = null;
        closeChildren();
        resolve(token);
      };

      const onCookie = (_e: Electron.Event, c: Electron.Cookie, _cause: string, removed: boolean) => {
        if (c.name !== "oauth_token" || removed || !TOKEN.test(c.value)) return;
        if (prevToken && c.value === prevToken) return;
        this.useToken(c.value);
        log("main", "login: signed in through SoundCloud window");
        finish(c.value);
        if (!win.isDestroyed()) win.close();
      };

      const triggerGoogleFallback = () => {
        log("main", "login: Google OAuth redirected to system browser");
        finish(null);
        if (!win.isDestroyed()) win.close();
        onGoogleFallback?.();
      };

      ses.cookies.on("changed", onCookie);
      win.webContents.on("will-navigate", (e, to) => {
        if (!isGoogleOAuth(to)) return;
        e.preventDefault();
        triggerGoogleFallback();
      });
      win.webContents.setWindowOpenHandler(({ url: to }) => {
        if (isGoogleOAuth(to)) {
          triggerGoogleFallback();
          return { action: "deny" };
        }
        if (isAllowedOAuthPopup(to)) {
          return {
            action: "allow",
            overrideBrowserWindowOptions: {
              parent: win,
              width: 520,
              height: 680,
              center: true,
              autoHideMenuBar: true,
              backgroundColor: "#09090b",
              webPreferences: { partition: "persist:soundcloud", sandbox: true, contextIsolation: true, nodeIntegration: false },
            },
          };
        }
        if (/^https:\/\//i.test(to)) void shell.openExternal(to);
        return { action: "deny" };
      });
      win.webContents.on("did-create-window", (child) => {
        children.add(child);
        child.once("closed", () => children.delete(child));
        child.webContents.on("will-navigate", (e, to) => {
          if (!isGoogleOAuth(to)) return;
          e.preventDefault();
          triggerGoogleFallback();
        });
        void presentAsChrome(child.webContents);
      });

      win.on("closed", () => {
        closeChildren();
        if (settled) return;
        void ses.cookies
          .get({ name: "oauth_token" })
          .then(([cookie]) => {
            const val = cookie?.value ?? "";
            if (val && TOKEN.test(val) && (!prevToken || val !== prevToken)) {
              this.useToken(val);
              log("main", "login: signed in through SoundCloud window");
              finish(val);
              return;
            }
            finish(null);
          })
          .catch(() => finish(null));
      });
    });

    this.signInPending = { win, done };
    log("main", "login: SoundCloud window opened");
    void win.loadURL("about:blank").then(async () => {
      if (win.isDestroyed()) return;
      await presentAsChrome(win.webContents);
      if (!win.isDestroyed()) void win.loadURL("https://soundcloud.com/signin");
    });
    return done;
  }

  /**
   * SoundCloud's bot protection (DataDome) stopped an action: the page (a track's) opens on soundcloud.com in a window
   * of the app's own session, signed in with the user's session cookie, so the person can do the action on the site
   * itself and pass the site's own check (a captcha, if it shows one). The protection's cookie then sits in the
   * session and the app's next actions carry it. Resolves when the window is closed.
   */
  async check(url: string, parent: BrowserWindow | null): Promise<void> {
    if (this.checkWindow) {
      this.checkWindow.focus();
      return;
    }
    const ses = scSession();
    const token = this.token();
    // signed in through the browser: the app's session has no site cookie yet
    if (token) {
      const [cookie] = await ses.cookies.get({ name: "oauth_token" });
      if (cookie?.value !== token) {
        await ses.cookies.set({ url: "https://soundcloud.com", domain: ".soundcloud.com", path: "/", name: "oauth_token", value: token, secure: true, sameSite: "no_restriction", expirationDate: Date.now() / 1000 + 30 * 24 * 3600 });
      }
    }
    const win = new BrowserWindow({
      parent: parent ?? undefined,
      width: 1040,
      height: 800,
      minWidth: 760,
      minHeight: 600,
      center: true,
      title: "SoundCloud — check",
      autoHideMenuBar: true,
      backgroundColor: "#07050d",
      webPreferences: { partition: "persist:soundcloud", sandbox: true, contextIsolation: true, nodeIntegration: false },
    });
    this.checkWindow = win;
    log("main", "check: window opened");
    // what the site does with the sign-in cookie meanwhile (never its value): for the log
    const onCookie = (_e: Electron.Event, c: Electron.Cookie, cause: string, removed: boolean) => {
      if (c.name === "oauth_token") log("main", `check: the site ${removed ? `removed the sign-in cookie (${cause})` : "set the sign-in cookie"}${!removed && c.value === token ? " (the same token)" : ""}`);
    };
    ses.cookies.on("changed", onCookie);
    // links away from SoundCloud open in the real browser
    win.webContents.setWindowOpenHandler(({ url: to }) => {
      if (/^https:\/\//.test(to)) void shell.openExternal(to);
      return { action: "deny" };
    });
    await win.loadURL("about:blank");
    await presentAsChrome(win.webContents);
    void win.loadURL(url);
    await new Promise<void>((resolve) =>
      win.on("closed", () => {
        this.checkWindow = null;
        ses.cookies.removeListener("changed", onCookie);
        log("main", "check: window closed");
        resolve();
      }),
    );
    await this.adoptCookieToken();
  }

  /**
   * SoundCloud's own pages (the check window) may give the session a new token, after which the copy kept here is
   * refused (seen 2026-10-28: every request 401 right after a check). The cookie's token is taken when it differs.
   * True when it changed.
   */
  async adoptCookieToken(): Promise<boolean> {
    const [cookie] = await scSession().cookies.get({ name: "oauth_token" });
    const value = cookie?.value ?? "";
    if (!value || value === this.token()) return false;
    setSecret("sessionToken", value);
    log("main", "login: the site gave the session a new token — taken");
    return true;
  }

  /** The token was refused: drop our copy (the site data stays; signing in again replaces it). */
  forget() {
    setSecret("sessionToken", null);
  }

  /** Sign out: the token, cookies, site storage and cache of the SoundCloud session are all wiped. */
  async logout() {
    setSecret("sessionToken", null);
    const ses = scSession();
    await ses.clearStorageData();
    await ses.clearCache();
  }
}
