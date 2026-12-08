import { randomBytes } from "node:crypto";
import { join } from "node:path";
import { app } from "electron";
import { PREFS_DEFAULTS, type LocalTheme, type Look } from "@shared/ipc";
import { ScError } from "./soundcloud";
import { JsonFile } from "./store/json-file";
import { backgroundExists, cloneBackground, dropBackgrounds, setProtectedBackgrounds } from "./system/background";

/**
 * Saved appearance presets on this computer (up to 10): each theme with a custom image/GIF/video owns its own
 * background copy in userData/backgrounds so changing the active background never overwrites or deletes it.
 */
export const MAX_LOCAL_THEMES = 10;

let file: JsonFile<{ themes: LocalTheme[] }> | null = null;
const store = () => (file ??= new JsonFile(join(app.getPath("userData"), "local-themes.json"), { themes: [] as LocalTheme[] }));

function writeThemes(next: LocalTheme[]) {
  const s = store();
  s.patch({ themes: next });
  s.flush();
}

const HEX_COLOR = /^#[0-9a-f]{6}$/i;
const STEAM_ID = /^\d{5,15}$/;
const WORKSHOP_ID = /^[A-Za-z0-9_-]{6,32}$/;
const BG_KINDS = new Set(["liquid", "cover", "file", "none"]);
const BG_TYPES = new Set(["image", "video", ""]);
const BG_SOURCES = new Set(["local", "steam", "workshop", ""]);

function clampInt(n: unknown, min: number, max: number, fallback: number): number {
  return typeof n === "number" && Number.isFinite(n) ? Math.min(max, Math.max(min, Math.round(n))) : fallback;
}

function cleanLook(raw: Look): Look {
  const d = PREFS_DEFAULTS.look;
  const bg = BG_KINDS.has(raw.bg) ? raw.bg : d.bg;
  const bgFileType = BG_TYPES.has(raw.bgFileType) ? raw.bgFileType : "";
  const bgSource = raw.bgSource && BG_SOURCES.has(raw.bgSource) ? raw.bgSource : "";
  const steamWorkshopId = typeof raw.steamWorkshopId === "string" && STEAM_ID.test(raw.steamWorkshopId) ? raw.steamWorkshopId : "";
  const accent = typeof raw.accent === "string" && HEX_COLOR.test(raw.accent) ? raw.accent : "";
  const surface = typeof raw.surface === "string" && HEX_COLOR.test(raw.surface) ? raw.surface : "";
  return {
    design: "studio",
    bg,
    bgFile: typeof raw.bgFile === "string" ? raw.bgFile : "",
    bgFileType,
    bgSource,
    steamWorkshopId,
    bgBlur: clampInt(raw.bgBlur, 0, 40, d.bgBlur),
    bgDim: clampInt(raw.bgDim, 0, 100, d.bgDim),
    bgReact: clampInt(raw.bgReact, 0, 100, d.bgReact),
    panelOpacity: clampInt(raw.panelOpacity, 10, 100, d.panelOpacity),
    panelBlur: clampInt(raw.panelBlur, 0, 60, d.panelBlur),
    lite: Boolean(raw.lite),
    accent,
    surface,
  };
}

/** Loads saved local themes from disk and protects their backgrounds (and the active one) from cleanup. */
export function initLocalThemes(getActiveBgFile: () => string) {
  file = null;
  store();
  setProtectedBackgrounds(() => {
    const s = new Set<string>();
    const cur = getActiveBgFile();
    if (cur) s.add(cur);
    for (const t of listLocalThemes()) if (t.look.bgFile) s.add(t.look.bgFile);
    return s;
  });
}

/** All saved local themes, newest first. */
export function listLocalThemes(): LocalTheme[] {
  const list = store().get().themes;
  return Array.isArray(list) ? list.map((t) => ({ ...t, look: cleanLook(t.look) })) : [];
}

/** Saves a new local theme or updates an existing one by id, cloning any custom background file for it. */
export function saveLocalTheme(input: { id?: string; name: string; look: Look; workshopId?: string }): LocalTheme[] {
  const name = input.name.trim();
  if (!name || name.length > 40) throw new Error("Theme name must be 1 to 40 characters");

  const themes = listLocalThemes();
  const existing = input.id ? themes.find((t) => t.id === input.id) : undefined;
  if (input.id && !existing) throw new ScError("not_found", "Local theme not found");
  if (!existing && themes.length >= MAX_LOCAL_THEMES) {
    throw new Error(`You can save up to ${MAX_LOCAL_THEMES} local themes`);
  }

  const look = cleanLook(input.look);
  if (look.bg === "file") {
    if (!look.bgFile) {
      look.bg = "liquid";
      look.bgFileType = "";
      look.bgSource = "";
      look.steamWorkshopId = "";
    } else if (!(existing && existing.look.bgFile === look.bgFile && backgroundExists(look.bgFile))) {
      const cloned = cloneBackground(look.bgFile);
      if (cloned) {
        look.bgFile = cloned;
      } else {
        look.bg = "liquid";
        look.bgFile = "";
        look.bgFileType = "";
        look.bgSource = "";
        look.steamWorkshopId = "";
      }
    }
  } else {
    look.bgFile = "";
    look.bgFileType = "";
    look.bgSource = "";
    look.steamWorkshopId = "";
  }

  const now = Date.now();
  const workshopId =
    input.workshopId !== undefined
      ? WORKSHOP_ID.test(input.workshopId)
        ? input.workshopId
        : undefined
      : existing?.workshopId;
  const saved: LocalTheme = {
    id: existing?.id ?? randomBytes(8).toString("hex"),
    name,
    look,
    created: existing?.created ?? now,
    updated: now,
    ...(workshopId ? { workshopId } : {}),
  };

  const next = existing ? themes.map((t) => (t.id === existing.id ? saved : t)) : [saved, ...themes];
  writeThemes(next);
  dropBackgrounds();
  return listLocalThemes();
}

/** Deletes a saved local theme and cleans up any background file no longer referenced. */
export function deleteLocalTheme(id: string): LocalTheme[] {
  const themes = listLocalThemes();
  if (!themes.some((t) => t.id === id)) throw new ScError("not_found", "Local theme not found");
  const next = themes.filter((t) => t.id !== id);
  writeThemes(next);
  dropBackgrounds();
  return listLocalThemes();
}

/** Returns a clean copy of a saved local theme's look, falling back to liquid if its background file is missing. */
export function applyLocalTheme(id: string): Look {
  const theme = listLocalThemes().find((t) => t.id === id);
  if (!theme) throw new ScError("not_found", "Local theme not found");
  const look = cleanLook(theme.look);
  if (look.bg === "file" && (!look.bgFile || !backgroundExists(look.bgFile))) {
    look.bg = "liquid";
    look.bgFile = "";
    look.bgFileType = "";
    look.bgSource = "";
    look.steamWorkshopId = "";
  }
  return look;
}
