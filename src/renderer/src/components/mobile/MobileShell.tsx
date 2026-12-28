import { useEffect, useRef, useState, type ReactNode } from "react";
import { artwork } from "@shared/types";
import { errorText, useT } from "@/i18n";
import { looksLikeLink, openLink } from "@/lib/links";
import { errorCode } from "@/lib/sky";
import { useSystem } from "@/lib/system";
import { useConnectBar } from "@/lib/useConnectBar";
import { useNav, type Route, type Section } from "@/state/nav";
import { useCurrentTrack, usePlayer, usePosition } from "@/state/player";
import { useRoom } from "@/state/room";
import { unreadTotal, useSocial } from "@/state/social";
import { useUi } from "@/state/ui";
import { getViewValue, setViewValue, subscribeView } from "@/state/viewState";
import NowPlaying from "@/components/player/NowPlaying";
import Icon, { type IconName } from "@/components/ui/Icon";

const SEARCH_ROUTE = JSON.stringify({ name: "search" });

const LIBRARY_SECTIONS: ReadonlySet<Section> = new Set([
  "likes",
  "playlists",
  "albums",
  "stations",
  "following",
  "history",
  "local",
]);

function MiniProgress({ showRemote, remotePos, remoteDurationS }: { showRemote: boolean; remotePos: number; remoteDurationS: number }) {
  const localPos = usePosition((s) => s.position);
  const localDur = usePlayer((s) => s.duration);
  const position = showRemote ? remotePos : localPos;
  const duration = showRemote ? remoteDurationS : localDur;
  const pct = duration > 0 ? Math.min(100, Math.max(0, (position / duration) * 100)) : 0;
  return (
    <span className="m-mini-progress" aria-hidden="true">
      <span style={{ width: `${pct}%` }} />
    </span>
  );
}

/** Compact touch-first mini-player stacked above the bottom tab bar; tapping opens NowPlaying. */
function MiniPlayer() {
  const t = useT();
  const localTrack = useCurrentTrack();
  const localStatus = usePlayer((s) => s.status);
  const hasLocalTrack = usePlayer((s) => s.index >= 0);
  const roomMember = useRoom((s) => !!s.room && s.room.host !== s.me);
  const openFull = useUi((s) => s.openFull);
  const {
    connectState,
    connectOpen,
    setConnectOpen,
    remoteActive,
    remoteDevice,
    showRemote,
    shownRemote,
    remoteDurationS,
    remotePos,
    onToggle,
    onNext,
  } = useConnectBar();

  const track = shownRemote ? shownRemote.track : localTrack;
  const active = showRemote ? !!shownRemote?.playing : localStatus === "playing" || localStatus === "loading";
  const hasTrack = showRemote ? !!shownRemote?.track : hasLocalTrack;
  const multiDevices = connectState.connected && connectState.devices.filter((d) => d.online).length > 1;
  const deviceHighlight = showRemote || remoteActive || multiDevices || connectOpen;

  return (
    <div className="m-mini s-glass" role="region" aria-label={t.fullPlayer}>
      <MiniProgress showRemote={showRemote} remotePos={remotePos} remoteDurationS={remoteDurationS} />
      <button
        type="button"
        className="m-mini-main"
        onClick={openFull}
        disabled={!track}
        aria-label={track ? `${t.fullPlayer}: ${track.title}` : t.nothingPlaying}
      >
        <span className="m-mini-art">
          {track?.artworkUrl && (
            <img
              src={artwork(track.artworkUrl, "t300x300") ?? undefined}
              alt=""
              draggable={false}
            />
          )}
        </span>
        <span className="m-mini-text">
          {track ? (
            <>
              <span className="m-mini-title">{track.title}</span>
              {showRemote && remoteDevice ? (
                <span className="m-mini-artist !flex items-center gap-1.5 !text-[var(--accent)]">
                  <span className={`inline-block h-1.5 w-1.5 shrink-0 rounded-full bg-[var(--accent)] ${shownRemote?.playing ? "animate-pulse" : "opacity-60"}`} aria-hidden="true" />
                  <span className="truncate">{remoteDevice.name} · {track.artist}</span>
                </span>
              ) : (
                <span className="m-mini-artist">{track.artist}</span>
              )}
            </>
          ) : showRemote && remoteDevice ? (
            <span className="m-mini-artist !flex items-center gap-1.5 !text-[var(--accent)]">
              <span className="inline-block h-1.5 w-1.5 shrink-0 rounded-full bg-[var(--accent)] opacity-60" aria-hidden="true" />
              <span className="truncate">{t.connectPlayingOn(remoteDevice.name)}</span>
            </span>
          ) : (
            <span className="m-mini-artist">{t.nothingPlaying}</span>
          )}
        </span>
      </button>
      <div className="m-mini-actions">
        <button
          type="button"
          className="m-touch-btn relative"
          style={deviceHighlight ? { color: "var(--accent)" } : undefined}
          onClick={() => setConnectOpen(true)}
          aria-label={t.connectDevices}
          title={t.connectDevices}
        >
          <Icon name="device" size={19} />
          {(showRemote || remoteActive) && (
            <span
              aria-hidden="true"
              className="pointer-events-none absolute right-2 top-2 h-1.5 w-1.5 rounded-full bg-[var(--accent)] shadow-[0_0_6px_var(--accent)]"
            />
          )}
        </button>
        <button
          type="button"
          className="m-touch-btn"
          onClick={onToggle}
          disabled={!hasTrack}
          aria-label={active ? t.pause : t.play}
        >
          <Icon name={active ? "pause" : "play"} size={20} />
        </button>
        <button
          type="button"
          className="m-touch-btn"
          onClick={onNext}
          disabled={!hasTrack || roomMember}
          aria-label={t.next}
        >
          <Icon name="next" size={20} />
        </button>
      </div>
    </div>
  );
}

