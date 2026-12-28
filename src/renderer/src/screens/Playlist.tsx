import { useEffect, useMemo, useRef, useState } from "react";
import { artwork, type QueueSource } from "@shared/types";
import { usePlaylist, usePlaylistTracks } from "@/api/queries";
import PlaylistEditor from "@/components/playlists/PlaylistEditor";
import OfflineDownloadButton, { OfflineBadge } from "@/components/playlists/OfflineDownloadButton";
import ListFilter, { useListFilter } from "@/components/tracks/ListFilter";
import TrackList from "@/components/tracks/TrackList";
import { MarkerButton, PaperButton } from "@/components/ui/Buttons";
import Icon from "@/components/ui/Icon";
import { Screen } from "@/components/ui/Screen";
import { EmptyState, ErrorState, Loading } from "@/components/ui/States";
import { useT } from "@/i18n";
import { ask } from "@/state/dialog";
import { duration } from "@/lib/format";
import { useVisibleTracks } from "@/lib/hidden";
import { call } from "@/lib/sky";
import { togglePin } from "@/lib/links";
import { canEdit, copyPlaylist, deletePlaylist, isLocal, usePlaylistLike } from "@/lib/playlists";
import { useUi } from "@/state/ui";
import { useNav } from "@/state/nav";
import { useSettings } from "@/state/settings";
import { canPlay, player, usePlayer } from "@/state/player";
import { room, useRoom } from "@/state/room";
import { useSocial } from "@/state/social";
import { formatBytes, useOffline } from "@/state/offline";

