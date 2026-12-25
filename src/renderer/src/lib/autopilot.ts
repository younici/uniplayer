import type { AutopilotMode, Playability, Track } from "@shared/types";

/** How long explicitly rejected/dismissed autopilot tracks stay suppressed (14 days). */
export const AUTOPILOT_REJECTED_TTL_MS = 14 * 24 * 60 * 60 * 1000;

const ALTERED_RE =
  /\b(?:slowed|slowedreverb|sped\s*up|speed\s*up|spedup|nightcore|daycore|8d|reverb|bass\s*boost(?:ed)?|tik\s*tok\s+version|pitched|chopped\s*(?:&|and|n)\s*screwed|karaoke|instrumental|a\s*capp?ella|acapella|cover|live\s+(?:at|version))\b|(?:замедлен|ускорен|реверб|бас{1,2}\s*буст|караоке|минус|акапел+а)/i;

const NON_MUSIC_NOISE_RE =
  /\b(?:podcast|interview|full\s+album|type\s+beat|snippet|teaser|audiobook|audio\s+book|radio\s+episode)\b|(?:подкаст|интервью|сниппет|аудиокниг)/i;

const SPOKEN_GENRE_RE = /\b(?:spoken(?:\s*word)?|podcast|audiobook|audio\s*book|speech|news)\b/i;

const BRACKET_NOISE_WORDS =
  /\b(?:slowed|slow|sped\s*up|speed\s*up|spedup|nightcore|daycore|reverb|remix|rmx|8d|feat|ft|featuring|prod|official|audio|video|lyrics?|edit|vip|bootleg|flip|mashup|instrumental|acoustic|live|explicit|clean|hq|hd|version|ver|bass\s*boost(?:ed)?|remaster(?:ed)?|original|mix|tik\s*tok|pitched|chopped|screwed|karaoke|a\s*capp?ella|acapella|cover)\b|(?:замедлен|ускорен|реверб|бас{1,2}\s*буст|караоке|минус|акапел+а)/i;

const TRAILING_NOISE_RE =
  /(?:^|[\s\-–—|/]+)(?:\b(?:slowed(?:\s*(?:\+|&|and)?\s*reverb)?|sped\s*up|speed\s*up|spedup|nightcore|daycore|reverb|remix|rmx|8d(?:\s*audio)?|bass\s*boost(?:ed)?|tik\s*tok\s+version|pitched(?:\s*(?:up|down))?|chopped\s*(?:&|and|n)\s*screwed|karaoke|a\s*capp?ella|acapella)\b|(?:замедлен|ускорен|реверб|бас{1,2}\s*буст|караоке|минус|акапел+а)).*$/i;

const FEAT_NOISE_RE = /\b(?:feat|ft|featuring|prod(?:\.\s*by|\s+by)?)\b\.?[^()[\]{}]*/gi;

const PLAYABILITY_RANK: Record<Playability, number> = {
  ok: 3,
  drm: 2,
  preview: 1,
  blocked: 0,
};

const PLAYABILITY_SCORE: Record<Playability, number> = {
  ok: 2.0,
  preview: -2.5,
  drm: -1.5,
  blocked: -5.0,
};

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
 * Extracts the primary artist key by lowercasing, stripping diacritics, and dropping collaboration tails and
 * `- Topic` suffixes so collaborations and auto-generated topic uploads share cooldown and familiarity state.
 */
