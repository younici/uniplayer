import { useEffect, useState, type FormEvent } from "react";
import { isAndroid } from "@shared/platform";
import { errorText, useT } from "@/i18n";
import { looksLikeLink, openLink } from "@/lib/links";
import { errorCode } from "@/lib/sky";
import { useAuth } from "@/state/auth";
import { useNav } from "@/state/nav";
import { setViewValue } from "@/state/viewState";

/** Not signed in: SoundCloud sign-in, browser fallback, and collapsible options for token paste or public links. */
export default function Login() {
  const t = useT();
  const android = window.sky?.platform === "android" || isAndroid();
  const { status, browser, inAppBusy, loginInApp, loginWithToken, pasteToken, loginWithBrowser, cancelBrowser } = useAuth();
  const onSignIn = useNav((s) => s.route.name === "signin");
  // the sign-in page of its own (Sidebar, Settings): once signed in, on to the account's likes
  useEffect(() => {
    if (onSignIn && status?.mode === "session") useNav.getState().open("likes", { name: "likes" });
  }, [onSignIn, status?.mode]);
  const [link, setLink] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const authError = (err: unknown) => {
    const code = errorCode(err);
    setError(code === "unauthorized" ? t.loginPasteInvalid : errorText(t, code));
  };

  const handleInApp = async () => {
    setError(null);
    try {
      await loginInApp();
    } catch (err) {
      setError(errorText(t, errorCode(err)));
    }
  };

  const handleBrowser = async () => {
    setError(null);
    try {
      await loginWithBrowser();
    } catch (err) {
      setError(errorText(t, errorCode(err)));
    }
  };

  const handlePaste = async () => {
    setBusy(true);
    setError(null);
    try {
      const next = await pasteToken();
      if (next.mode !== "session") setError(t.loginPasteInvalid);
    } catch (err) {
      authError(err);
    } finally {
      setBusy(false);
    }
  };

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const raw = link.trim();
    if (!raw) return;
    setBusy(true);
    setError(null);
    try {
      if (looksLikeLink(raw)) {
        await openLink(raw, { saveUser: true });
      } else {
        const next = await loginWithToken(raw);
        if (next.mode !== "session") setError(t.loginPasteInvalid);
      }
    } catch (err) {
      if (looksLikeLink(raw)) setError(errorText(t, errorCode(err)));
      else authError(err);
    } finally {
      setBusy(false);
    }
  };

  const openAccountSettings = () => {
    setViewValue(JSON.stringify({ name: "settings" }), "settings:tab", "account");
    useNav.getState().open("settings", { name: "settings" });
  };

  return (
    <div className="flex h-full items-center justify-center overflow-y-auto px-6 py-8">
      <div className="s-glass flex w-full max-w-md flex-col items-center rounded-2xl border border-white/10 p-7 text-center shadow-2xl">
        <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-text">{t.loginTitle}</h1>
        <p className="mt-2 text-sm leading-relaxed text-muted">{t.loginHint}</p>

        <div className="mt-6 flex w-full flex-col items-center gap-2">
          <button
            type="button"
            disabled={inAppBusy || busy}
            onClick={() => void handleInApp()}
            className="w-full rounded-xl bg-[var(--accent)] px-5 py-2.5 text-sm font-semibold text-[var(--on-accent)] transition-opacity hover:opacity-90 disabled:opacity-60"
          >
            {inAppBusy ? t.loginInAppBusy : t.loginInApp}
          </button>
          <p className="text-xs leading-relaxed text-muted">{android ? t.loginInAppHintAndroid : t.loginInAppHint}</p>
        </div>

        {!android && (
          <button
            type="button"
            disabled={inAppBusy || busy}
            onClick={() => void handleBrowser()}
            className="mt-3 w-full rounded-xl border border-white/10 bg-white/[0.05] px-3.5 py-2 text-sm font-medium text-text transition-colors hover:bg-white/[0.09] disabled:opacity-60"
          >
            {t.loginWithBrowser}
          </button>
        )}

        {!android && browser !== "idle" && (
          <div role="status" className="mt-4 w-full rounded-xl border border-white/10 bg-white/[0.04] p-3.5 text-center text-sm leading-relaxed text-text">
            <p>{browser === "refused" ? t.browserRefused : t.browserWaiting}</p>
            <div className="mt-3 flex justify-center gap-2">
              <button
                type="button"
                onClick={() => void handleBrowser()}
                className="rounded-lg border border-white/10 bg-white/[0.06] px-3 py-1.5 text-xs font-medium text-text transition-colors hover:bg-white/[0.12]"
              >
                {t.browserAgain}
              </button>
              <button
                type="button"
                onClick={() => void cancelBrowser()}
                className="rounded-lg border border-white/10 bg-white/[0.06] px-3 py-1.5 text-xs font-medium text-muted transition-colors hover:bg-white/[0.12] hover:text-text"
              >
                {t.cancel}
              </button>
            </div>
          </div>
        )}

        {error && (
          <p role="alert" className="mt-3 text-center text-xs text-[var(--blood)]">
            {error}
          </p>
        )}

        <details className="mt-5 w-full rounded-xl border border-white/10 bg-white/[0.03] px-3.5 py-2.5 text-left">
          <summary className="cursor-pointer text-xs font-medium text-muted hover:text-text">{t.moreSignInOptions}</summary>
          <div className="mt-3 flex flex-col gap-3">
            <button
              type="button"
              disabled={inAppBusy || busy}
              onClick={() => void handlePaste()}
              className="w-full rounded-lg border border-white/10 bg-white/[0.05] px-3.5 py-2 text-sm font-medium text-text transition-colors hover:bg-white/[0.09] disabled:opacity-60"
            >
              {t.loginPasteToken}
            </button>

            <form onSubmit={submit} className="flex w-full flex-col gap-2">
              <label htmlFor="public-link" className="text-xs text-muted">
                {t.orPaste}
              </label>
              <div className="flex w-full gap-2">
                <input
                  id="public-link"
                  value={link}
                  onChange={(e) => setLink(e.target.value)}
                  placeholder="https://soundcloud.com/…"
                  className="min-w-0 flex-1 rounded-lg border border-white/10 bg-white/[0.04] px-3 py-2 text-sm text-text placeholder:text-muted/60 focus:border-[var(--accent)] focus:outline-none"
                />
                <button
                  type="submit"
                  disabled={busy || inAppBusy}
                  className="rounded-lg border border-white/10 bg-white/[0.06] px-4 py-2 text-sm font-medium text-text transition-colors hover:bg-white/[0.12] disabled:opacity-60"
                >
                  {t.open}
                </button>
              </div>
            </form>
          </div>
        </details>

        <div className="mt-5 flex flex-wrap items-center justify-center gap-1.5 text-xs text-muted">
          <span>{t.loginSyncNote}</span>
          <button
            type="button"
            onClick={openAccountSettings}
            className="font-medium text-[var(--accent)] hover:underline"
          >
            {t.loginSyncOpen}
          </button>
        </div>

        <details className="mt-4 w-full text-xs text-muted">
          <summary className="cursor-pointer text-center hover:text-text">{t.loginTrouble}</summary>
          <p className="mt-2 text-left leading-relaxed">{t.loginTroubleText}</p>
        </details>
      </div>
    </div>
  );
}
