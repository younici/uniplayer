/** Scoring algorithm version used by Autopilot ranking (`v2` legacy baseline vs `v3` rebalanced). */
export type AutopilotScoringVersion = "v2" | "v3";

/** Playback outcome recorded against an Autopilot-queued track. */
export type AutopilotOutcome = "skip<25s" | "completed" | "liked" | "disliked";

/** Candidate pool source that produced an Autopilot or station pick. */
export type AutopilotPickSource = "catalog" | "search" | "related" | "trackStation" | "likes" | "offline";

/** Component-level score breakdown captured when an Autopilot candidate is selected. */
export interface AutopilotScoreBreakdown {
  rrf: number;
  coOccurrence: number;
  playability: number;
  genreTag: number;
  duration: number;
  engagement: number;
  modeBonus: number;
  scriptPenalty: number;
  popularityPenalty: number;
  skipPenalty: number;
  softArtistPenalty?: number;
  artistBoost: number;
  total: number;
}

/** One entry in the local Autopilot outcome telemetry ring buffer. */
export interface AutopilotTelemetryEntry {
  trackId: number;
  scoringVersion: AutopilotScoringVersion;
  seedIds: number[];
  breakdown: AutopilotScoreBreakdown;
  genreFamily: string | null;
  addedAt: number;
  outcome?: AutopilotOutcome;
  source?: AutopilotPickSource;
  stationDeviationReason?: string | null;
}

/** Aggregated counts and fast-skip rate for one scoring version. */
export interface AutopilotVersionSummary {
  total: number;
  resolved: number;
  unresolved: number;
  outcomes: Record<AutopilotOutcome, number>;
  fastSkipRate: number;
}

/** Side-by-side summary comparing `v2` and `v3` Autopilot outcomes. */
export interface AutopilotTelemetrySummary {
  v2: AutopilotVersionSummary;
  v3: AutopilotVersionSummary;
}

export const TELEMETRY_STORAGE_KEY = "uniplayer:autopilot-telemetry";
export const SCORING_STORAGE_KEY = "uniplayer:autopilot-scoring";
export const TELEMETRY_MAX_ENTRIES = 200;

let memoryEntries: AutopilotTelemetryEntry[] | null = null;
let memoryScoringVersion: AutopilotScoringVersion | null = null;

interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

function getStorage(): StorageLike | null {
  try {
    const candidate = (globalThis as { localStorage?: unknown }).localStorage;
    if (
      candidate &&
      typeof candidate === "object" &&
      typeof (candidate as StorageLike).getItem === "function" &&
      typeof (candidate as StorageLike).setItem === "function" &&
      typeof (candidate as StorageLike).removeItem === "function"
    ) {
      return candidate as StorageLike;
    }
  } catch {
    // Accessing `localStorage` can throw in sandboxed or restricted environments.
  }
  return null;
}

/** Returns a zeroed score breakdown for callers or fallback picks without component details. */
export function emptyAutopilotBreakdown(): AutopilotScoreBreakdown {
  return {
    rrf: 0,
    coOccurrence: 0,
    playability: 0,
    genreTag: 0,
    duration: 0,
    engagement: 0,
    modeBonus: 0,
    scriptPenalty: 0,
    popularityPenalty: 0,
    skipPenalty: 0,
    softArtistPenalty: 0,
    artistBoost: 0,
    total: 0,
  };
}

function isScoringVersion(value: unknown): value is AutopilotScoringVersion {
  return value === "v2" || value === "v3";
}

function isOutcome(value: unknown): value is AutopilotOutcome {
  return value === "skip<25s" || value === "completed" || value === "liked" || value === "disliked";
}

function isPickSource(value: unknown): value is AutopilotPickSource {
  return (
    value === "catalog" ||
    value === "search" ||
    value === "related" ||
    value === "trackStation" ||
    value === "likes" ||
    value === "offline"
  );
}

function sanitizeBreakdown(raw: unknown): AutopilotScoreBreakdown {
  const empty = emptyAutopilotBreakdown();
  if (!raw || typeof raw !== "object") return empty;
  const obj = raw as Record<string, unknown>;
  const num = (k: keyof AutopilotScoreBreakdown) => {
    const val = obj[k];
    return typeof val === "number" && Number.isFinite(val) ? val : 0;
  };
  return {
    rrf: num("rrf"),
    coOccurrence: num("coOccurrence"),
    playability: num("playability"),
    genreTag: num("genreTag"),
    duration: num("duration"),
    engagement: num("engagement"),
    modeBonus: num("modeBonus"),
    scriptPenalty: num("scriptPenalty"),
    popularityPenalty: num("popularityPenalty"),
    skipPenalty: num("skipPenalty"),
    softArtistPenalty: num("softArtistPenalty"),
    artistBoost: num("artistBoost"),
    total: num("total"),
  };
}

