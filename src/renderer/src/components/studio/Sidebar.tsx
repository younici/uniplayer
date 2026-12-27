import type { ReactNode } from "react";
import { artwork } from "@shared/types";
import { useT, numberLocale } from "@/i18n";
import { shortVersion } from "@/lib/format";
import { unpin, unsaveProfile } from "@/lib/links";
import { useSystem } from "@/lib/system";
import { useAuth } from "@/state/auth";
import { useModRoles } from "@/lib/moderation";
import { useLikes } from "@/state/likes";
import { useLyricsQueue } from "../settings/LyricsReview";
import { useNav, type Route, type Section } from "@/state/nav";
import { useOffline } from "@/state/offline";
import { usePlayer } from "@/state/player";
import { useSettings } from "@/state/settings";
import { unreadTotal, useSocial } from "@/state/social";
import { useUi } from "@/state/ui";
import { OfflineBadge } from "../playlists/OfflineDownloadButton";
import PlaylistCover from "../playlists/PlaylistCover";
import Icon, { type IconName } from "../ui/Icon";

function Nav({ section, route, icon, children, count, badge, onClick }: { section: Section; route: Route; icon: IconName; children: ReactNode; count?: number | null; badge?: number; onClick?: () => void }) {
  const current = useNav((s) => s.section);
  const open = useNav((s) => s.open);
  const on = current === section;
  return (
    <button
      type="button"
      onClick={() => {
        open(section, route);
        onClick?.();
      }}
      aria-current={on ? "page" : undefined}
      className={`s-nav shrink-0 ${on ? "on" : ""}`}
    >
      <Icon name={icon} size={17} />
      <span className="truncate">{children}</span>
      {badge ? <span className="u">{badge > 99 ? "99+" : badge}</span> : count ? <span className="n">{count.toLocaleString(numberLocale())}</span> : null}
    </button>
  );
}

/** The lyrics moderator's tab, with how many lyrics wait: only with a key that may review them (Settings → Messenger). */
function ModerationNav() {
  const t = useT();
  const roles = useModRoles();
  const waiting = useLyricsQueue(roles.lyrics).data?.length ?? 0;
  if (!roles.lyrics) return null;
  return (
    <Nav section="moderation" route={{ name: "moderation" }} icon="shield" badge={waiting}>
      {t.moderation}
    </Nav>
  );
}

/** three bars that move while this list is the one playing */
function Playing({ paused }: { paused: boolean }) {
  return (
    <span className={`s-eq ${paused ? "paused" : ""}`} aria-hidden="true">
      <i style={{ height: "60%" }} />
      <i />
      <i style={{ height: "40%" }} />
    </span>
  );
}

function Pinned() {
  const t = useT();
  const section = useNav((s) => s.section);
  const route = useNav((s) => s.route);
  const open = useNav((s) => s.open);
  const go = useNav((s) => s.go);
  const playlists = useSettings((s) => s.pinnedPlaylists);
  const profiles = useSettings((s) => s.savedProfiles);
  const byPlaylistId = useOffline((s) => s.byPlaylistId);
  const source = usePlayer((s) => s.source);
  const paused = usePlayer((s) => s.status !== "playing");

  if (!playlists.length && !profiles.length) return <p className="shrink-0 px-2.5 text-[11.5px] leading-relaxed text-[var(--s-dim)]">{t.pinnedEmpty}</p>;
  return (
    <div className="flex shrink-0 flex-col">
      {playlists.map((p) => {
        const on = route.name === "playlist" && route.id === p.id;
        const playing = source.kind === "playlist" && source.playlistId === p.id;
        const downloaded = byPlaylistId[p.id]?.status === "downloaded";
        return (
          <div key={p.id} className="group relative">
            <button type="button" onClick={() => go({ name: "playlist", id: p.id })} className={`s-pin ${on ? "on" : ""}`}>
              <span className="cv">
                <PlaylistCover playlist={p} size="large" />
              </span>
              <span className="min-w-0 flex-1">
                <span className="t block">{p.title}</span>
                <span className="s flex items-center gap-1.5">
                  {downloaded && (
                    <span className="inline-flex shrink-0 items-center" title={t.offlineDownloaded} aria-label={t.offlineDownloaded}>
                      <OfflineBadge size={13} />
                    </span>
                  )}
                  <span className="truncate">{t.playlistCount(p.trackCount)}</span>
                </span>
              </span>
              {playing && <Playing paused={paused} />}
            </button>
            <button
              type="button"
              aria-label={`${t.unpin}: ${p.title}`}
              title={t.unpin}
              onClick={() => unpin(p.id)}
              className="absolute right-1.5 top-1/2 grid h-6 w-6 -translate-y-1/2 place-items-center rounded-md text-[var(--s-dim)] opacity-0 transition-opacity hover:text-text group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100"
            >
              <Icon name="close" size={12} />
            </button>
          </div>
        );
      })}
      {profiles.map((p) => {
        const s: Section = `profile:${p.id}`;
        const playing = (source.kind === "userTracks" || source.kind === "likes") && source.userId === p.id;
        return (
          <div key={p.id} className="group relative">
            <button type="button" onClick={() => open(s, { name: "profile", userId: p.id })} className={`s-pin ${section === s ? "on" : ""}`}>
              <span className="cv round">{p.avatarUrl && <img src={artwork(p.avatarUrl, "t67x67") ?? undefined} alt="" className="h-full w-full object-cover" draggable={false} />}</span>
              <span className="min-w-0 flex-1">
                <span className="t block">{p.username}</span>
                <span className="s block">{t.profile}</span>
              </span>
              {playing && <Playing paused={paused} />}
            </button>
            <button
              type="button"
              aria-label={`${t.removeProfile}: ${p.username}`}
              title={t.removeProfile}
              onClick={() => unsaveProfile(p.id)}
              className="absolute right-1.5 top-1/2 grid h-6 w-6 -translate-y-1/2 place-items-center rounded-md text-[var(--s-dim)] opacity-0 transition-opacity hover:text-text group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100"
            >
              <Icon name="close" size={12} />
            </button>
          </div>
        );
      })}
    </div>
  );
}

