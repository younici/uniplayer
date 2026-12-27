import { create } from "zustand";
import type { AuthStatus } from "@shared/ipc";
import { tr as t } from "@/i18n";
import { call, on } from "@/lib/sky";
import { useUi } from "./ui";

interface AuthStore {
  status: AuthStatus | null;
  /** the browser sign-in: waiting for its link, or SoundCloud refused what came */
  browser: "idle" | "waiting" | "refused";
  inAppBusy: boolean;
  init(): Promise<void>;
  loginInApp(): Promise<AuthStatus>;
  loginWithToken(raw: string): Promise<AuthStatus>;
  pasteToken(): Promise<AuthStatus>;
  loginWithBrowser(): Promise<void>;
  cancelBrowser(): Promise<void>;
  logout(): Promise<void>;
}

/** SoundCloud ended the session (it refused the token twice): said once, instead of a quiet "Sign in" */
const said = (status: AuthStatus) => {
  if (status.ended) useUi.getState().showToast(t.sessionEnded);
  return status;
};

export const useAuth = create<AuthStore>((set) => {
  let needsRetry = false;
  let retryTimer: number | null = null;
  const clearRetryTimer = () => {
    if (retryTimer !== null) {
      window.clearTimeout(retryTimer);
      retryTimer = null;
    }
  };
  const applyAuth = (status: AuthStatus) => {
    needsRetry = false;
    clearRetryTimer();
    set((s) => ({ status, browser: status.mode === "session" ? "idle" : s.browser }));
    return status;
  };
  const refreshStatus = () =>
    call("auth:status")
      .then((status) => {
        needsRetry = false;
        clearRetryTimer();
        set({ status: said(status) });
      })
      .catch(() => undefined);
  return {
    status: null,
    browser: "idle",
    inAppBusy: false,
    init: async () => {
      on("auth:changed", applyAuth);
      on("auth:browserRefused", () => {
        set({ browser: "refused" });
        // seen on any screen, not only on the sign-in one
        useUi.getState().showToast(t.browserRefused);
      });
      // signed in, but SoundCloud didn't answer at the start (offline, the route to it restarting): the account is asked
      // for again every 15 s until it comes; the sign-in itself is kept, the page just showed no account meanwhile
      window.setInterval(() => {
        const st = useAuth.getState().status;
        if (!needsRetry && (st?.mode !== "session" || st.user)) return;
        void refreshStatus();
      }, 15_000);
      try {
        const status = await call("auth:status");
        needsRetry = false;
        clearRetryTimer();
        set({ status: said(status) });
      } catch {
        needsRetry = true;
        set({ status: { mode: "public", user: null } });
        clearRetryTimer();
        retryTimer = window.setTimeout(() => {
          retryTimer = null;
          if (needsRetry) void refreshStatus();
        }, 4_000);
      }
    },
    loginInApp: async () => {
      set({ inAppBusy: true });
      try {
        return applyAuth(await call("auth:window"));
      } finally {
        set({ inAppBusy: false });
      }
    },
    loginWithToken: async (raw: string) => applyAuth(await call("auth:token", raw)),
    pasteToken: async () => applyAuth(await call("auth:paste")),
    loginWithBrowser: async () => {
      await call("auth:browser");
      set({ browser: "waiting" });
    },
    cancelBrowser: async () => {
      await call("auth:browserCancel");
      set({ browser: "idle" });
    },
    logout: async () => {
      needsRetry = false;
      clearRetryTimer();
      set({ status: await call("auth:logout") });
    },
  };
});
