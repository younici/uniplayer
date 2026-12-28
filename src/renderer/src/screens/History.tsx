import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import TrackList from "@/components/tracks/TrackList";
import Icon from "@/components/ui/Icon";
import { Screen, ScreenTitle } from "@/components/ui/Screen";
import { EmptyState } from "@/components/ui/States";
import Tabs from "@/components/ui/Tabs";
import { PaperButton } from "@/components/ui/Buttons";
import { useT } from "@/i18n";
import { ask } from "@/state/dialog";
import { useSettings } from "@/state/settings";
import { useUi } from "@/state/ui";
import { useNav } from "@/state/nav";
import { call, on } from "@/lib/sky";
import { artwork, type ListeningHistory } from "@shared/types";
import { startStation } from "@/lib/stations";

const SOURCE = { kind: "static" } as const;
type TabKind = "tracks" | "playlists" | "stations";

/** What was played in this app, newest first (tracks, playlists, and stations). */
export default function History() {
  const t = useT();
  const toast = useUi((s) => s.showToast);
  const go = useNav((s) => s.go);
  const client = useQueryClient();
  const fallbackTracks = useSettings((s) => s.history);

  const [tab, setTab] = useState<TabKind>("tracks");
  const [busyStation, setBusyStation] = useState<number | null>(null);

  const q = useQuery({
    queryKey: ["history"],
    queryFn: () => call("history:get"),
    networkMode: "always",
  });

  useEffect(() => {
    return on("history:changed", (h) => {
      client.setQueryData(["history"], h);
    });
  }, [client]);

  const history: ListeningHistory = q.data ?? {
    tracks: fallbackTracks.map((tr) => ({ track: tr, at: 0 })),
    playlists: [],
    stations: [],
  };

  const tracks = history.tracks.map((item) => item.track);
  const playlists = history.playlists;
  const stations = history.stations;

  const hasItems = tab === "tracks" ? tracks.length > 0 : tab === "playlists" ? playlists.length > 0 : stations.length > 0;

  const clearCurrent = async () => {
    const yes = await ask(t.historyClearConfirm, t.historyClear, true);
    if (!yes) return;
    try {
      await call("history:clear", tab);
      if (tab === "tracks") useSettings.getState().save({ history: [] });
      void client.invalidateQueries({ queryKey: ["history"] });
      toast(t.historyCleared);
    } catch (err) {
      toast(err instanceof Error && err.message ? err.message : t.serverOffline);
    }
  };

  const handleStartStation = (seed: import("@shared/types").Track) => {
    setBusyStation(seed.id);
    startStation(seed)
      .catch(() => toast(t.stationFailed))
      .finally(() => setBusyStation(null));
  };

  const options: [TabKind, string][] = [
    ["tracks", t.historyTracks],
    ["playlists", t.historyPlaylists],
    ["stations", t.historyStations],
  ];

  return (
    <Screen label={t.history}>
      <div className="mb-4 flex items-center justify-between">
        <ScreenTitle>{t.history.toLowerCase()}</ScreenTitle>
        {hasItems && (
          <PaperButton onClick={() => void clearCurrent()}>
            {t.historyClear}
          </PaperButton>
        )}
      </div>

      <Tabs options={options} value={tab} onChange={setTab} className="mb-6" />

      {tab === "tracks" && (
        tracks.length ? <TrackList tracks={tracks} source={SOURCE} label={t.history} /> : <EmptyState caption={t.emptyHistory} />
      )}

      {tab === "playlists" && (
        playlists.length ? (
          <div className="grid grid-cols-[repeat(auto-fill,minmax(160px,1fr))] gap-x-5 gap-y-7">
            {playlists.map((p) => (
              <button
                key={`${p.id}-${p.at}`}
                type="button"
                onClick={() => go({ name: "playlist", id: p.id })}
                className="paper-fill group relative flex flex-col gap-2 rounded-md p-2.5 pb-3 text-left transition-transform duration-200 hover:-translate-y-0.5"
              >
                <div className="aspect-square w-full overflow-hidden rounded-sm bg-[var(--sky)]">
                  {p.artworkUrl ? (
                    <img src={artwork(p.artworkUrl, "t300x300") ?? undefined} alt="" loading="lazy" className="h-full w-full object-cover" />
                  ) : (
                    <span className="stipple-night block h-full w-full" />
                  )}
                </div>
                <div className="min-w-0 px-0.5">
                  <div className="line-clamp-2 text-[0.95rem] font-medium leading-snug text-text">{p.title}</div>
                  <div className="mt-1 truncate font-type text-xs text-muted">
                    {p.isAlbum ? `${t.album} · ` : ""}
                    {p.userName} · {t.tracks(p.trackCount)}
                  </div>
                </div>
              </button>
            ))}
          </div>
        ) : (
          <EmptyState caption={t.emptyHistoryPlaylists} />
        )
      )}

      {tab === "stations" && (
        stations.length ? (
          <div className="grid grid-cols-[repeat(auto-fill,minmax(160px,1fr))] gap-x-5 gap-y-7">
            {stations.map((s) => (
              <button
                key={`${s.seed.id}-${s.at}`}
                type="button"
                onClick={() => handleStartStation(s.seed)}
                disabled={busyStation !== null}
                className="group min-w-0 text-left disabled:opacity-70"
              >
                <span className="relative block aspect-square overflow-hidden rounded-md bg-[var(--paper)] shadow-[0_10px_24px_rgba(0,0,0,0.35)]">
                  {s.seed.artworkUrl ? (
                    <img src={artwork(s.seed.artworkUrl, "t300x300") ?? undefined} alt="" loading="lazy" className="h-full w-full scale-110 object-cover blur-[2px] brightness-75" draggable={false} />
                  ) : (
                    <span className="stipple-night block h-full w-full" />
                  )}
                  <span className="absolute inset-0 grid place-items-center">
                    <span className="grid h-12 w-12 place-items-center rounded-full bg-black/45 text-white backdrop-blur-sm">
                      <Icon name="radio" size={22} />
                    </span>
                  </span>
                  {busyStation === s.seed.id && (
                    <span className="absolute inset-x-0 bottom-0 bg-black/60 py-1 text-center font-type text-[0.7rem] text-white">{t.loadingMore}</span>
                  )}
                </span>
                <span className="mt-2 block truncate text-sm font-semibold text-text">{t.stationOf(s.seed.title)}</span>
                <span className="block truncate text-xs text-muted">{t.basedOn(s.seed.artist)}</span>
              </button>
            ))}
          </div>
        ) : (
          <EmptyState caption={t.emptyHistoryStations} />
        )
      )}
    </Screen>
  );
}
