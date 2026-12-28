import { QueryClient, useInfiniteQuery, useQuery } from "@tanstack/react-query";
import type { Page, Playlist, Track, User } from "@shared/types";
import type { SearchKind } from "@shared/provider";
import { call, SkyError } from "@/lib/sky";
import { useAuth } from "@/state/auth";

export const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      staleTime: 60_000,
      gcTime: 10 * 60_000,
      // Electron focus changes all the time (I alt-tab to After Effects): never refetch on that
      refetchOnWindowFocus: false,
      refetchOnReconnect: false,
      // main already retries network hiccups and waits out 429s; one more try here only for unknown failures
      retry: (count, err) => count < 1 && err instanceof SkyError && err.code === "unknown",
    },
  },
});

type Cursor = string | null;
const pages = { initialPageParam: null as Cursor, getNextPageParam: <T,>(last: Page<T>) => last.next };

export const useLikes = (userId: number | "me", enabled = true) =>
  useInfiniteQuery({
    queryKey: ["likes", userId],
    queryFn: ({ pageParam }) => (userId === "me" ? call("data:likes", pageParam) : call("data:userLikes", userId, pageParam)),
    enabled,
    networkMode: userId === "me" ? "always" : "online",
    ...pages,
  });

export const useFeed = (enabled: boolean) =>
  useInfiniteQuery({
    queryKey: ["feed"],
    enabled,
    queryFn: ({ pageParam }) => call("data:feed", pageParam),
    ...pages,
  });

export const useUserTracks = (userId: number) =>
  useInfiniteQuery({
    queryKey: ["userTracks", userId],
    queryFn: ({ pageParam }) => call("data:userTracks", userId, pageParam),
    ...pages,
  });

/** Reads the local library even offline and reloads the remote pages when the account changes. */
export function usePlaylists(userId: number | "me", enabled = true) {
  const account = useAuth((s) => (userId === "me" ? s.status?.user?.id ?? s.status?.mode : undefined));
  return useInfiniteQuery({
    queryKey: ["playlists", userId, account],
    queryFn: ({ pageParam }) => (userId === "me" ? call("data:playlists", pageParam) : call("data:userPlaylists", userId, pageParam)),
    enabled,
    networkMode: userId === "me" ? "always" : "online",
    refetchOnReconnect: userId === "me" ? "always" : false,
    ...pages,
  });
}

export const useFollowings = (userId: number | "me", enabled = true) =>
  useInfiniteQuery({
    queryKey: ["followings", userId],
    queryFn: ({ pageParam }) => call("data:followings", userId, pageParam),
    enabled,
    ...pages,
  });

export const usePlaylist = (id: string) => useQuery({ queryKey: ["playlist", id], queryFn: () => call("data:playlist", id), networkMode: "always" });

export const usePlaylistTracks = (id: string) =>
  useInfiniteQuery({
    queryKey: ["playlistTracks", id],
    queryFn: ({ pageParam }) => call("data:playlistTracks", id, pageParam),
    networkMode: "always",
    ...pages,
  });

export const useUser = (id: number) => useQuery({ queryKey: ["user", id], queryFn: () => call("data:user", id), staleTime: 5 * 60_000 });

type SearchResults = { tracks: Track; playlists: Playlist; users: User };

/** Pages the SoundCloud catalog using the active result type. */
export const useSearch = <Kind extends SearchKind>(query: string, kind: Kind, enabled: boolean) => {
  const trimmed = query.trim();
  return useInfiniteQuery({
    queryKey: ["search", kind, trimmed],
    queryFn: async ({ pageParam }) => (await call("data:search", trimmed, kind, pageParam)) as Page<SearchResults[Kind]>,
    enabled: enabled && trimmed.length >= 2,
    ...pages,
  });
};

/** The same on-device track list backs the library and local search. */
export const useLocalTracks = (enabled = true) =>
  useQuery({ queryKey: localTrackKey, queryFn: () => call("local:list"), enabled, networkMode: "always" });

export const localTrackKey = ["local-tracks"] as const;

/** Returns SoundCloud's suggestions for the current catalog query. */
export const useSearchSuggestions = (query: string, enabled: boolean) => {
  const trimmed = query.trim();
  return useQuery({
    queryKey: ["searchSuggestions", trimmed],
    queryFn: () => call("data:suggest", trimmed),
    enabled: enabled && trimmed.length >= 2,
    staleTime: 5 * 60_000,
    retry: false,
  });
};

export const useTrackDetails = (id: number) => useQuery({ queryKey: ["track", id], queryFn: () => call("data:trackDetails", id), staleTime: 5 * 60_000 });

export const useRelated = (id: number) => useQuery({ queryKey: ["related", id], queryFn: () => call("data:related", id), staleTime: 10 * 60_000 });

export const useAlternatives = (id: number, enabled: boolean) =>
  useQuery({ queryKey: ["alternatives", id], queryFn: () => call("data:alternatives", id), enabled, staleTime: 30 * 60_000, retry: false });

export const useWaveform = (url: string | null) =>
  useQuery({
    queryKey: ["waveform", url],
    queryFn: () => call("data:waveform", url!),
    enabled: !!url,
    staleTime: Infinity,
    gcTime: 30 * 60_000,
    retry: false,
  });

export type { Playlist, Track, User };
