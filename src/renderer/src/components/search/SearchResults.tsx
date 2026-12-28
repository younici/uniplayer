import { useEffect, useMemo } from "react";
import { artwork, type Playlist, type QueueSource, type Track } from "@shared/types";
import { useLocalTracks, usePlaylists, useSearch } from "@/api/queries";
import PlaylistGrid from "@/components/playlists/PlaylistGrid";
import TrackList from "@/components/tracks/TrackList";
import { PaperButton } from "@/components/ui/Buttons";
import { EmptyState, ErrorState, Loading } from "@/components/ui/States";
import { numberLocale, useT } from "@/i18n";
import { useVisibleTracks } from "@/lib/hidden";
import { errorCode } from "@/lib/sky";
import { useNav } from "@/state/nav";
import { mergePlaylistsWithOffline, useOffline } from "@/state/offline";
import { useSettings } from "@/state/settings";

const HISTORY_LIMIT = 12;
const STATIC_SOURCE = { kind: "static" } as const;
const fold = (value: string) => value.toLowerCase().replace(/ё/g, "е").normalize("NFKD").replace(/\p{Mark}/gu, "");
const matchesWords = (text: string, words: readonly string[]) => {
  const haystack = fold(text);
  return words.every((word) => haystack.includes(word));
};

export type SearchDuration = "any" | "short" | "medium" | "long";
interface TrackFilters {
  genre: string;
  length: SearchDuration;
}
interface CatalogProps {
  query: string;
  onLibrary: () => void;
}

function matchesTracks(track: Track, { genre, length }: TrackFilters) {
  if (genre && !fold(track.genre ?? "").includes(genre)) return false;
  switch (length) {
    case "short": return track.durationMs > 0 && track.durationMs < 180_000;
    case "medium": return track.durationMs >= 180_000 && track.durationMs <= 360_000;
    case "long": return track.durationMs > 360_000;
    default: return true;
  }
}

function useRecordSearch(query: string, found: boolean) {
  useEffect(() => {
    const clean = query.trim();
    if (!found || clean.length < 2) return;
    const { searchHistory, save } = useSettings.getState();
    const term = clean.toLowerCase();
    if (searchHistory[0]?.toLowerCase() === term) return;
    save({ searchHistory: [clean, ...searchHistory.filter((h) => h.toLowerCase() !== term)].slice(0, HISTORY_LIMIT) });
  }, [found, query]);
}

function CatalogStatus({ fetching, error, retry, onLibrary }: { fetching: "fetching" | "paused" | "idle"; error: unknown; retry: () => void; onLibrary: () => void }) {
  const t = useT();
  if (fetching === "paused" || (error && errorCode(error) === "offline")) {
    return <EmptyState caption={t.searchOffline} action={<PaperButton onClick={onLibrary}>{t.searchLibrary}</PaperButton>} />;
  }
  if (error) return <ErrorState error={error} onRetry={retry} />;
  return <Loading />;
}

function MoreResults({ loading, onClick }: { loading: boolean; onClick: () => void }) {
  const t = useT();
  return <div className="mt-4 flex justify-center"><PaperButton onClick={onClick} disabled={loading}>{loading ? t.loadingMore : t.showMore}</PaperButton></div>;
}

/** Plays regular search results from their catalog source and keeps filtered playback local to the shown results. */
export function CatalogTracks({ query, genre, length, onLibrary }: CatalogProps & TrackFilters) {
  const t = useT();
  const q = useSearch(query, "tracks", true);
  const normalizedGenre = fold(genre.trim());
  const filtered = normalizedGenre.length > 0 || length !== "any";
  const tracks = useVisibleTracks(useMemo(
    () => q.data?.pages.flatMap((page) => page.items).filter((track) => matchesTracks(track, { genre: normalizedGenre, length })) ?? [],
    [q.data, normalizedGenre, length],
  ));
  const cursor = q.data?.pages.at(-1)?.next ?? null;
  const source = useMemo<QueueSource>(() => filtered ? STATIC_SOURCE : { kind: "search", query, cursor }, [filtered, query, cursor]);
  const loadMore = () => void q.fetchNextPage();
  useRecordSearch(query, tracks.length > 0);
  if (!q.data) return <CatalogStatus fetching={q.fetchStatus} error={q.error} retry={() => void q.refetch()} onLibrary={onLibrary} />;
  const hasMore = !!q.hasNextPage && !q.isFetchNextPageError && q.fetchStatus !== "paused";
  return (
    <>
      {tracks.length || (!filtered && hasMore) ? (
        <TrackList tracks={tracks} source={source} hasMore={!filtered && hasMore} loadingMore={!filtered && q.isFetchingNextPage} onLoadMore={loadMore} label={t.tracksTab} />
      ) : !hasMore ? (
        <EmptyState caption={t.noResults} />
      ) : null}
      {filtered && hasMore && <MoreResults loading={q.isFetchingNextPage} onClick={loadMore} />}
      {q.isFetchNextPageError && <ErrorState compact error={q.error} onRetry={loadMore} />}
    </>
  );
}