export function primaryArtistKey(track: { artist: string; user?: { id: number }; userId?: number }): string {
  const raw = track.artist.trim().toLowerCase();
  const normalized = raw
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/(?:\s*[[({]\s*|\s+)(?:(?:feat|ft|featuring)\b\.?|prod\.?\s+by|prod\.)(?:\s|$).*$/i, "")
    .replace(/\s+(?:x|&|vs\.?|with)\s+.*$/i, "")
    .replace(/(?:\s*[,;]\s*|\s+\/\s+).*$/, "")
    .replace(/\s*[-–—]\s*topic\s*$/i, "")
    .replace(/\s+/g, " ")
    .trim();

  if (normalized) return normalized;
  return raw || `u:${track.user?.id ?? track.userId ?? 0}`;
}

/**
 * Returns true when a title indicates an altered-speed, spatial, or derivative edit (slowed, sped up, nightcore, 8D,
 * reverb, bass boosted, karaoke, instrumental, acapella, cover, live, or Russian equivalents) so autopilot can avoid
 * drifting into fan edits unless the user started on one.
 */
export function isAlteredVersion(title: string): boolean {
  return ALTERED_RE.test(stripDiacritics(title));
}

/**
 * Returns true when a track looks like non-music noise (podcasts, interviews, full albums, type beats, snippets,
 * teasers, audiobooks, radio episodes, or tracks shorter than 30 seconds).
 */
export function isNonMusicNoise(title: string, durationMs?: number): boolean {
  if (typeof durationMs === "number" && durationMs > 0 && durationMs < 30_000) return true;
  return NON_MUSIC_NOISE_RE.test(stripDiacritics(title));
}

/**
 * Produces a canonical `artist::title` key by lowercasing, dropping bracketed/trailing edit tags (slowed, sped up,
 * nightcore, reverb, remix, 8d, feat./ft., karaoke, etc.), and removing punctuation so duplicate uploads collapse cleanly.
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

const isValidTrackId = (id: number | null | undefined): id is number =>
  typeof id === "number" && Number.isFinite(id) && id > 0;

/**
 * Selects up to 3 unique positive track IDs to seed related-track discovery: the session anchor, the most recent
 * genuinely completed track, and the tail track of the queue.
 */
export function pickAutopilotSeeds(anchorId: number | null, completedIds: number[], lastId: number | null): number[] {
  const seeds: number[] = [];
  const pushValid = (id: number | null | undefined) => {
    if (isValidTrackId(id) && !seeds.includes(id)) {
      seeds.push(id);
    }
  };

  pushValid(anchorId);

  for (let i = completedIds.length - 1; i >= 0; i--) {
    const id = completedIds[i];
    if (isValidTrackId(id) && !seeds.includes(id)) {
      seeds.push(id);
      break;
    }
  }

  pushValid(lastId);
  return seeds.slice(0, 3);
}

/** A seed track ID paired with its relative influence weight for Reciprocal Rank Fusion. */
export interface WeightedSeed {
  id: number;
  weight: number;
}

export interface WeightedAutopilotSeedOptions {
  anchorId: number | null;
  anchorStale?: boolean;
  likedSessionIds?: number[];
  completedIds: number[];
  fallbackId: number | null;
  maxSeeds?: number;
}

/**
 * Selects prioritized, weighted seed tracks for Autopilot v2: most recent session like (1.35), up to two recent
 * unique completed tracks (1.2, 1.0), the anchor (1.1 or 0.65 when stale and skipped if 2+ seeds exist), and a
 * fallback only when fewer than 2 seeds were collected.
 */
export function pickWeightedAutopilotSeeds(opts: WeightedAutopilotSeedOptions): WeightedSeed[] {
  const maxSeeds = opts.maxSeeds ?? 3;
  if (maxSeeds <= 0) return [];

  const weights = new Map<number, number>();
  const order: number[] = [];

  const addSeed = (id: number | null | undefined, weight: number) => {
    if (!isValidTrackId(id)) return;
    const prev = weights.get(id);
    if (prev === undefined) {
      weights.set(id, weight);
      order.push(id);
    } else if (weight > prev) {
      weights.set(id, weight);
    }
  };

  const liked = opts.likedSessionIds ?? [];
  for (let i = liked.length - 1; i >= 0; i--) {
    const id = liked[i];
    if (isValidTrackId(id)) {
      addSeed(id, 1.35);
      break;
    }
  }

  const seenCompleted = new Set<number>();
  for (let i = opts.completedIds.length - 1; i >= 0 && seenCompleted.size < 2; i--) {
    const id = opts.completedIds[i];
    if (!isValidTrackId(id) || seenCompleted.has(id)) continue;
    const slotWeight = seenCompleted.size === 0 ? 1.2 : 1.0;
    seenCompleted.add(id);
    addSeed(id, slotWeight);
  }

  if (isValidTrackId(opts.anchorId) && !(opts.anchorStale && order.length >= 2)) {
    addSeed(opts.anchorId, opts.anchorStale ? 0.65 : 1.1);
  }

  if (order.length < 2) {
    addSeed(opts.fallbackId, 0.9);
  }

  return order.slice(0, maxSeeds).map((id) => ({ id, weight: weights.get(id)! }));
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
  seedWeights?: number[];
  seedTracks?: Track[];
  boostedArtists?: Map<string, number>;
  likedIds?: Set<number>;
  familiarArtists?: Set<string>;
  rejectedIds?: Set<number>;
  mode?: AutopilotMode;
  preferFullPlayable?: boolean;
  maxPerArtist?: number;
  cooldownWindow?: number;
}

const medianDuration = (seedTracks: Track[], anchorDurationMs?: number): number | null => {
  const durations = seedTracks
    .map((t) => t.durationMs)
    .filter((d) => typeof d === "number" && Number.isFinite(d) && d > 0)
    .sort((a, b) => a - b);

  if (durations.length === 0) {
    return typeof anchorDurationMs === "number" && Number.isFinite(anchorDurationMs) && anchorDurationMs > 0
      ? anchorDurationMs
      : null;
  }

  const mid = Math.floor(durations.length / 2);
  return durations.length % 2 === 1 ? durations[mid]! : (durations[mid - 1]! + durations[mid]!) / 2;
};

const lookupArtistMap = (map: Map<string, number> | undefined, artist: string, rawArtist: string): number => {
  if (!map) return 0;
  return map.get(artist) ?? (rawArtist !== artist ? (map.get(rawArtist) ?? 0) : 0);
};

const hasArtist = (set: Set<string> | undefined, artist: string, rawArtist: string): boolean => {
  if (!set) return false;
  return set.has(artist) || (rawArtist !== artist && set.has(rawArtist));
};

/**
 * Deduplicates, filters, scores (RRF + co-occurrence, playability, genre/tag coherence, duration proximity, engagement,
 * mode, and user feedback), and orders related-track candidates while enforcing artist caps and cooldown windows.
 */
export function rankAutopilotCandidates(seedLists: Track[][], opts: RankAutopilotOptions): Track[] {
  const limit = opts.limit ?? 8;
  if (limit <= 0 || seedLists.length === 0) return [];

  const rng = opts.rng ?? Math.random;
  const keyOf = opts.keyOf ?? primaryArtistKey;
  const allowAltered = opts.anchorAltered ?? false;
  const seedTracks = opts.seedTracks ?? [];
  const allowNoise = seedTracks.some((t) => isNonMusicNoise(t.title, t.durationMs));
  const mode: AutopilotMode = opts.mode ?? "similar";
  const preferFullPlayable = opts.preferFullPlayable ?? true;
  const maxPerArtist = Math.max(1, opts.maxPerArtist ?? 1);
  const cooldownSize = opts.cooldownWindow ?? 4;
  const targetDurationMs = medianDuration(seedTracks, opts.anchorDurationMs);
  const longAnchor = (opts.anchorDurationMs ?? 0) > 600_000 || (targetDurationMs !== null && targetDurationMs > 600_000);

  const seedGenres = new Set<string>();
  const seedTags = new Set<string>();
  let seedIsSpoken = false;
  for (const st of seedTracks) {
    if (st.genre) {
      const g = collapseWords(stripDiacritics(st.genre));
      if (g) {
        seedGenres.add(g);
        if (SPOKEN_GENRE_RE.test(g)) seedIsSpoken = true;
      }
    }
    if (st.tags) {
      for (const tag of st.tags) {
        const normTag = collapseWords(stripDiacritics(tag));
        if (normTag) seedTags.add(normTag);
      }
    }
  }

  interface Entry {
    track: Track;
    artist: string;
    rawArtist: string;
    isLiked: boolean;
    seedRanks: Map<number, number>;
  }

  const byId = new Map<number, Entry>();
  const byTitle = new Map<string, Entry>();
  const entries: Entry[] = [];

  for (let seedIndex = 0; seedIndex < seedLists.length; seedIndex++) {
    const list = seedLists[seedIndex]!;
    for (let rank = 0; rank < list.length; rank++) {
      const track = list[rank]!;
      if (opts.recentIds.has(track.id)) continue;
      if (opts.rejectedIds?.has(track.id)) continue;
      if (!allowAltered && isAlteredVersion(track.title)) continue;
      if (!allowNoise && isNonMusicNoise(track.title, track.durationMs)) continue;

      const titleKey = normalizeTrackKey(track.artist, track.title);
      if (titleKey && opts.recentTitleKeys.has(titleKey)) continue;

      const isLiked = opts.likedIds?.has(track.id) ?? false;
      const existing = byId.get(track.id) ?? (titleKey ? byTitle.get(titleKey) : undefined);
      if (existing) {
        if (PLAYABILITY_RANK[track.playability] > PLAYABILITY_RANK[existing.track.playability]) {
          existing.track = track;
          existing.artist = keyOf(track);
          existing.rawArtist = track.artist.trim().toLowerCase();
        }
        if (isLiked) existing.isLiked = true;
        const prevRank = existing.seedRanks.get(seedIndex);
        if (prevRank === undefined || rank < prevRank) {
          existing.seedRanks.set(seedIndex, rank);
        }
        continue;
      }

      const entry: Entry = {
        track,
        artist: keyOf(track),
        rawArtist: track.artist.trim().toLowerCase(),
        isLiked,
        seedRanks: new Map([[seedIndex, rank]]),
      };
      byId.set(track.id, entry);
      if (titleKey) byTitle.set(titleKey, entry);
      entries.push(entry);
    }
  }

  let candidateEntries = entries;
  if (mode === "discovery" && opts.likedIds && opts.likedIds.size > 0) {
    const nonLiked = entries.filter((entry) => !entry.isLiked);
    if (nonLiked.length >= limit) {
      candidateEntries = nonLiked;
    }
  }

  const scored = candidateEntries.map((entry) => {
    const { track } = entry;

    let rrf = 0;
    for (const [seedIndex, rank] of entry.seedRanks) {
      const weight = opts.seedWeights?.[seedIndex] ?? 1;
      rrf += weight * (12 / (12 + rank));
    }
    const coOccurrence = (entry.seedRanks.size - 1) * 2.5;

    const playabilityBonus = preferFullPlayable ? PLAYABILITY_SCORE[track.playability] : 0;

    let genreTagScore = 0;
    const candGenre = track.genre ? collapseWords(stripDiacritics(track.genre)) : "";
    if (candGenre) {
      if (seedGenres.has(candGenre)) genreTagScore += 1.2;
      if (!seedIsSpoken && SPOKEN_GENRE_RE.test(candGenre)) genreTagScore -= 2.0;
    }
    if (seedTags.size > 0 && track.tags && track.tags.length > 0) {
      const seenCandTags = new Set<string>();
      let matches = 0;
      for (const tag of track.tags) {
        const normTag = collapseWords(stripDiacritics(tag));
        if (normTag && !seenCandTags.has(normTag) && seedTags.has(normTag)) {
          seenCandTags.add(normTag);
          matches++;
        }
      }
      genreTagScore += Math.min(0.8, matches * 0.4);
    }

    const dur = track.durationMs;
    let durationScore = 0;
    if (!longAnchor && dur >= 60_000 && dur <= 600_000) durationScore += 1.0;
    if (targetDurationMs !== null && dur >= targetDurationMs * 0.5 && dur <= targetDurationMs * 1.8) {
      durationScore += 0.4;
    }
    if ((dur > 0 && dur < 45_000) || (!longAnchor && dur > 720_000)) {
      durationScore -= 2.0;
    }

    let engagementScore = 0;
    if (typeof track.plays === "number") {
      if (track.plays < 50) {
        engagementScore -= 0.8;
      } else {
        engagementScore += Math.min(0.4, Math.log10(track.plays + 1) * 0.07);
        if (typeof track.likes === "number" && track.plays > 0) {
          engagementScore += Math.min(0.25, Math.max(0, (track.likes / track.plays) * 5));
        }
      }
    }

    let modeBonus = 0;
    if (mode === "discovery") {
      if (opts.familiarArtists && !hasArtist(opts.familiarArtists, entry.artist, entry.rawArtist)) {
        modeBonus += 0.6;
      }
      if (entry.isLiked) modeBonus -= 1.5;
    } else if (mode === "familiar") {
      if (hasArtist(opts.familiarArtists, entry.artist, entry.rawArtist) || entry.isLiked) {
        modeBonus += 1.4;
      }
    }

    const skipPenalty = -4 * lookupArtistMap(opts.skippedArtists, entry.artist, entry.rawArtist);
    const artistBoost = 2.2 * Math.min(3, lookupArtistMap(opts.boostedArtists, entry.artist, entry.rawArtist));
    const jitter = rng() * (mode === "discovery" ? 1.5 : 1.0);

    return {
      ...entry,
      score:
        rrf +
        coOccurrence +
        playabilityBonus +
        genreTagScore +
        durationScore +
        engagementScore +
        modeBonus +
        skipPenalty +
        artistBoost +
        jitter,
    };
  });

  scored.sort((a, b) => b.score - a.score);

  const selected: Track[] = [];
  const recentArtists = [...opts.tailArtists];
  const artistCounts = new Map<string, number>();
  const pool = [...scored];

  while (selected.length < limit && pool.length > 0) {
    const cooldownWindow = cooldownSize > 0 ? recentArtists.slice(-cooldownSize) : [];
    let idx = pool.findIndex((candidate) => {
      if (!candidate.artist) return true;
      const inCooldown = cooldownWindow.includes(candidate.artist);
      const atCap = (artistCounts.get(candidate.artist) ?? 0) >= maxPerArtist;
      return !inCooldown && !atCap;
    });
    // Relax maxPerArtist first while keeping the cooldown window intact.
    if (idx < 0) {
      idx = pool.findIndex((candidate) => !candidate.artist || !cooldownWindow.includes(candidate.artist));
    }
    // Relax the artist cooldown only when every remaining candidate is inside the cooldown window.
    if (idx < 0) idx = 0;

    const [picked] = pool.splice(idx, 1);
    selected.push(picked!.track);
    recentArtists.push(picked!.artist);
    if (picked!.artist) {
      artistCounts.set(picked!.artist, (artistCounts.get(picked!.artist) ?? 0) + 1);
    }
  }

  return selected;
}
