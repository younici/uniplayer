import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type FormEvent } from "react";
import type { Friends, Message } from "@shared/social";
import { InviteCard } from "@/components/room/Invites";
import { Avatar, Cover, Eq, when } from "@/components/social/bits";
import { IconButton } from "@/components/ui/Buttons";
import Icon from "@/components/ui/Icon";
import { EmptyState } from "@/components/ui/States";
import { useT } from "@/i18n";
import { ask } from "@/state/dialog";
import { registerBackHandler } from "@/lib/androidBack";
import { duration } from "@/lib/format";
import { call } from "@/lib/sky";
import { usePlayer } from "@/state/player";
import { useRoom } from "@/state/room";
import { ensureSocial, playShared, playSharedPlaylist, refreshSocial, saveSharedPlaylist, useSocial } from "@/state/social";
import { useUi } from "@/state/ui";

const errText = (e: unknown, fallback: string) => (e instanceof Error && e.message && !/^HTTP \d+$/.test(e.message) ? e.message.charAt(0).toUpperCase() + e.message.slice(1) : fallback);

/** Not on the server yet: a name and "Get my code". */
function Join() {
  const t = useT();
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      await refreshSocial(await call("social:join", name.trim()));
    } catch (err) {
      setError(errText(err, t.serverOffline));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="flex h-full min-h-0 w-full min-w-0 flex-col overflow-y-auto px-4 py-4 sm:px-8">
      <form onSubmit={submit} className="m-auto w-full min-w-0 max-w-[26rem] shrink-0 [overflow-wrap:anywhere]" data-keys-own>
        <LinkedFriend onFriends={() => undefined} />
        <div className="mb-4 grid h-12 w-12 place-items-center rounded-full bg-white/[0.06] text-glow">
          <Icon name="send" size={22} />
        </div>
        <h1 className="display-heading text-[clamp(21px,6.6vw,30px)] leading-tight text-text">{t.inboxJoinTitle}</h1>
        <p className="mt-2 text-sm leading-relaxed text-muted">{t.inboxJoinText}</p>
        <label className="field sketch sketch-thin paper-fill mt-5 flex min-w-0 rounded-md">
          <input value={name} onChange={(e) => setName(e.target.value)} maxLength={32} placeholder={t.yourName} aria-label={t.yourName} className="min-h-11 min-w-0 flex-1 bg-transparent px-3 py-2 text-sm text-text placeholder:text-muted/70" />
        </label>
        <button type="submit" disabled={busy || !name.trim()} className="marker-fill sketch sketch-thin mt-3 min-h-11 rounded-md px-4 py-2 text-sm font-semibold disabled:opacity-50">
          {busy ? t.loadingMore : t.getMyCode}
        </button>
        {error && <p className="mt-3 text-sm text-blood">{error}</p>}
        <p className="mt-6 text-xs leading-relaxed text-muted/80">{t.inboxPrivacy}</p>
      </form>
    </div>
  );
}

function MyCode({ code }: { code: string }) {
  const t = useT();
  const toast = useUi((s) => s.showToast);
  const copyLink = async () => {
    const link = await call("social:inviteLink");
    if (link) await call("clipboard:write", link);
    toast(link ? t.inviteLinkCopied : t.serverOffline);
  };
  return (
    <div className="flex flex-col gap-1.5">
      <button type="button" onClick={() => void call("clipboard:write", code).then(() => toast(t.codeCopied))} title={t.copyCode} className="flex w-full items-center gap-2 rounded-md bg-white/[0.04] px-3 py-2 text-left text-xs text-muted hover:bg-white/[0.07]">
        {t.yourCode}
        <b className="font-type text-sm font-semibold tracking-wider text-text">{code}</b>
        <Icon name="copy" size={14} className="ml-auto" />
      </button>
      <button type="button" onClick={() => void copyLink()} title={t.inviteLinkHint} className="flex w-full items-center gap-2 rounded-md bg-white/[0.04] px-3 py-2 text-left text-xs text-muted hover:bg-white/[0.07] hover:text-text">
        <Icon name="link" size={14} />
        {t.copyInviteLink}
      </button>
    </div>
  );
}