/** Searches the catalog's playlist endpoint, including album-only results on the Albums tab. */
export function CatalogPlaylists({ query, albums, onLibrary }: CatalogProps & { albums: boolean }) {
  const t = useT();
  const q = useSearch(query, "playlists", true);
  const playlists = useMemo(
    () => q.data?.pages.flatMap((page) => page.items).filter((playlist) => playlist.isAlbum === albums) ?? [],
    [q.data, albums],
  );
  const loadMore = () => void q.fetchNextPage();
  useRecordSearch(query, playlists.length > 0);
  if (!q.data) return <CatalogStatus fetching={q.fetchStatus} error={q.error} retry={() => void q.refetch()} onLibrary={onLibrary} />;
  const hasMore = !!q.hasNextPage && !q.isFetchNextPageError && q.fetchStatus !== "paused";
  return (
    <>
      {playlists.length || hasMore ? (
        <PlaylistGrid playlists={playlists} hasMore={hasMore} loadingMore={q.isFetchingNextPage} onLoadMore={loadMore} />
      ) : (
        <EmptyState caption={t.noResults} />
      )}
      {q.isFetchNextPageError && <ErrorState compact error={q.error} onRetry={loadMore} />}
    </>
  );
}

/** Opens user profiles from a paginated grid of matching SoundCloud accounts. */
export function CatalogUsers({ query, onLibrary }: CatalogProps) {
  const t = useT();
  const go = useNav((s) => s.go);
  const q = useSearch(query, "users", true);
  const users = q.data?.pages.flatMap((page) => page.items) ?? [];
  const loadMore = () => void q.fetchNextPage();
  useRecordSearch(query, users.length > 0);
  if (!q.data) return <CatalogStatus fetching={q.fetchStatus} error={q.error} retry={() => void q.refetch()} onLibrary={onLibrary} />;
  const hasMore = !!q.hasNextPage && !q.isFetchNextPageError && q.fetchStatus !== "paused";
  return (
    <>
      {users.length ? (
        <div className="grid grid-cols-[repeat(auto-fill,minmax(112px,1fr))] gap-4 sm:grid-cols-[repeat(auto-fill,minmax(140px,1fr))]">
          {users.map((user) => (
            <button key={user.id} type="button" onClick={() => go({ name: "profile", userId: user.id })} className="group min-w-0 text-center">
              <span className="mx-auto block aspect-square w-full max-w-36 overflow-hidden rounded-full bg-[var(--paper)]">
                {user.avatarUrl ? <img alt="" src={artwork(user.avatarUrl, "t300x300") ?? undefined} className="h-full w-full object-cover" loading="lazy" /> : <span className="stipple-night block h-full w-full" />}
              </span>
              <span className="mt-2 block truncate text-sm font-semibold text-text">{user.username}</span>
              {user.followers !== null && <span className="block truncate text-xs text-muted">{t.followers(user.followers.toLocaleString(numberLocale()))}</span>}
            </button>
          ))}
        </div>
      ) : !hasMore ? (
        <EmptyState caption={t.noResults} />
      ) : null}
      {hasMore && <MoreResults loading={q.isFetchingNextPage} onClick={loadMore} />}
      {q.isFetchNextPageError && <ErrorState compact error={q.error} onRetry={loadMore} />}
    </>
  );
}

/** Searches on-device files and library playlists, including downloads, without requiring an active connection. */
export function SearchLibrary({ query, genre, length }: Pick<CatalogProps, "query"> & TrackFilters) {
  const t = useT();
  const local = useLocalTracks();
  const library = usePlaylists("me");
  const downloaded = useOffline((s) => s.playlists);
  const words = useMemo(() => fold(query).split(/\s+/).filter(Boolean), [query]);
  const normalizedGenre = fold(genre.trim());
  const matchedTracks = useMemo(
    () =>
      (local.data ?? []).filter(
        (track) => matchesWords(`${track.title} ${track.artist} ${track.user.username}`, words) && matchesTracks(track, { genre: normalizedGenre, length }),
      ),
    [local.data, words, normalizedGenre, length],
  );
  const tracks = useVisibleTracks(matchedTracks);
  const playlists: Playlist[] = useMemo(
    () =>
      mergePlaylistsWithOffline(library.data?.pages.flatMap((page) => page.items) ?? [], downloaded).filter((playlist) =>
        matchesWords(`${playlist.title} ${playlist.user.username}`, words),
      ),
    [library.data, downloaded, words],
  );
  const hasResults = tracks.length > 0 || playlists.length > 0;
  useRecordSearch(query, hasResults);
  if (!hasResults && (local.isPending || library.isPending)) return <Loading />;
  const hasMore = !!library.hasNextPage && !library.isFetchNextPageError;
  const loadMore = () => void library.fetchNextPage();
  return (
    <>
      {tracks.length > 0 && (
        <section aria-label={t.localMusic} className="mb-6">
          <h2 className="mb-2 text-sm font-semibold text-text">{t.localMusic}</h2>
          <TrackList tracks={tracks} source={STATIC_SOURCE} label={t.localMusic} />
        </section>
      )}
      {playlists.length > 0 && (
        <section aria-label={t.playlists}>
          <h2 className="mb-2 text-sm font-semibold text-text">{t.playlists}</h2>
          <PlaylistGrid playlists={playlists} hasMore={false} loadingMore={false} onLoadMore={loadMore} />
        </section>
      )}
      {!hasResults && !hasMore && <EmptyState caption={t.noResults} />}
      {local.isError && <ErrorState compact error={local.error} onRetry={() => void local.refetch()} />}
      {library.isError && <ErrorState compact error={library.error} onRetry={() => void (library.isFetchNextPageError ? library.fetchNextPage() : library.refetch())} />}
      {hasMore && <MoreResults loading={library.isFetchingNextPage} onClick={loadMore} />}
    </>
  );
}
