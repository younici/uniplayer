import { AnimatePresence, motion } from "framer-motion";
import { Fragment, useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { queryClient } from "@/api/queries";
import { useT } from "@/i18n";
import { registerBackHandler } from "@/lib/androidBack";
import { canEdit, removeFromPlaylist } from "@/lib/playlists";
import { call } from "@/lib/sky";
import { useNav } from "@/state/nav";
import { isLocalTrack, type Playlist, type Track } from "@shared/types";
import { useAuth } from "@/state/auth";
import { toggleLike, useLikes } from "@/state/likes";
import { player, substituteFor, useSubs } from "@/state/player";
import { useRoom } from "@/state/room";
import { useSettings } from "@/state/settings";
import { useSocial } from "@/state/social";
import { useUi } from "@/state/ui";
import Icon, { type IconName } from "../ui/Icon";

interface MenuItem {
  icon: IconName;
  label: string;
  run: () => void;
  danger?: boolean;
}

function safeInsets() {
  const probe = document.createElement("div");
  probe.style.cssText =
    "position:fixed;inset:var(--sat,0px) var(--sar,0px) var(--sab,0px) var(--sal,0px);pointer-events:none;visibility:hidden";
  document.body.appendChild(probe);
  const cs = getComputedStyle(probe);
  const insets = {
    top: parseFloat(cs.top) || 0,
    right: parseFloat(cs.right) || 0,
    bottom: parseFloat(cs.bottom) || 0,
    left: parseFloat(cs.left) || 0,
  };
  probe.remove();
  return insets;
}

/**
 * The track context menu: right click (or the menu key / Shift+F10) on a track. A floating card at the pointer, kept
 * inside the window and safe-area insets; ↑/↓ move, Enter picks, Esc or a click elsewhere closes.
 */
export default function TrackMenu() {
  const t = useT();
  const menu = useUi((s) => s.menu);
  const close = useUi((s) => s.closeMenu);
  const toast = useUi((s) => s.showToast);
  const go = useNav((s) => s.go);
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ left: 0, top: 0 });

  useLayoutEffect(() => {
    if (!menu) return;
    const unregister = registerBackHandler(65, () => {
      unregister();
      close();
      return true;
    });
    return unregister;
  }, [menu, close]);

  // keep it inside the window and safe-area insets
  useLayoutEffect(() => {
    if (!menu || !ref.current) return;
    const r = ref.current.getBoundingClientRect();
    const s = safeInsets();
    const minLeft = s.left + 8;
    const maxLeft = Math.max(minLeft, window.innerWidth - r.width - s.right - 8);
    const minTop = s.top + 8;
    const maxTop = Math.max(minTop, window.innerHeight - r.height - s.bottom - 8);
    setPos({
      left: Math.max(minLeft, Math.min(menu.x, maxLeft)),
      top: Math.max(minTop, Math.min(menu.y, maxTop)),
    });
    ref.current.querySelector<HTMLButtonElement>("button")?.focus();
  }, [menu]);

  useEffect(() => {
    if (!menu) return;
    const onDown = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) close();
    };
    const onBlur = () => close();
    window.addEventListener("pointerdown", onDown, true);
    window.addEventListener("blur", onBlur);
    window.addEventListener("resize", onBlur);
    return () => {
      window.removeEventListener("pointerdown", onDown, true);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("resize", onBlur);
    };
  }, [menu, close]);

  const track = menu?.track;
  const signedIn = useAuth((s) => s.status?.mode === "session");
  const localLikes = useSettings((s) => s.prefs.localLikes);
  // the menu opened on a page of a playlist of your own: it can take the track out
  const route = useNav((s) => s.route);
  const shown = route.name === "playlist" ? queryClient.getQueryData<Playlist>(["playlist", route.id]) : undefined;
  const ownList = shown && canEdit(shown) ? shown : null;
  const likes = useLikes((s) => s.ids);
  const openPicker = useUi((s) => s.openPicker);
  const canSend = useSocial((s) => !!s.status?.profile);
  const openSend = useSocial((s) => s.openSend);
  /** null out of a room; in one, whether this app is its host */
  const roomHost = useRoom((s) => (s.room ? s.room.host === s.me : null));

  /** For a protected track: try another found upload, open the one that plays, or switch substitution for it. */
  const substituteItems = (tr: Track): MenuItem[] => {
    if (tr.playability === "ok") return [];
    const { prefs } = useSettings.getState();
    if (!prefs.substitute) return [];
    if (prefs.noSubstitute.includes(tr.id)) return [{ icon: "shuffle", label: t.doSubstitute, run: () => player.setSubstitute(tr, true) }];
    const s = useSubs.getState().byTrack[tr.id];
    const alt = substituteFor(tr);
    return [
      ...(s?.state === "found"
        ? [{ icon: "shuffle" as IconName, label: t.tryAnother, run: () => void player.tryAnotherVersion(tr).then((r) => toast(r ? t.nowFromUpload(r.upload.user.username, r.at, r.of) : t.noOtherUpload)) }]
        : []),
      ...(alt ? [{ icon: "link" as IconName, label: t.openSubstitute, run: () => void call("shell:open", alt.permalinkUrl) }] : []),
      { icon: "block", label: t.dontSubstitute, run: () => player.setSubstitute(tr, false) },
    ];
  };

  // in a listening room the queue is the room's: the host adds to it, the others suggest
  const queueItems: MenuItem[] = !track
    ? []
    : roomHost === null
      ? [
          { icon: "playNext", label: t.playNext, run: () => player.playNext(track) },
          { icon: "queue", label: t.addToQueue, run: () => player.addToQueue(track) },
        ]
      : roomHost
        ? [
            { icon: "playNext", label: t.roomPlayNext, run: () => player.playNext(track) },
            { icon: "queue", label: t.roomAddToQueue, run: () => player.addToQueue(track) },
          ]
        : [{ icon: "users", label: t.roomSuggest, run: () => player.addToQueue(track) }];

  const fromOwnList: MenuItem[] =
    track && ownList
      ? [
          {
            icon: "close",
            label: t.removeFromPlaylist,
            run: () =>
              void removeFromPlaylist(ownList.id, track.id).then(
                () => toast(t.removedFrom(ownList.title)),
                () => toast(t.playlistFailed),
              ),
          },
        ]
      : [];

  const groups: MenuItem[][] = !track
    ? []
    : isLocalTrack(track.id)
      ? [
          // a room can't play it (nobody else has the file)
          roomHost === null ? queueItems : [],
          [
            ...(localLikes ? [{ icon: "heart" as IconName, label: likes.has(track.id) ? t.unlike : t.like, run: () => void toggleLike(track) }] : []),
            { icon: "plus", label: t.addToPlaylist, run: () => openPicker(track) },
            ...fromOwnList,
          ],
          [{ icon: "external", label: t.localShowInFolder, run: () => void call("local:show", track.id) }],
          [
            {
              icon: "close",
              label: t.localRemove,
              danger: true,
              run: () => void call("local:remove", track.id).then(() => queryClient.invalidateQueries({ queryKey: ["local-tracks"] })),
            },
          ],
        ]
      : [
          queueItems,
          [
            ...(signedIn || localLikes ? [{ icon: "heart" as IconName, label: likes.has(track.id) ? t.unlike : t.like, run: () => void toggleLike(track) }] : []),
            // playlists of your own: on SoundCloud signed in, on this computer otherwise
            { icon: "plus", label: t.addToPlaylist, run: () => openPicker(track) },
            ...fromOwnList,
          ],
          [
            ...(canSend ? [{ icon: "send" as IconName, label: t.sendToFriends, run: () => openSend(track) }] : []),
            { icon: "play", label: t.goToTrack, run: () => go({ name: "track", id: track.id }) },
            { icon: "user", label: t.goToArtist, run: () => go({ name: "profile", userId: track.user.id }) },
            {
              icon: "link",
              label: t.copyLink,
              run: () => {
                void call("clipboard:write", track.permalinkUrl).then(() => toast(t.linkCopied));
              },
            },
            { icon: "external", label: t.openOnSoundCloud, run: () => void call("shell:open", track.permalinkUrl) },
            ...substituteItems(track),
          ],
          [
            {
              icon: "block",
              label: t.blockArtist(track.user.username),
              danger: true,
              run: () => {
                const { prefs, setPref } = useSettings.getState();
                if (!prefs.blockedArtists.some((a) => a.id === track.user.id)) {
                  const artist = { id: track.user.id, username: track.user.username };
                  setPref("blockedArtists", [...prefs.blockedArtists, artist]);
                  toast(t.artistBlocked(artist.username), {
                    label: t.undo,
                    onClick: () => {
                      const cur = useSettings.getState();
                      cur.setPref(
                        "blockedArtists",
                        cur.prefs.blockedArtists.filter((a) => a.id !== artist.id),
                      );
                    },
                  });
                }
              },
            },
          ],
        ];
  const visibleGroups = groups.filter((g) => g.length > 0);

  const onKey = (e: KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
      return;
    }
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    e.preventDefault();
    const buttons = [...(ref.current?.querySelectorAll("button") ?? [])];
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    buttons[(at + (e.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length]?.focus();
  };

  return (
    <AnimatePresence>
      {menu && (
        <motion.div
          ref={ref}
          role="menu"
          aria-label={track?.title}
          onKeyDown={onKey}
          initial={{ opacity: 0, scale: 0.96 }}
          animate={{ opacity: 1, scale: 1 }}
          exit={{ opacity: 0, transition: { duration: 0.08 } }}
          transition={{ duration: 0.12 }}
          className="float-card paper-fill sketch sketch-thin fixed z-[60] max-h-[min(75dvh,calc(100dvh-16px-var(--sat,0px)-var(--sab,0px)))] min-w-56 max-w-[min(20rem,calc(100vw-16px-var(--sal,0px)-var(--sar,0px)))] overflow-y-auto rounded-md py-1.5 shadow-[4px_6px_0_rgba(0,0,0,0.5)]"
          style={{ ...pos, transformOrigin: "top left" }}
        >
          <div className="truncate px-3 pb-1.5 pt-0.5 font-type text-xs text-muted">{track?.title}</div>
          {visibleGroups.map((group, gi) => (
            <Fragment key={gi}>
              {gi > 0 && <div role="separator" className="my-1 border-t border-white/[0.08]" />}
              {group.map((item) => (
                <button
                  key={item.label}
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    close();
                    item.run();
                  }}
                  className={`flex w-full items-center gap-2.5 px-3 py-1.5 text-left text-sm hover:bg-[var(--row-hover)] focus-visible:bg-[var(--row-hover)] focus-visible:outline-2 focus-visible:outline-[var(--accent)] focus-visible:outline-offset-[-2px] ${item.danger ? "text-muted hover:text-blood" : "text-text"}`}
                >
                  <Icon name={item.icon} size={16} />
                  <span className="truncate">{item.label}</span>
                </button>
              ))}
            </Fragment>
          ))}
        </motion.div>
      )}
    </AnimatePresence>
  );
}