/** Opened by a friend's link: their code, added with one press (or not). */
function LinkedFriend({ onFriends }: { onFriends: (f: Friends) => void }) {
  const t = useT();
  const code = useSocial((s) => s.linked);
  const joined = useSocial((s) => !!s.status?.profile);
  const toast = useUi((s) => s.showToast);
  const [busy, setBusy] = useState(false);
  if (!code) return null;
  const done = () => useSocial.setState({ linked: null });
  const add = async () => {
    setBusy(true);
    try {
      onFriends(await call("social:addFriend", code));
      toast(t.friendRequestSent(code));
      done();
    } catch (err) {
      toast(errText(err, t.serverOffline));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div role="status" className="mb-3 rounded-md border border-[var(--s-line,var(--edge))] bg-white/[0.04] p-3 text-sm text-text">
      <p>{joined ? t.linkedFriendAsk(code) : t.linkedFriendJoinFirst(code)}</p>
      <div className="mt-2 flex gap-2">
        {joined && (
          <button type="button" disabled={busy} onClick={() => void add()} className="s-btn pri">
            {t.add}
          </button>
        )}
        <button type="button" onClick={done} className="s-btn">
          {t.notNow}
        </button>
      </div>
    </div>
  );
}

function AddFriend({ onFriends }: { onFriends: (f: Friends) => void }) {
  const t = useT();
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!code.trim()) return;
    setBusy(true);
    setError("");
    try {
      onFriends(await call("social:addFriend", code.trim()));
      setCode("");
    } catch (err) {
      setError(errText(err, t.serverOffline));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form onSubmit={submit} data-keys-own>
      <div className="flex gap-1.5">
        <label className="field sketch sketch-thin paper-fill flex min-w-0 flex-1 rounded-md">
          <input value={code} onChange={(e) => setCode(e.target.value.toUpperCase())} maxLength={16} placeholder="SKY-XXXXX" aria-label={t.friendCode} className="min-w-0 flex-1 bg-transparent px-2.5 py-1.5 font-type text-sm tracking-wider text-text placeholder:text-muted/50" />
        </label>
        <button type="submit" disabled={busy || !code.trim()} title={t.addFriend} className="sketch sketch-thin flex items-center gap-1 rounded-md px-2.5 text-sm text-text disabled:opacity-50">
          <Icon name="plus" size={15} />
          {t.add}
        </button>
      </div>
      {error && <p className="mt-1.5 text-xs text-blood">{error}</p>}
    </form>
  );
}