export default function Playlist({ id }: { id: string }) {
  const t = useT();
  const go = useNav((s) => s.go);
  const meta = usePlaylist(id);
  const q = usePlaylistTracks(id);
  const tracks = useMemo(() => q.data?.pages.flatMap((p) => p.items) ?? [], [q.data]);
  const cursor = q.data?.pages[q.data.pages.length - 1]?.next ?? null;
  const source = useMemo<QueueSource>(() => ({ kind: "playlist", playlistId: id, cursor }), [id, cursor]);
  const hasMore = !!q.hasNextPage && !q.isFetchNextPageError;
  const f = useListFilter(`playlist:${id}`, tracks, source, { hasMore, loadingMore: q.isFetchingNextPage, loadMore: () => void q.fetchNextPage() });
  const visible = useVisibleTracks(f.tracks);
  const offlineEntry = useOffline((s) => s.byPlaylistId[id]);
  const p = meta.data ?? offlineEntry?.playlist;
  const pinned = useSettings((s) => s.pinnedPlaylists.some((x) => x.id === id));
  const firstPlayable = visible.findIndex(canPlay);
  const toast = useUi((s) => s.showToast);
  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState(false);
  const local = isLocal(id);
  const own = canEdit(p);
  const like = usePlaylistLike(local ? undefined : p);
  const toggleLike = async () => {
    try {
      const now = await like.toggle();
      toast(now ? (p?.isAlbum ? t.albumLiked : t.playlistLiked) : t.playlistUnliked);
    } catch {
      toast(t.playlistFailed);
    }
  };
  const joined = useSocial((s) => !!s.status?.profile);
  // in a listening room, not hosting it: the whole list can be suggested to the host
  const member = useRoom((s) => !!s.room && s.room.host !== s.me);
  const openSendPlaylist = useSocial((s) => s.openSendPlaylist);
  const playingSource = usePlayer((s) => s.source);
  const playingIndex = usePlayer((s) => s.index);
  const isPlayingThis = playingIndex >= 0 && playingSource.kind === "playlist" && playingSource.playlistId === id;
  const recordedForId = useRef<string | null>(null);

  useEffect(() => {
    if (!isPlayingThis) {
      recordedForId.current = null;
      return;
    }
    if (!p || recordedForId.current === id) return;
    recordedForId.current = id;
    void call("history:recordPlaylist", {
      id: p.id,
      title: p.title,
      artworkUrl: p.artworkUrl,
      userName: p.user.username,
      trackCount: p.trackCount,
      isAlbum: p.isAlbum,
      permalinkUrl: p.permalinkUrl,
    }).catch(() => undefined);
  }, [id, p, isPlayingThis]);

  const copy = async () => {
    if (!p) return;
    setBusy(true);
    try {
      const { made, existed } = await copyPlaylist(p);
      const first = made[0];
      if (!first) throw new Error("nothing copied");
      toast(existed ? t.copiedBefore : made.length > 1 ? t.copiedParts(made.length) : t.copiedPlaylist(first.title));
      go({ name: "playlist", id: first.id });
    } catch {
      toast(t.playlistFailed);
    } finally {
      setBusy(false);
    }
  };
  const remove = async () => {
    if (!p || !(await ask(t.deletePlaylistConfirm(p.title), t.delete, true))) return;
    setBusy(true);
    try {
      await deletePlaylist(id);
      toast(t.playlistDeleted);
      go({ name: "playlists" });
    } catch {
      toast(t.playlistFailed);
      setBusy(false);
    }
  };

  return (
    <Screen label={p?.title ?? t.playlist}>
      {meta.isError && !p ? (
        <ErrorState error={meta.error} onRetry={() => void meta.refetch()} />
      ) : (
        <header className="mb-6 flex flex-col items-start gap-4 sm:flex-row sm:items-end sm:gap-6">
          <div className="h-36 w-36 shrink-0 overflow-hidden rounded-lg bg-[var(--sky)] shadow-[0_12px_32px_rgba(0,0,0,0.4)] sm:h-44 sm:w-44">
            {p?.artworkUrl && <img src={artwork(p.artworkUrl, "t500x500") ?? undefined} alt="" className="h-full w-full object-cover" draggable={false} />}
          </div>
          <div className="min-w-0 max-w-full pb-1">
            <div className="text-xs uppercase tracking-wider text-muted">
              {p?.isAlbum ? t.album : t.playlist}
              {p?.isAlbum && p.releaseDate && <span> · {new Date(p.releaseDate).getFullYear()}</span>}
              {p?.genre && <span> · {p.genre}</span>}
            </div>
            <h1 className="my-1 line-clamp-2 min-h-[2.5rem] text-2xl font-semibold leading-tight tracking-[-0.02em] text-text sm:text-3xl">{p?.title}</h1>
            {p && (
              <div className="flex flex-wrap items-center gap-x-2 font-type text-sm text-muted">
                {local ? (
                  <span>{t.onThisComputer}</span>
                ) : (
                  <button type="button" className="hover:text-text hover:underline" onClick={() => go({ name: "profile", userId: p.user.id })}>
                    {p.user.username}
                  </button>
                )}
                <span>·</span>
                <span>{t.tracks(p.trackCount)}</span>
                {p.durationMs > 0 && (
                  <>
                    <span>·</span>
                    <span>{duration(p.durationMs)}</span>
                  </>
                )}
                {offlineEntry?.status === "downloaded" && offlineEntry.bytes > 0 && (
                  <>
                    <span>·</span>
                    <span className="inline-flex items-center gap-1.5 text-text/90" title={t.offlineDownloaded}>
                      <OfflineBadge size={14} />
                      <span>{formatBytes(offlineEntry.bytes)}</span>
                    </span>
                  </>
                )}
              </div>
            )}
            <div className="mt-4 flex flex-wrap gap-2 sm:gap-3">
              <MarkerButton disabled={firstPlayable < 0} onClick={() => player.playFrom(visible, firstPlayable, f.source)}>
                <Icon name="play" size={18} /> {t.playAll}
              </MarkerButton>
              <PaperButton disabled={firstPlayable < 0} onClick={() => player.shuffleFrom(visible, f.source)}>
                <Icon name="shuffle" size={18} /> {t.shuffleAll}
              </PaperButton>
              {p && !local && (
                <PaperButton aria-pressed={like.liked} title={like.liked ? t.unlike : t.like} onClick={() => void toggleLike()}>
                  <Icon name="heart" size={16} filled={like.liked} /> {like.liked ? t.liked : t.like}
                </PaperButton>
              )}
              {p && (
                <PaperButton aria-pressed={pinned} onClick={() => togglePin(p)}>
                  {pinned ? t.unpin : t.pin}
                </PaperButton>
              )}
              {p && <OfflineDownloadButton playlist={p} trackCount={p.trackCount || tracks.length} />}
              {own && !editing && (
                <PaperButton disabled={busy} onClick={() => setEditing(true)}>
                  <Icon name="brush" size={16} /> {t.editPlaylist}
                </PaperButton>
              )}
              {p && !own && (
                <PaperButton disabled={busy || !p.trackCount} onClick={() => void copy()}>
                  <Icon name="copy" size={16} /> {t.copyToMine}
                </PaperButton>
              )}
              {member && !editing && (
                <PaperButton disabled={firstPlayable < 0} onClick={() => void room.suggestList(visible, f.source).catch(() => toast(t.roomFailed))}>
                  <Icon name="users" size={16} /> {t.roomSuggestList}
                </PaperButton>
              )}
              {p && local && joined && !editing && (
                <PaperButton disabled={!p.trackCount} onClick={() => openSendPlaylist(p)}>
                  <Icon name="send" size={16} /> {t.sendToFriends}
                </PaperButton>
              )}
              {own && !editing && (
                <PaperButton danger disabled={busy} onClick={() => void remove()}>
                  {t.deletePlaylist}
                </PaperButton>
              )}
              {p?.permalinkUrl && (
                <PaperButton aria-label={t.openOnSoundCloud} title={t.openOnSoundCloud} onClick={() => void call("shell:open", p.permalinkUrl)}>
                  <Icon name="external" size={18} />
                </PaperButton>
              )}
            </div>
          </div>
        </header>
      )}
      {editing && p ? (
        <PlaylistEditor playlist={p} onDone={() => setEditing(false)} />
      ) : q.isPending ? (
        <Loading />
      ) : q.isError && !tracks.length ? (
        <ErrorState error={q.error} onRetry={() => void q.refetch()} />
      ) : !tracks.length && !hasMore ? (
        <EmptyState caption={own ? t.playlistEmpty : t.emptyPlaylists} />
      ) : (
        <>
          <ListFilter f={f} count={visible.length} playlist />
          {visible.length || (!f.active && hasMore) ? (
            <TrackList tracks={visible} source={f.source} hasMore={!f.active && hasMore} loadingMore={q.isFetchingNextPage} onLoadMore={() => void q.fetchNextPage()} label={p?.title ?? t.playlist} />
          ) : (
            <EmptyState caption={f.loadingAll ? t.loadingAll : t.nothingFound} />
          )}
          {q.isFetchNextPageError && <ErrorState compact error={q.error} onRetry={() => void q.fetchNextPage()} />}
        </>
      )}
    </Screen>
  );
}
