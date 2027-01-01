import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { isMac } from "@shared/platform";
import logo from "../../../../../assets/app-icon.png";
import { errorText, useT } from "@/i18n";
import { looksLikeLink, openLink } from "@/lib/links";
import { errorCode } from "@/lib/sky";
import { useUi } from "@/state/ui";
import { useAuth } from "@/state/auth";
import { useNav } from "@/state/nav";
import { unreadTotal, useSocial } from "@/state/social";
import { getViewValue, setViewValue, subscribeView } from "@/state/viewState";
import { WindowButtons } from "../chrome/TitleBar";
import Icon from "../ui/Icon";

const SEARCH_ROUTE = JSON.stringify({ name: "search" });
const SETTINGS_ROUTE = JSON.stringify({ name: "settings" });

/**
 * Enter Search from the title bar to choose a search type before typing. The query is shared with the Search screen.
 */
function SearchBox() {
  const t = useT();
  const open = useNav((s) => s.open);
  const toast = useUi((s) => s.showToast);
  const box = useRef<HTMLInputElement>(null);
  const text = useSyncExternalStore(subscribeView, () => String(getViewValue(SEARCH_ROUTE, "text") ?? ""));
  const mac = isMac();
  const openSearch = useCallback(() => open("search", { name: "search" }, true), [open]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const mod = isMac() ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
      if (mod && !e.shiftKey && !e.altKey && e.code === "KeyK") {
        e.preventDefault();
        openSearch();
        box.current?.focus();
        box.current?.select();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [openSearch]);

  const change = (v: string) => {
    setViewValue(SEARCH_ROUTE, "text", v);
    openSearch();
  };

  return (
    <label className="s-search s-glass">
      <Icon name="search" size={14} />
      <input
        ref={box}
        value={text}
        onClick={openSearch}
        onChange={(e) => change(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") box.current?.blur();
          // a pasted soundcloud.com link opens directly
          if (e.key === "Enter" && looksLikeLink(text)) void openLink(text).catch((err) => toast(errorText(t, errorCode(err))));
        }}
        placeholder={t.searchEverywhere}
        aria-label={t.search}
        data-titlebar-search="true"
        data-keys-own
      />
      <kbd>{mac ? "⌘ K" : "Ctrl K"}</kbd>
    </label>
  );
}

function Status() {
  const t = useT();
  const status = useAuth((s) => s.status);
  const open = useNav((s) => s.open);
  const [online, setOnline] = useState(navigator.onLine);
  useEffect(() => {
    const up = () => setOnline(true);
    const down = () => setOnline(false);
    window.addEventListener("online", up);
    window.addEventListener("offline", down);
    return () => {
      window.removeEventListener("online", up);
      window.removeEventListener("offline", down);
    };
  }, []);
  const signedIn = status?.mode === "session";
  const kind = !online ? "bad" : signedIn ? "" : "off";
  const handleClick = () => {
    if (signedIn) {
      setViewValue(SETTINGS_ROUTE, "settings:tab", "account");
      open("settings", { name: "settings" });
    } else {
      open("signin", { name: "signin" });
    }
  };
  return (
    <button type="button" onClick={handleClick} className={`s-stat s-glass ${kind}`} title={signedIn && status.user ? t.signedInAs(status.user.username) : undefined}>
      <i />
      {!online ? t.offline : signedIn ? t.connected : t.notSignedIn}
    </button>
  );
}

/** Studio title bar: the mark, back / forward, search, the connection, the inbox bell, the window buttons. */
export default function StudioTitleBar() {
  const t = useT();
  const canBack = useNav((s) => s.stack.length > 0);
  const canForward = useNav((s) => s.ahead.length > 0);
  const back = useNav((s) => s.back);
  const forward = useNav((s) => s.forward);
  const open = useNav((s) => s.open);
  const social = useSocial((s) => !!s.status?.available);
  const unread = useSocial((s) => unreadTotal(s.unread) + (s.friends?.incoming.length ?? 0));
  return (
    <header className="s-tb" data-tauri-drag-region>
      <div className="s-brand" data-tauri-drag-region>
        <img src={logo} alt="" draggable={false} />
        {t.appName}
      </div>
      <div className="s-hist">
        <button type="button" className="s-ib" onClick={back} disabled={!canBack} aria-label={t.back} title={t.back}>
          <Icon name="back" size={14} />
        </button>
        <button type="button" className="s-ib" onClick={forward} disabled={!canForward} aria-label={t.forward} title={t.forward}>
          <Icon name="forward" size={14} />
        </button>
      </div>
      <SearchBox />
      <div className="ml-auto flex h-full items-center gap-1.5" data-tauri-drag-region>
        <Status />
        {social && (
          <button type="button" className="s-ib s-glass !h-[30px] !w-[30px]" onClick={() => open("inbox", { name: "inbox" })} aria-label={t.inbox} title={t.inbox}>
            <Icon name="bell" size={14} />
            {unread > 0 && <span className="dot" />}
          </button>
        )}
        <div className="ml-1 h-full">
          <WindowButtons />
        </div>
      </div>
    </header>
  );
}