function People({ hiddenOnMobile }: { hiddenOnMobile: boolean }) {
  const t = useT();
  const status = useSocial((s) => s.status);
  const friends = useSocial((s) => s.friends);
  const unread = useSocial((s) => s.unread);
  const now = useSocial((s) => s.now);
  const open = useSocial((s) => s.open);
  const openChat = useSocial((s) => s.openChat);
  const setFriends = useSocial((s) => s.setFriends);
  const act = (p: Promise<Friends>) => void p.then(setFriends).catch(() => undefined);

  return (
    <section className={`panel min-h-0 w-full flex-1 flex-col overflow-hidden rounded-md md:w-[300px] md:flex-none md:shrink-0 ${hiddenOnMobile ? "hidden md:flex" : "flex"}`}>
      <div className="flex items-center justify-between px-4 pb-2 pt-4">
        <h1 className="display-heading text-2xl text-text">{t.inbox.toLowerCase()}</h1>
      </div>
      <div className="space-y-2 px-3">
        <LinkedFriend onFriends={setFriends} />
        <MyCode code={status!.profile!.code} />
        <AddFriend onFriends={setFriends} />
      </div>
      <div className="mt-3 min-h-0 flex-1 overflow-y-auto px-1.5 pb-3">
        {!!friends?.incoming.length && <div className="px-2.5 pb-1 pt-2 font-type text-[0.65rem] uppercase tracking-[0.18em] text-muted">{t.requests}</div>}
        {friends?.incoming.map((r) => (
          <div key={r.code} className="flex items-center gap-2.5 rounded-md px-2.5 py-2">
            <Avatar name={r.name} code={r.code} size={30} />
            <span className="min-w-0 flex-1">
              <span className="block truncate text-sm text-text">{r.name || r.code}</span>
              <span className="block truncate font-type text-[0.7rem] text-muted">{r.code}</span>
            </span>
            <button type="button" onClick={() => act(call("social:accept", r.code))} className="marker-fill rounded-md px-2 py-1 text-xs font-semibold">
              {t.accept}
            </button>
            <IconButton icon="close" size={14} label={t.decline} onClick={() => act(call("social:removeFriend", r.code))} className="!h-7 !w-7" />
          </div>
        ))}
        {!!friends?.friends.length && <div className="px-2.5 pb-1 pt-2 font-type text-[0.65rem] uppercase tracking-[0.18em] text-muted">{t.friends}</div>}
        {friends?.friends.map((f) => {
          const live = now[f.code];
          const n = unread[f.code] ?? 0;
          return (
            <button
              key={f.code}
              type="button"
              onClick={() => openChat(f.code)}
              aria-current={open === f.code ? "true" : undefined}
              className={`flex w-full items-center gap-2.5 rounded-md px-2.5 py-2 text-left transition-colors ${open === f.code ? "bg-[var(--row-hover)]" : "hover:bg-[var(--row-hover)]"}`}
            >
              <Avatar name={f.name} code={f.code} size={34} live={!!live} />
              <span className="min-w-0 flex-1">
                <span className={`block truncate text-sm ${n ? "font-semibold text-text" : "text-text"}`}>{f.name || f.code}</span>
                <span className="flex items-center gap-1.5 truncate text-xs text-muted">
                  {live ? (
                    <>
                      <Eq />
                      <span className="truncate">{live.title}</span>
                    </>
                  ) : (
                    <span className="font-type text-[0.7rem]">{f.code}</span>
                  )}
                </span>
              </span>
              {n > 0 && <span className="grid h-[18px] min-w-[18px] place-items-center rounded-full bg-glow px-1 font-type text-[0.65rem] font-semibold text-on-glow">{n}</span>}
            </button>
          );
        })}
        {!!friends?.outgoing.length && <div className="px-2.5 pb-1 pt-2 font-type text-[0.65rem] uppercase tracking-[0.18em] text-muted">{t.waiting}</div>}
        {friends?.outgoing.map((r) => (
          <div key={r.code} className="flex items-center gap-2.5 rounded-md px-2.5 py-1.5 text-muted">
            <Avatar name={r.name} code={r.code} size={26} />
            <span className="min-w-0 flex-1 truncate text-sm">{r.name || r.code}</span>
            <button type="button" onClick={() => act(call("social:removeFriend", r.code))} className="text-xs hover:text-text">
              {t.cancel}
            </button>
          </div>
        ))}
        {friends && !friends.friends.length && !friends.incoming.length && <p className="px-3 pt-4 text-sm leading-relaxed text-muted">{t.noFriendsHint}</p>}
      </div>
    </section>
  );
}

const STATE_ICON = { heard: "check", liked: "heart", queued: "queue", saved: "playlists" } as const;