interface TabProps {
  active: boolean;
  icon: IconName;
  label: string;
  badge?: number;
  dot?: boolean;
  section: Section;
  route: Route;
}

function Tab({ active, icon, label, badge, dot, section, route }: TabProps) {
  const open = useNav((s) => s.open);
  return (
    <button
      type="button"
      className={`m-tab ${active ? "on" : ""}`}
      aria-current={active ? "page" : undefined}
      onClick={() => open(section, route)}
    >
      <span className="m-tab-icon">
        <Icon name={icon} size={21} filled={active && icon === "home"} />
        {badge ? (
          <span className="m-tab-badge">{badge > 99 ? "99+" : badge}</span>
        ) : dot ? (
          <span
            aria-hidden="true"
            className="pointer-events-none absolute -right-0.5 -top-0.5 h-2 w-2 rounded-full bg-[var(--accent)] shadow-[0_0_6px_var(--accent)]"
          />
        ) : null}
      </span>
      <span className="m-tab-label leading-tight tracking-tight">{label}</span>
    </button>
  );
}

function MobileSearchBox() {
  const t = useT();
  const toast = useUi((s) => s.showToast);
  const inputRef = useRef<HTMLInputElement>(null);
  const [text, setText] = useState(() => String(getViewValue(SEARCH_ROUTE, "text") ?? ""));

  useEffect(
    () =>
      subscribeView(() => {
        if (document.activeElement !== inputRef.current) {
          setText(String(getViewValue(SEARCH_ROUTE, "text") ?? ""));
        }
      }),
    [],
  );

  const change = (v: string) => {
    setText(v);
    setViewValue(SEARCH_ROUTE, "text", v);
  };

  return (
    <label className="m-search s-glass">
      <Icon name="search" size={16} />
      <input
        ref={inputRef}
        type="search"
        value={text}
        onChange={(e) => change(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") inputRef.current?.blur();
          if (e.key === "Enter" && looksLikeLink(text)) {
            void openLink(text).catch((err) => toast(errorText(t, errorCode(err))));
          }
        }}
        placeholder={t.searchPlaceholder}
        aria-label={t.search}
        data-titlebar-search="true"
        data-keys-own
        enterKeyHint="search"
      />
      {text && (
        <button
          type="button"
          className="m-search-clear"
          onClick={() => {
            change("");
            inputRef.current?.focus();
          }}
          aria-label={t.remove}
        >
          <Icon name="close" size={14} />
        </button>
      )}
    </label>
  );
}

