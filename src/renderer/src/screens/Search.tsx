import { useEffect, useId, useMemo } from "react";
import { useSearchSuggestions } from "@/api/queries";
import { CatalogPlaylists, CatalogTracks, CatalogUsers, SearchLibrary } from "@/components/search/SearchResults";
import Icon from "@/components/ui/Icon";
import { Screen, ScreenTitle } from "@/components/ui/Screen";
import { EmptyState } from "@/components/ui/States";
import Tabs from "@/components/ui/Tabs";
import { useT } from "@/i18n";
import { looksLikeLink } from "@/lib/links";
import { useSettings } from "@/state/settings";
import { useViewState } from "@/state/viewState";

type SearchTab = "tracks" | "playlists" | "albums" | "users" | "library";

/** Catalog and on-device library search backed by the title bar search box. */
export default function Search() {
  const t = useT();
  const panelId = useId();
  const [text, setText] = useViewState("text", "");
  const [query, setQuery] = useViewState("query", "");
  const [tab, setTab] = useViewState<SearchTab>("tab", "tracks");
  const trimmed = query.trim();

  const history = useSettings((s) => s.searchHistory);
  const saveSettings = useSettings((s) => s.save);

  const suggestions = useSearchSuggestions(trimmed, tab !== "library" && !looksLikeLink(text));
  const chips = useMemo(() => {
    const clean = trimmed.toLowerCase();
    return (suggestions.data ?? []).filter((item) => item.trim().toLowerCase() !== clean).slice(0, 6);
  }, [suggestions.data, trimmed]);

  // Focus the title bar search input when arriving on Search with an empty query.
  useEffect(() => {
    if (!trimmed) {
      document.querySelector<HTMLInputElement>("input[data-titlebar-search], [data-titlebar-search] input")?.focus();
    }
    // Run only on mount so typing doesn't pull focus unexpectedly.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (looksLikeLink(text)) return;
    const next = text.trim();
    const timer = window.setTimeout(() => setQuery(next), next ? 350 : 0);
    return () => window.clearTimeout(timer);
  }, [text, setQuery]);

  const pick = (h: string) => {
    setText(h);
    setQuery(h.trim());
  };

  const tabs: [SearchTab, string][] = [
    ["tracks", t.tracksTab],
    ["playlists", t.playlists],
    ["albums", t.albums],
    ["users", t.profiles],
    ["library", t.library],
  ];

  const switchToLibrary = () => setTab("library");

  return (
    <Screen label={t.search}>
      <ScreenTitle>{t.search}</ScreenTitle>
      <Tabs options={tabs} value={tab} onChange={setTab} label={t.search} className="mb-4" panelId={panelId} />
      <div id={panelId} role="tabpanel" aria-labelledby={`${panelId}-${tab}`} tabIndex={0}>
        {trimmed.length < 2 && !text.trim() && history.length > 0 ? (
          <section aria-label={t.recentSearches} className="max-w-xl">
            <div className="mb-2 flex items-center justify-between">
              <h2 className="text-xs font-medium uppercase tracking-wider text-muted">{t.recentSearches}</h2>
              <button type="button" onClick={() => saveSettings({ searchHistory: [] })} className="text-xs text-muted underline-offset-2 hover:text-text hover:underline">
                {t.clearHistory}
              </button>
            </div>
            <ul className="flex flex-col">
              {history.map((h) => (
                <li key={h} className="group flex items-center gap-2 rounded-md hover:bg-[var(--row-hover)]">
                  <button type="button" onClick={() => pick(h)} className="flex min-w-0 flex-1 items-center gap-2.5 px-2 py-1.5 text-left text-text">
                    <Icon name="history" size={16} className="shrink-0 text-muted" />
                    <span className="truncate">{h}</span>
                  </button>
                  <button
                    type="button"
                    aria-label={`${t.removeFromHistory}: ${h}`}
                    title={t.removeFromHistory}
                    onClick={() => saveSettings({ searchHistory: history.filter((x) => x !== h) })}
                    className="mr-1 grid h-7 w-7 place-items-center rounded-full text-muted opacity-0 hover:text-text focus-visible:opacity-100 group-hover:opacity-100"
                  >
                    <Icon name="close" size={13} />
                  </button>
                </li>
              ))}
            </ul>
          </section>
        ) : trimmed.length < 2 ? (
          <EmptyState caption={t.emptySearch} />
        ) : (
          <>
            {tab !== "library" && chips.length > 0 && (
              <div className="mb-4 flex flex-wrap gap-2">
                {chips.map((item) => (
                  <button
                    key={item}
                    type="button"
                    onClick={() => pick(item)}
                    className="rounded-full border border-[var(--card-edge)] bg-[var(--card)] px-3 py-1 text-xs text-muted transition-colors hover:text-text"
                  >
                    {item}
                  </button>
                ))}
              </div>
            )}
            {tab === "tracks" ? (
              <CatalogTracks query={trimmed} genre="" length="any" onLibrary={switchToLibrary} />
            ) : tab === "playlists" ? (
              <CatalogPlaylists query={trimmed} albums={false} onLibrary={switchToLibrary} />
            ) : tab === "albums" ? (
              <CatalogPlaylists query={trimmed} albums={true} onLibrary={switchToLibrary} />
            ) : tab === "users" ? (
              <CatalogUsers query={trimmed} onLibrary={switchToLibrary} />
            ) : (
              <SearchLibrary query={trimmed} genre="" length="any" />
            )}
          </>
        )}
      </div>
    </Screen>
  );
}