/** A playlist from a friend's computer: play it, or keep it as one of mine. */
function PlaylistBubble({ m }: { m: Message & { playlist: NonNullable<Message["playlist"]> } }) {
  const t = useT();
  const toast = useUi((s) => s.showToast);
  const state = useSocial((s) => (m.mine ? (s.states[m.id] ?? m.state) : m.state));
  const [saved, setSaved] = useState(m.state === "saved");
  const save = async () => {
    try {
      await saveSharedPlaylist(m);
      setSaved(true);
      toast(t.playlistSaved);
    } catch {
      toast(t.playlistFailed);
    }
  };
  return (
    <div className={`flex ${m.mine ? "justify-end" : "justify-start"}`}>
      <div className={`group flex w-[min(30rem,94%)] min-w-0 items-center gap-2 rounded-lg p-2 md:gap-3 md:pr-3 ${m.mine ? "bg-white/[0.07]" : "bg-white/[0.035]"}`}>
        <button type="button" onClick={() => void playSharedPlaylist(m).catch(() => toast(t.trackGone))} aria-label={t.playAll} className="relative shrink-0">
          <Cover url={m.track.artworkUrl} size={46} />
          <span className="absolute inset-0 grid place-items-center rounded-[5px] bg-black/45 text-white opacity-0 transition-opacity group-hover:opacity-100">
            <Icon name="play" size={16} />
          </span>
        </button>
        <span className="min-w-0 flex-1">
          <span className="block truncate text-sm font-medium text-text">{m.playlist.title}</span>
          <span className="flex items-center gap-1 truncate text-xs text-muted">
            <Icon name="playlists" size={12} />
            {t.sharedPlaylist(m.playlist.ids.length)}
          </span>
        </span>
        {!m.mine && (
          <button type="button" disabled={saved} onClick={() => void save()} aria-label={saved ? t.savedShort : t.save} className="s-btn shrink-0 max-md:!h-11 max-md:!w-11 max-md:!px-0">
            {saved ? <Icon name="check" size={13} /> : <Icon name="plus" size={13} />}
            <span className="max-md:hidden">{saved ? t.savedShort : t.save}</span>
          </button>
        )}
        <span className="flex flex-col items-end gap-1 font-type text-[0.65rem] text-muted">
          {when(m.sent)}
          {m.mine && state && (
            <span title={t.messageState[state]} className="text-glow">
              <Icon name={STATE_ICON[state]} size={12} filled={state === "liked"} />
            </span>
          )}
        </span>
      </div>
    </div>
  );
}

function Bubble({ m, onPlay, playing }: { m: Message; onPlay: () => void; playing: boolean }) {
  const t = useT();
  const state = useSocial((s) => (m.mine ? (s.states[m.id] ?? m.state) : m.state));
  return (
    <div className={`flex ${m.mine ? "justify-end" : "justify-start"}`}>
      <button
        type="button"
        onClick={onPlay}
        className={`group flex w-[min(26rem,92%)] min-w-0 items-center gap-2 rounded-lg p-2 md:gap-3 md:pr-3 text-left transition-colors ${m.mine ? "bg-white/[0.07] hover:bg-white/[0.1]" : "bg-white/[0.035] hover:bg-white/[0.07]"} ${playing ? "ring-1 ring-glow/60" : ""}`}
      >
        <span className="relative">
          <Cover url={m.track.artworkUrl} size={46} />
          <span className="absolute inset-0 grid place-items-center rounded-[5px] bg-black/45 text-white opacity-0 transition-opacity group-hover:opacity-100">
            <Icon name={playing ? "pause" : "play"} size={16} />
          </span>
        </span>
        <span className="min-w-0 flex-1">
          <span className={`block truncate text-sm font-medium ${playing ? "text-glow" : "text-text"}`}>{m.track.title}</span>
          <span className="block truncate text-xs text-muted">
            {m.track.artist} · <span className="font-type tabular-nums">{duration(m.track.durationMs)}</span>
          </span>
        </span>
        <span className="flex flex-col items-end gap-1 font-type text-[0.65rem] text-muted">
          {when(m.sent)}
          {m.mine && state && (
            <span title={t.messageState[state]} className="text-glow">
              <Icon name={STATE_ICON[state]} size={12} filled={state === "liked"} />
            </span>
          )}
        </span>
      </button>
    </div>
  );
}

