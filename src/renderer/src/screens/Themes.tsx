import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState, type FormEvent } from "react";
import type { LocalTheme } from "@shared/ipc";
import Appearance from "@/components/settings/Appearance";
import { MarkerButton, PaperButton } from "@/components/ui/Buttons";
import Icon from "@/components/ui/Icon";
import { Screen } from "@/components/ui/Screen";
import { EmptyState, ErrorState, Loading } from "@/components/ui/States";
import { useT } from "@/i18n";
import { bgUrl } from "@/lib/look";
import { call } from "@/lib/sky";
import { ask } from "@/state/dialog";
import { useNav } from "@/state/nav";
import { useSettings } from "@/state/settings";
import { useUi } from "@/state/ui";

const MAX_LOCAL_THEMES = 10;

function ThemeCard({
  theme,
  busy,
  onApply,
  onUpdate,
  onDelete,
}: {
  theme: LocalTheme;
  busy: boolean;
  onApply: () => void;
  onUpdate: () => void;
  onDelete: () => void;
}) {
  const t = useT();
  const hasFile = theme.look.bg === "file" && !!theme.look.bgFile;
  const hex = (v: string | undefined, fallback: string) => (v && /^#[0-9a-f]{6}$/i.test(v) ? v : fallback);
  const surface = hex(theme.look.surface, "#14121d");
  const accent = hex(theme.look.accent, "#b2a0e6");
  const isSteam = theme.look.bgSource === "steam" || !!theme.look.steamWorkshopId;

  return (
    <div className="settings-card flex flex-col overflow-hidden rounded-lg border border-[var(--card-edge)] bg-[var(--card)] shadow-[4px_6px_0_rgba(0,0,0,0.35)]">
      <div className="relative aspect-[16/10] w-full overflow-hidden bg-white/[0.04]">
        {hasFile ? (
          theme.look.bgFileType === "video" ? (
            <video src={bgUrl(theme.look.bgFile)} muted loop autoPlay playsInline className="h-full w-full object-cover" />
          ) : (
            <img src={bgUrl(theme.look.bgFile)} alt="" loading="lazy" decoding="async" draggable={false} className="h-full w-full object-cover" />
          )
        ) : (
          <div
            className="h-full w-full"
            style={{
              background: `radial-gradient(circle at 75% 25%, ${accent}66, transparent 62%), linear-gradient(135deg, ${surface}, #0b0a10)`,
            }}
          />
        )}
        <div className="absolute left-2 top-2 flex flex-wrap gap-1">
          {isSteam && (
            <span className="rounded-[4px] bg-black/65 px-1.5 py-0.5 font-type text-[0.6rem] uppercase tracking-wider text-white/90">
              {t.themeBadgeSteam}
            </span>
          )}
          {theme.workshopId && (
            <span className="rounded-[4px] bg-black/65 px-1.5 py-0.5 font-type text-[0.6rem] uppercase tracking-wider text-white/90">
              {t.themeBadgeWorkshop}
            </span>
          )}
        </div>
      </div>
      <div className="flex flex-1 flex-col gap-2.5 p-3.5">
        <div className="flex items-center gap-2">
          <span className="min-w-0 flex-1 truncate text-sm font-semibold text-text">{theme.name}</span>
          {theme.look.accent && <i className="h-3 w-3 shrink-0 rounded-full border border-white/20" style={{ background: theme.look.accent }} />}
        </div>
        <div className="flex flex-wrap gap-1.5 font-type text-[0.65rem] uppercase tracking-wider text-muted">
          <span className="rounded-[4px] bg-white/[0.06] px-1.5 py-0.5">{t.themeBlurShort(theme.look.bgBlur)}</span>
          <span className="rounded-[4px] bg-white/[0.06] px-1.5 py-0.5">{t.themeOpacityShort(theme.look.panelOpacity)}</span>
        </div>
        <div className="mt-auto flex flex-wrap items-center gap-1.5 pt-1">
          <button type="button" disabled={busy} onClick={onApply} className="marker-fill sketch sketch-thin rounded-md px-3 py-1 text-xs font-semibold disabled:opacity-50">
            {t.applyTheme}
          </button>
          <button type="button" disabled={busy} onClick={onUpdate} className="paper-fill sketch sketch-thin rounded-md px-2.5 py-1 text-xs text-text disabled:opacity-50">
            {t.themeUpdate}
          </button>
          <button type="button" disabled={busy} onClick={onDelete} className="ml-auto rounded-md px-2 py-1 text-xs text-muted hover:text-blood disabled:opacity-50">
            {t.delete}
          </button>
        </div>
      </div>
    </div>
  );
}

/** Local themes on this computer (up to 10): save, switch, update, delete, and customize appearance below. */
export default function Themes() {
  const t = useT();
  const client = useQueryClient();
  const toast = useUi((s) => s.showToast);
  const prefs = useSettings((s) => s.prefs);
  const setPref = useSettings((s) => s.setPref);

  const q = useQuery({
    queryKey: ["local-themes"],
    queryFn: () => call("themes:list"),
  });

  const [name, setName] = useState("");
  const [busyId, setBusyId] = useState<string | null>(null);

  const themes = q.data ?? [];
  const atLimit = themes.length >= MAX_LOCAL_THEMES;

  const saveNew = async (e: FormEvent) => {
    e.preventDefault();
    const trimmed = name.trim();
    if (!trimmed || atLimit || busyId) return;
    setBusyId("__save__");
    try {
      const updated = await call("themes:save", { name: trimmed, look: prefs.look });
      client.setQueryData(["local-themes"], updated);
      setName("");
      toast(t.themeSaved(trimmed));
    } catch (err) {
      toast(err instanceof Error ? err.message : t.errUnknown);
    } finally {
      setBusyId(null);
    }
  };

  const apply = async (theme: LocalTheme) => {
    setBusyId(theme.id);
    try {
      const look = await call("themes:apply", theme.id);
      setPref("look", look);
      toast(t.themeApplied(theme.name));
    } catch (err) {
      toast(err instanceof Error ? err.message : t.themeFailed);
    } finally {
      setBusyId(null);
    }
  };

  const update = async (theme: LocalTheme) => {
    setBusyId(theme.id);
    try {
      const updated = await call("themes:save", { id: theme.id, name: theme.name, look: prefs.look });
      client.setQueryData(["local-themes"], updated);
      toast(t.themeUpdated(theme.name));
    } catch (err) {
      toast(err instanceof Error ? err.message : t.errUnknown);
    } finally {
      setBusyId(null);
    }
  };

  const remove = async (theme: LocalTheme) => {
    if (!(await ask(t.themeDeleteConfirm(theme.name), t.delete, true))) return;
    setBusyId(theme.id);
    try {
      const updated = await call("themes:delete", theme.id);
      client.setQueryData(["local-themes"], updated);
      toast(t.themeDeleted);
    } catch (err) {
      toast(err instanceof Error ? err.message : t.errUnknown);
    } finally {
      setBusyId(null);
    }
  };

  return (
    <Screen label={t.themes}>
      <header className="mb-5 flex flex-wrap items-end gap-4">
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-3">
            <h1 className="display-heading -rotate-1 text-5xl leading-none text-text">{t.themes.toLowerCase()}</h1>
            <span className="paper-fill sketch sketch-thin rounded-md px-2.5 py-0.5 font-type text-xs text-muted">
              {themes.length} / {MAX_LOCAL_THEMES}
            </span>
          </div>
          <p className="mt-2 text-sm text-muted">{t.themesHint}</p>
        </div>
        <PaperButton onClick={() => useNav.getState().open("workshop", { name: "workshop" })}>
          <Icon name="brush" size={16} />
          {t.themesOpenWorkshop}
        </PaperButton>
      </header>

      <form onSubmit={(e) => void saveNew(e)} className="mb-6 flex max-w-2xl flex-wrap items-center gap-2">
        <label className="field sketch sketch-thin paper-fill flex min-w-52 flex-1 rounded-md" data-keys-own>
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            maxLength={40}
            disabled={atLimit || busyId !== null}
            placeholder={t.themeSaveNamePlaceholder}
            aria-label={t.themeSaveNamePlaceholder}
            className="min-w-0 flex-1 bg-transparent px-3 py-2 text-sm text-text placeholder:text-muted/70 disabled:opacity-50"
          />
        </label>
        <MarkerButton type="submit" disabled={!name.trim() || atLimit || busyId !== null}>
          {t.themeSaveCurrent}
        </MarkerButton>
      </form>
      {atLimit && (
        <div className="mb-5 max-w-2xl rounded-md border border-white/10 bg-white/[0.04] px-3.5 py-2.5 text-sm text-text/90">
          {t.themesLimitHint}
        </div>
      )}

      {q.isPending ? (
        <Loading />
      ) : q.isError ? (
        <ErrorState error={q.error} onRetry={() => void q.refetch()} />
      ) : !themes.length ? (
        <div className="mb-8">
          <EmptyState caption={t.themesEmpty} />
        </div>
      ) : (
        <div className="mb-10 grid grid-cols-[repeat(auto-fill,minmax(230px,1fr))] gap-5">
          {themes.map((th) => (
            <ThemeCard
              key={th.id}
              theme={th}
              busy={busyId !== null}
              onApply={() => void apply(th)}
              onUpdate={() => void update(th)}
              onDelete={() => void remove(th)}
            />
          ))}
        </div>
      )}

      <Appearance />
    </Screen>
  );
}