function Me() {
  const t = useT();
  const status = useAuth((s) => s.status);
  const code = useSocial((s) => s.status?.profile?.code);
  const appearance = useUi((s) => s.appearance);
  const setAppearance = useUi((s) => s.setAppearance);
  const open = useNav((s) => s.open);
  const user = status?.mode === "session" ? status.user : null;
  return (
    <div className="s-me">
      <span className="grid h-7 w-7 shrink-0 place-items-center overflow-hidden rounded-full bg-[#cfc7e6] text-[11px] font-semibold text-[#0d0d10]">
        {user?.avatarUrl ? <img src={artwork(user.avatarUrl, "t67x67") ?? undefined} alt="" className="h-full w-full object-cover" draggable={false} /> : (user?.username ?? "?").charAt(0).toUpperCase()}
      </span>
      {user ? (
        <div className="min-w-0 flex-1">
          <div className="t truncate">{user.username}</div>
          <div className="s truncate">{code ?? "SoundCloud"}</div>
        </div>
      ) : (
        <button type="button" onClick={() => open("signin", { name: "signin" })} className="min-w-0 flex-1 text-left">
          <div className="t">{t.signIn}</div>
          <div className="s">SoundCloud</div>
        </button>
      )}
      <button
        type="button"
        className={`s-ib ${appearance === "side" ? "on" : ""}`}
        onClick={() => setAppearance(appearance === "side" ? null : "side")}
        aria-label={t.secAppearance}
        title={t.secAppearance}
        aria-expanded={appearance === "side"}
        data-appearance-toggle
      >
        <Icon name="image" size={17} />
      </button>
    </div>
  );
}

/** Studio sidebar: places, the library with counts, pinned playlists and people, and who you are. */
export default function StudioSidebar() {
  const t = useT();
  const status = useAuth((s) => s.status);
  const user = status?.mode === "session" ? status.user : null;
  const localLikes = useSettings((s) => s.prefs.localLikes);
  const likedCount = useLikes((s) => (s.ready ? s.ids.size : null));
  const social = useSocial((s) => !!s.status?.available);
  const hasSocialProfile = useSocial((s) => !!s.status?.profile);
  const unread = useSocial((s) => unreadTotal(s.unread) + (s.friends?.incoming.length ?? 0));
  const update = useSystem((s) => s.update);
  const open = useNav((s) => s.open);

  return (
    <nav aria-label={t.appName} className="s-side s-glass">
      <div className="s-side-scroll flex flex-col">
        <Nav section="home" route={{ name: "home" }} icon="home">
          {t.home}
        </Nav>
        <Nav section="search" route={{ name: "search" }} icon="search" onClick={() => document.querySelector<HTMLInputElement>("[data-titlebar-search]")?.focus()}>
          {t.search}
        </Nav>
        <Nav section="feed" route={{ name: "feed" }} icon="feed">
          {t.feed}
        </Nav>
        {social && hasSocialProfile && (
          <Nav section="inbox" route={{ name: "inbox" }} icon="inbox" badge={unread}>
            {t.inbox}
          </Nav>
        )}
        <Nav section="themes" route={{ name: "themes" }} icon="image">
          {t.themes}
        </Nav>
        <Nav section="workshop" route={{ name: "workshop" }} icon="brush">
          {t.workshop}
        </Nav>
        <div className="s-sect s-lbl shrink-0">{t.library}</div>
        <Nav section="likes" route={{ name: "likes" }} icon="heart" count={localLikes ? likedCount : user?.likesCount}>
          {t.likedTracks}
        </Nav>
        <Nav section="playlists" route={{ name: "playlists" }} icon="list" count={user?.playlistCount}>
          {t.playlists}
        </Nav>
        <Nav section="albums" route={{ name: "albums" }} icon="disc">
          {t.albums}
        </Nav>
        <Nav section="stations" route={{ name: "stations" }} icon="radio">
          {t.stations}
        </Nav>
        <Nav section="following" route={{ name: "following" }} icon="users" count={user?.followingsCount}>
          {t.following}
        </Nav>
        <Nav section="history" route={{ name: "history" }} icon="history">
          {t.history}
        </Nav>
        <Nav section="local" route={{ name: "local" }} icon="device">
          {t.localMusic}
        </Nav>
        <div className="s-sect s-lbl shrink-0">
          {t.pinned}
          <button type="button" onClick={() => open("playlists", { name: "playlists" })} aria-label={t.pinHint} title={t.pinHint}>
            <Icon name="plus" size={13} />
          </button>
        </div>
        <Pinned />
        {(update.state === "available" || update.state === "ready") && (
          <button type="button" onClick={() => open("settings", { name: "settings" })} className="s-btn pri mx-1 mt-3 shrink-0">
            {t.updateBanner(shortVersion(update.version))}
          </button>
        )}
      </div>
      {/* Settings stands on its own line right above who you are, at the bottom (a moderator's tab over it) */}
      <div className="shrink-0 pt-2">
        <div className="mb-2">
          <ModerationNav />
          <Nav section="settings" route={{ name: "settings" }} icon="settings">
            {t.settings}
          </Nav>
        </div>
        <Me />
      </div>
    </nav>
  );
}