function Chat({ code }: { code: string }) {
  const t = useT();
  const friend = useSocial((s) => s.friends?.friends.find((f) => f.code === code));
  const live = useSocial((s) => s.now[code]);
  const allInvites = useSocial((s) => s.invites);
  const inRoom = useRoom((s) => s.room?.id);
  // this friend's invitations to a listening room (not the one I'm in)
  const invites = useMemo(() => allInvites.filter((i) => i.by === code && i.room !== inRoom), [allInvites, code, inRoom]);
  const arrived = useSocial((s) => s.arrived);
  const setFriends = useSocial((s) => s.setFriends);
  const openChat = useSocial((s) => s.openChat);
  const toast = useUi((s) => s.showToast);
  const currentId = usePlayer((s) => s.queue[s.index]?.id ?? null);
  const [messages, setMessages] = useState<Message[] | null>(null);
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const box = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let alive = true;
    call("social:chat", code)
      .then((m) => alive && setMessages(m))
      .catch(() => alive && setFailed(true));
    void call("social:seen", code).catch(() => undefined);
    return () => {
      alive = false;
    };
  }, [code, attempt]);

  // tracks that arrive while the conversation is open join it
  const all = useMemo(() => {
    if (!messages) return null;
    const merged = new Map(messages.map((m) => [m.id, m]));
    for (const m of arrived) if (m.from === code && !merged.has(m.id)) merged.set(m.id, m);
    return [...merged.values()].sort((a, b) => a.id - b.id);
  }, [messages, arrived, code]);

  useEffect(() => {
    const el = box.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [all?.length]);

  const play = (i: number) => {
    if (!all) return;
    // the tracks from here on (playlists play on their own)
    const list = all.slice(i).filter((m) => !m.playlist);
    playShared(
      list.map((m) => m.track),
      0,
      list.filter((m) => !m.mine).slice(0, 1).map((m) => m.id),
    ).catch(() => toast(t.trackGone));
  };

  if (!friend) return null;
  const fromThem = all?.filter((m) => !m.mine && !m.playlist) ?? [];

  return (
    <section className="inbox-chat panel flex min-h-0 w-full min-w-0 flex-1 flex-col overflow-hidden rounded-md">
      <header className="flex shrink-0 items-center gap-1 border-b border-white/[0.06] p-1 md:gap-3 md:px-4 md:py-3">
        <IconButton
          icon="back"
          size={18}
          label={t.back}
          onClick={() => openChat(null)}
          className="!h-11 !w-11 shrink-0 text-text md:hidden"
        />
        <Avatar name={friend.name} code={friend.code} size={36} live={!!live} />
        <div className="min-w-0 flex-1">
          <div className="truncate font-semibold text-text" title={friend.name}>{friend.name || friend.code}</div>
          <div className="flex items-center gap-1.5 truncate text-xs text-muted">
            {live ? (
              <>
                <Eq />
                {t.listeningTo(live.title, live.artist)}
              </>
            ) : (
              <span className="font-type">{friend.code}</span>
            )}
          </div>
        </div>
        {fromThem.length > 1 && (
          <button
            type="button"
            onClick={() => void playShared(fromThem.map((m) => m.track), 0).catch(() => toast(t.trackGone))}
            aria-label={`${t.playAll} (${fromThem.length})`}
            className="sketch sketch-thin flex shrink-0 items-center gap-1.5 rounded-md px-2 py-1.5 text-sm text-text max-md:min-h-11 md:px-3"
          >
            <Icon name="play" size={14} />
            <span className="max-md:hidden">{t.playAll}</span><span className="font-type text-xs text-muted">{fromThem.length}</span>
          </button>
        )}
        <IconButton
          icon="close"
          size={15}
          label={t.removeFriend}
          className="max-md:!h-11 max-md:!w-11"
          onClick={async () => {
            if (!(await ask(t.removeFriendConfirm(friend.name || friend.code), t.remove, true))) return;
            void call("social:removeFriend", code).then((f) => {
              setFriends(f);
              openChat(null);
            });
          }}
        />
      </header>
      <div ref={box} className="min-h-0 flex-1 space-y-2 overflow-y-auto overscroll-contain p-2 md:p-4">
        {invites.map((inv) => (
          <InviteCard key={`${inv.room}:${inv.at}`} inv={inv} />
        ))}
        {messages === null && !failed && <p className="text-sm text-muted">{t.loadingMore}</p>}
        {failed && (
          <div role="status" className="flex flex-wrap items-center gap-2 text-sm text-muted">
            <span>{t.serverOffline}</span>
            <button type="button" onClick={() => { setFailed(false); setAttempt((n) => n + 1); }} className="s-btn">{t.retry}</button>
          </div>
        )}
        {all?.length === 0 && <p className="pt-10 text-center text-sm text-muted">{t.chatEmpty}</p>}
        {all?.map((m, i) => (m.playlist ? <PlaylistBubble key={m.id} m={{ ...m, playlist: m.playlist }} /> : <Bubble key={m.id} m={m} playing={currentId === m.track.id} onPlay={() => play(i)} />))}
      </div>
      <p className="border-t border-white/[0.06] px-4 py-2.5 text-xs text-muted [@media(max-height:480px)]:hidden">{t.chatHint}</p>
    </section>
  );
}

