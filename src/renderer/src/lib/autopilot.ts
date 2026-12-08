import type { Track } from "@shared/types";

const ALTERED_RE = /\b(?:slowed|slowedreverb|sped\s*up|speed\s*up|spedup|nightcore|daycore|8d)\b/i;

const BRACKET_NOISE_WORDS =
  /\b(?:slowed|slow|sped\s*up|speed\s*up|spedup|nightcore|daycore|reverb|remix|rmx|8d|feat|ft|featuring|prod|official|audio|video|lyrics?|edit|vip|bootleg|flip|mashup|instrumental|acoustic|live|explicit|clean|hq|hd|version|ver|bass\s*boost(?:ed)?|remaster(?:ed)?|original|mix)\b/i;

const TRAILING_NOISE_RE =
  /(?:^|[\s\-–—|/]+)\b(?:slowed(?:\s*(?:\+|&|and)?\s*reverb)?|sped\s*up|speed\s*up|spedup|nightcore|daycore|reverb|remix|rmx|8d(?:\s*audio)?)\b.*$/i;

const FEAT_NOISE_RE = /\b(?:feat|ft|featuring|prod(?:\.\s*by|\s+by)?)\b\.?[^()[\]{}]*/gi;

const stripDiacritics = (value: string): string =>
  value
    .toLowerCase()
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/['’‘`´]/g, "");

const stripNoiseBrackets = (value: string): string =>
  value.replace(/\([^()]*\)|\[[^[\]]*\]|\{[^{}]*\}/g, (segment) => (BRACKET_NOISE_WORDS.test(segment) ? " " : segment));

const collapseWords = (value: string): string =>
  value
    .replace(/[^\p{L}\p{N}]+/gu, " ")
    .replace(/\s+/g, " ")
    .trim();

/**
 * Returns true when a title indicates an altered-speed or spatial edit (slowed, sped up, nightcore, 8D) so autopilot
 * can avoid drifting into fan edits unless the user started on one.
 */
export function isAlteredVersion(title: string): boolean {
  return ALTERED_RE.test(stripDiacritics(title));
}

/**
 * Produces a canonical `artist::title` key by lowercasing, dropping bracketed/trailing edit tags (slowed, sped up,
 * nightcore, reverb, remix, 8d, feat./ft.), and removing punctuation so duplicate uploads collapse cleanly.
 */
export function normalizeTrackKey(artist: string, title: string): string {
  const normArtist = collapseWords(stripDiacritics(artist).replace(FEAT_NOISE_RE, " "));
  const cleanTitle = stripDiacritics(title);
  const strippedTitle = stripNoiseBrackets(cleanTitle)
    .replace(FEAT_NOISE_RE, " ")
    .replace(TRAILING_NOISE_RE, " ");
  // Fall back to raw words when a title is purely a noise word (e.g. "(Remix)") so distinct tracks do not collapse.
  const normTitle = collapseWords(strippedTitle) || collapseWords(cleanTitle);
  if (!normTitle) return "";
  return `${normArtist}::${normTitle}`;
}

/**
 * Selects up to 3 unique positive track IDs to seed related-track discovery: the session anchor, the most recent
 * genuinely completed track, and the tail track of the queue.
 */
export function pickAutopilotSeeds(anchorId: number | null, completedIds: number[], lastId: number | null): number[] {
  const seeds: number[] = [];
  const pushValid = (id: number | null | undefined) => {
    if (typeof id === "number" && Number.isFinite(id) && id > 0 && !seeds.includes(id)) {
      seeds.push(id);
    }
  };

  pushValid(anchorId);

  for (let i = completedIds.length - 1; i >= 0; i--) {
    const id = completedIds[i];
    if (typeof id === "number" && Number.isFinite(id) && id > 0 && !seeds.includes(id)) {
      seeds.push(id);
      break;
    }
  }

  pushValid(lastId);
  return seeds.slice(0, 3);
}

export interface RankAutopilotOptions {
  recentIds: Set<number>;
  recentTitleKeys: Set<string>;
  tailArtists: string[];
  skippedArtists: Map<string, number>;
  keyOf?: (track: Track) => string;
  anchorDurationMs?: number;
  anchorAltered?: boolean;
  limit?: number;
  rng?: () => number;
}

// Mirrors smart-shuffle.ts `artistKey` without a relative `.ts` runtime import so both tsc and Node's test runner resolve cleanly.
const defaultArtistKey = (track: Track): string => track.artist.trim().toLowerCase() || `u:${track.user?.id ?? 0}`;

/**
 * Deduplicates, filters, scores, and orders related-track candidates from multiple seeds while enforcing a 4-track
 * artist cooldown and demoting artists the user skipped early.
 */
export function rankAutopilotCandidates(seedLists: Track[][], opts: RankAutopilotOptions): Track[] {
  const limit = opts.limit ?? 8;
  if (limit <= 0 || seedLists.length === 0) return [];

  const rng = opts.rng ?? Math.random;
  const keyOf = opts.keyOf ?? defaultArtistKey;
  const allowAltered = opts.anchorAltered ?? false;
  const longAnchor = (opts.anchorDurationMs ?? 0) > 600_000;

  interface Entry {
    track: Track;
    artist: string;
    seeds: Set<number>;
  }

  const byId = new Map<number, Entry>();
  const byTitle = new Map<string, Entry>();
  const entries: Entry[] = [];

  for (let seedIndex = 0; seedIndex < seedLists.length; seedIndex++) {
    const list = seedLists[seedIndex]!;
    for (const track of list) {
      if (opts.recentIds.has(track.id)) continue;
      if (!allowAltered && isAlteredVersion(track.title)) continue;
      const titleKey = normalizeTrackKey(track.artist, track.title);
      if (titleKey && opts.recentTitleKeys.has(titleKey)) continue;

      const existing = byId.get(track.id) ?? (titleKey ? byTitle.get(titleKey) : undefined);
      if (existing) {
        existing.seeds.add(seedIndex);
        continue;
      }

      const entry: Entry = {
        track,
        artist: keyOf(track),
        seeds: new Set([seedIndex]),
      };
      byId.set(track.id, entry);
      if (titleKey) byTitle.set(titleKey, entry);
      entries.push(entry);
    }
  }

  const scored = entries.map((entry) => {
    const coOccurrence = (entry.seeds.size - 1) * 3;
    const dur = entry.track.durationMs;
    const durationBonus = !longAnchor && dur >= 60_000 && dur <= 600_000 ? 1 : 0;
    const skipPenalty = -4 * (opts.skippedArtists.get(entry.artist) ?? 0);
    const jitter = rng() * 1.2;
    return {
      ...entry,
      score: coOccurrence + durationBonus + skipPenalty + jitter,
    };
  });

  scored.sort((a, b) => b.score - a.score);

  const selected: Track[] = [];
  const recentArtists = [...opts.tailArtists];
  const pool = [...scored];

  while (selected.length < limit && pool.length > 0) {
    const cooldownWindow = recentArtists.slice(-4);
    let idx = pool.findIndex((candidate) => !candidate.artist || !cooldownWindow.includes(candidate.artist));
    // Relax the artist cooldown only when every remaining candidate is inside the 4-track window.
    if (idx < 0) idx = 0;

    const [picked] = pool.splice(idx, 1);
    selected.push(picked!.track);
    recentArtists.push(picked!.artist);
  }

  return selected;
}