function sanitizeEntry(raw: unknown): AutopilotTelemetryEntry | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  if (typeof obj.trackId !== "number" || !Number.isFinite(obj.trackId)) return null;
  if (!isScoringVersion(obj.scoringVersion)) return null;
  const seedIds = Array.isArray(obj.seedIds)
    ? obj.seedIds.filter((id): id is number => typeof id === "number" && Number.isFinite(id))
    : [];
  const genreFamily = typeof obj.genreFamily === "string" ? obj.genreFamily : null;
  const addedAt = typeof obj.addedAt === "number" && Number.isFinite(obj.addedAt) ? obj.addedAt : 0;
  const entry: AutopilotTelemetryEntry = {
    trackId: obj.trackId,
    scoringVersion: obj.scoringVersion,
    seedIds,
    breakdown: sanitizeBreakdown(obj.breakdown),
    genreFamily,
    addedAt,
  };
  if (isOutcome(obj.outcome)) entry.outcome = obj.outcome;
  if (isPickSource(obj.source)) entry.source = obj.source;
  if (typeof obj.stationDeviationReason === "string" || obj.stationDeviationReason === null) {
    entry.stationDeviationReason = obj.stationDeviationReason;
  }
  return entry;
}

function ensureEntriesLoaded(): AutopilotTelemetryEntry[] {
  if (memoryEntries !== null) return memoryEntries;
  const storage = getStorage();
  if (storage) {
    try {
      const raw = storage.getItem(TELEMETRY_STORAGE_KEY);
      if (raw) {
        const parsed: unknown = JSON.parse(raw);
        if (Array.isArray(parsed)) {
          memoryEntries = parsed
            .map(sanitizeEntry)
            .filter((item): item is AutopilotTelemetryEntry => item !== null)
            .slice(-TELEMETRY_MAX_ENTRIES);
          return memoryEntries;
        }
      }
    } catch {
      // Ignore corrupt persisted telemetry and start with an empty ring buffer.
    }
  }
  memoryEntries = [];
  return memoryEntries;
}

function persistEntries(entries: AutopilotTelemetryEntry[]): void {
  const storage = getStorage();
  if (!storage) return;
  try {
    storage.setItem(TELEMETRY_STORAGE_KEY, JSON.stringify(entries));
  } catch {
    // Best-effort persistence: ignore quota or restricted storage errors.
  }
}

/**
 * Returns the active dev-only Autopilot scoring version (`"v3"` by default) from `localStorage`
 * or an in-memory fallback when running outside a browser.
 */
export function getAutopilotScoringVersion(): AutopilotScoringVersion {
  const storage = getStorage();
  if (storage) {
    try {
      const stored = storage.getItem(SCORING_STORAGE_KEY);
      if (isScoringVersion(stored)) {
        memoryScoringVersion = stored;
        return stored;
      }
    } catch {
      // Fall back to in-memory state when storage read fails.
    }
  }
  return memoryScoringVersion ?? "v3";
}

/**
 * Sets the active dev-only Autopilot scoring version (`"v2"` or `"v3"`) in memory and
 * `localStorage` for A/B comparison without exposing a user-facing setting.
 */
export function setAutopilotScoringVersion(version: AutopilotScoringVersion): void {
  if (!isScoringVersion(version)) return;
  memoryScoringVersion = version;
  const storage = getStorage();
  if (!storage) return;
  try {
    storage.setItem(SCORING_STORAGE_KEY, version);
  } catch {
    // Best-effort persistence only.
  }
}

/** Appends a newly queued Autopilot pick to the 200-entry local telemetry ring buffer. */
export function recordAutopilotPick(
  input: Omit<AutopilotTelemetryEntry, "addedAt"> & { addedAt?: number },
): AutopilotTelemetryEntry {
  const entries = ensureEntriesLoaded();
  const entry: AutopilotTelemetryEntry = {
    trackId: input.trackId,
    scoringVersion: input.scoringVersion,
    seedIds: [...input.seedIds],
    breakdown: { ...input.breakdown },
    genreFamily: input.genreFamily,
    addedAt: input.addedAt ?? Date.now(),
    ...(input.outcome ? { outcome: input.outcome } : {}),
    ...(input.source ? { source: input.source } : {}),
    ...(input.stationDeviationReason !== undefined ? { stationDeviationReason: input.stationDeviationReason } : {}),
  };
  entries.push(entry);
  if (entries.length > TELEMETRY_MAX_ENTRIES) {
    entries.splice(0, entries.length - TELEMETRY_MAX_ENTRIES);
  }
  persistEntries(entries);
  return entry;
}