const NARROW_QUERY = "(max-width: 767px)";

function subscribeNarrow(listener: () => void): () => void {
  const mql = window.matchMedia(NARROW_QUERY);
  mql.addEventListener("change", listener);
  return () => mql.removeEventListener("change", listener);
}

function getNarrow(): boolean {
  return window.matchMedia(NARROW_QUERY).matches;
}

/** The track messenger: friends on the left, the tracks you sent each other on the right. */
export default function Inbox() {
  const t = useT();
  const status = useSocial((s) => s.status);
  const open = useSocial((s) => s.open);
  const friends = useSocial((s) => s.friends);
  const openChat = useSocial((s) => s.openChat);
  const failed = useSocial((s) => s.refreshFailed);
  const profileCode = status?.profile?.code;
  const isNarrow = useSyncExternalStore(subscribeNarrow, getNarrow, () => false);

  useEffect(() => {
    ensureSocial();
  }, []);
  useEffect(() => {
    if (profileCode) void call("social:poll").catch(() => undefined);
  }, [profileCode]);
  // on desktop, pick the first friend when nothing is open; on phones keep the friends list as the landing view
  useEffect(() => {
    if (!isNarrow && !open && friends?.friends.length) openChat(friends.friends[0]!.code);
  }, [isNarrow, open, friends, openChat]);

  const activeCode = open && friends?.friends.some((f) => f.code === open) ? open : null;
  useEffect(() => {
    if (isNarrow && activeCode) return registerBackHandler(10, () => openChat(null));
  }, [activeCode, isNarrow, openChat]);

  if (!status || (status.profile ? !friends : failed)) {
    return (
      <div role="status" className="flex h-full flex-col items-center justify-center gap-3 p-5 text-center text-sm text-muted">
        {failed ? t.serverOffline : t.loadingMore}
        {failed && <button type="button" className="s-btn min-h-11" onClick={() => void refreshSocial()}>{t.retry}</button>}
      </div>
    );
  }
  if (!status.available) return <EmptyState caption={t.inboxUnavailable} />;
  if (!status.profile) return <Join />;

  return (
    <div className="flex h-full min-h-0 flex-col gap-3 px-3 pb-3 pt-3 md:flex-row">
      <People hiddenOnMobile={!!activeCode} />
      {activeCode ? (
        <Chat key={activeCode} code={activeCode} />
      ) : (
        <section className="panel hidden min-w-0 flex-1 place-items-center rounded-md px-8 text-center text-sm text-muted md:grid">{t.inboxNoChat}</section>
      )}
    </div>
  );
}