function LibraryPills({ section }: { section: Section }) {
  const t = useT();
  const open = useNav((s) => s.open);
  const pills: { section: Section; route: Route; label: string }[] = [
    { section: "likes", route: { name: "likes" }, label: t.likes },
    { section: "playlists", route: { name: "playlists" }, label: t.playlists },
    { section: "albums", route: { name: "albums" }, label: t.albums },
    { section: "following", route: { name: "following" }, label: t.following },
    { section: "stations", route: { name: "stations" }, label: t.stations },
    { section: "history", route: { name: "history" }, label: t.history },
    { section: "local", route: { name: "local" }, label: t.localMusic },
  ];
  return (
    <div className="m-pills" role="navigation" aria-label={t.library}>
      {pills.map((pill) => {
        const active = section === pill.section;
        return (
          <button
            key={pill.section}
            type="button"
            className={`m-pill s-glass${active ? " on" : ""}`}
            aria-current={active ? "page" : undefined}
            onClick={() => open(pill.section, pill.route)}
          >
            {pill.label}
          </button>
        );
      })}
    </div>
  );
}

function MobileTopBar() {
  const t = useT();
  const section = useNav((s) => s.section);
  const routeName = useNav((s) => s.route.name);
  const canBack = useNav((s) => s.stack.length > 0);
  const back = useNav((s) => s.back);
  const onSearch = routeName === "search";
  const onLibrary = LIBRARY_SECTIONS.has(section) && !onSearch;
  if (!canBack && !onSearch && !onLibrary) return null;

  return (
    <header className="m-top">
      {(canBack || onSearch) && (
        <div className="m-top-row">
          {canBack && (
            <button type="button" className="m-back s-glass" onClick={back} aria-label={t.back} title={t.back}>
              <Icon name="back" size={18} />
            </button>
          )}
          {onSearch && <MobileSearchBox />}
        </div>
      )}
      {onLibrary && <LibraryPills section={section} />}
    </header>
  );
}

/**
 * Touch-first mobile navigation shell: scrollable main viewport with top safe-area inset,
 * compact top bar (back navigation, live search box, library pills),
 * compact mini-player above a 5-tab bottom bar (Home, Search, Library, Inbox, Settings)
 * with >= 44px touch targets and bottom safe-area padding.
 */
export default function MobileShell({ children }: { children: ReactNode }) {
  const t = useT();
  const section = useNav((s) => s.section);
  const fullOpen = useUi((s) => s.fullOpen);
  const unread = useSocial((s) => unreadTotal(s.unread) + (s.friends?.incoming.length ?? 0));
  const hasUpdate = useSystem(
    (s) => s.update.state === "available" || s.update.state === "ready" || s.update.state === "downloading",
  );

  return (
    <div className={`m-shell relative z-10${fullOpen ? " full-open" : ""}`}>
      <MobileTopBar />
      <main className="m-main">{children}</main>
      <div className="m-dock">
        <MiniPlayer />
        <nav className="m-tabs s-glass" aria-label={t.appName}>
          <Tab
            active={section === "home"}
            icon="home"
            label={t.home}
            section="home"
            route={{ name: "home" }}
          />
          <Tab
            active={section === "search"}
            icon="search"
            label={t.search}
            section="search"
            route={{ name: "search" }}
          />
          <Tab
            active={LIBRARY_SECTIONS.has(section)}
            icon="playlists"
            label={t.library}
            section="playlists"
            route={{ name: "playlists" }}
          />
          <Tab
            active={section === "inbox"}
            icon="inbox"
            label={t.inbox}
            badge={unread}
            section="inbox"
            route={{ name: "inbox" }}
          />
          <Tab
            active={section === "settings"}
            icon="settings"
            label={t.settingsTab}
            dot={hasUpdate}
            section="settings"
            route={{ name: "settings" }}
          />
        </nav>
      </div>
      <NowPlaying />
    </div>
  );
}