/**
 * Records a playback outcome on the most recent matching Autopilot entry without letting weaker
 * implicit events overwrite explicit user feedback (`liked` / `disliked`).
 */
export function recordAutopilotOutcome(trackId: number, outcome: AutopilotOutcome): boolean {
  const entries = ensureEntriesLoaded();
  for (let i = entries.length - 1; i >= 0; i--) {
    const entry = entries[i]!;
    if (entry.trackId !== trackId) continue;
    const prev = entry.outcome;
    if (prev === "liked" || prev === "disliked") return false;
    if (prev === "completed" && outcome === "skip<25s") return false;
    entry.outcome = outcome;
    persistEntries(entries);
    return true;
  }
  return false;
}

/** Returns a shallow snapshot of the local Autopilot telemetry ring buffer (newest last). */
export function getAutopilotTelemetryEntries(): AutopilotTelemetryEntry[] {
  return ensureEntriesLoaded().map((entry) => ({
    ...entry,
    seedIds: [...entry.seedIds],
    breakdown: { ...entry.breakdown },
  }));
}

/** Clears both the in-memory and `localStorage` telemetry buffers (primarily for tests). */
export function clearAutopilotTelemetry(): void {
  memoryEntries = [];
  const storage = getStorage();
  if (!storage) return;
  try {
    storage.removeItem(TELEMETRY_STORAGE_KEY);
  } catch {
    // Ignore storage errors on cleanup.
  }
}

function summarizeVersion(entries: AutopilotTelemetryEntry[], version: AutopilotScoringVersion): AutopilotVersionSummary {
  const outcomes: Record<AutopilotOutcome, number> = {
    "skip<25s": 0,
    completed: 0,
    liked: 0,
    disliked: 0,
  };
  let total = 0;
  let resolved = 0;
  for (const entry of entries) {
    if (entry.scoringVersion !== version) continue;
    total++;
    if (entry.outcome) {
      resolved++;
      outcomes[entry.outcome]++;
    }
  }
  return {
    total,
    resolved,
    unresolved: total - resolved,
    outcomes,
    fastSkipRate: resolved > 0 ? outcomes["skip<25s"] / resolved : 0,
  };
}

/**
 * Summarizes per-version outcome counts and fast-skip rate (`skip<25s / resolved`) so `v2` and
 * `v3` can be compared directly during local testing.
 */
export function summarizeAutopilotTelemetry(entries?: AutopilotTelemetryEntry[]): AutopilotTelemetrySummary {
  const source = entries ?? ensureEntriesLoaded();
  return {
    v2: summarizeVersion(source, "v2"),
    v3: summarizeVersion(source, "v3"),
  };
}

/**
 * Formats a compact one-line debug summary of the latest telemetry entry for `trackId`, used by
 * the dev-only queue row tooltip (`import.meta.env.DEV`).
 */
export function getAutopilotTrackDebugSummary(trackId: number): string | null {
  const entries = ensureEntriesLoaded();
  for (let i = entries.length - 1; i >= 0; i--) {
    const entry = entries[i]!;
    if (entry.trackId !== trackId) continue;
    const b = entry.breakdown;
    const signed = (v: number) => `${v > 0 ? "+" : ""}${v.toFixed(2)}`;
    const genre = entry.genreFamily ?? "neutral";
    const seeds = entry.seedIds.length ? entry.seedIds.join(",") : "none";
    const soft = b.softArtistPenalty ?? 0;
    const softPart = soft !== 0 ? `, soft ${soft.toFixed(2)}` : "";
    const sourcePart = entry.source ? ` | src=${entry.source}` : "";
    const devPart = entry.stationDeviationReason ? ` | dev=${entry.stationDeviationReason}` : "";
    return `[${entry.scoringVersion}] score=${b.total.toFixed(2)} (RRF ${b.rrf.toFixed(2)}, co ${b.coOccurrence.toFixed(2)}, genre ${signed(b.genreTag)}, script ${b.scriptPenalty.toFixed(2)}, pop ${b.popularityPenalty.toFixed(2)}${softPart}) | genre=${genre} | seeds=${seeds}${sourcePart}${devPart}`;
  }
  return null;
}
