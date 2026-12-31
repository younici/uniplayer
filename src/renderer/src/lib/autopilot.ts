import type { AutopilotMode, Playability, Track } from "@shared/types";
import type { AutopilotScoreBreakdown, AutopilotScoringVersion } from "./autopilot-telemetry";

export type { AutopilotScoreBreakdown, AutopilotScoringVersion };

/** How long explicitly rejected/dismissed autopilot tracks stay suppressed (14 days). */
export const AUTOPILOT_REJECTED_TTL_MS = 14 * 24 * 60 * 60 * 1000;

/** Default number of new recommendations over which a "Less like this" soft artist penalty decays. */
export const SOFT_ARTIST_PENALTY_DURATION = 5;

/** Maximum score penalty applied to a soft-penalized artist at full remaining duration (`5/5`). */
export const SOFT_ARTIST_PENALTY_WEIGHT = 2.5;

/** Canonical high-level genre families mapped from SoundCloud's free-text genre strings. */
export type GenreFamily =
  | "hiphop"
  | "electronic"
  | "rock"
  | "pop"
  | "rnb"
  | "chill"
  | "jazz"
  | "classical"
  | "metal"
  | "latin"
  | "country"
  | "reggae"
  | "soundtrack";

/** Canonical script family detected from a track's title (or artist fallback). */
export type TrackScript = "cyrillic" | "latin" | "cjk" | "mixed";

/** Detailed ranking result returned by `rankAutopilotCandidatesDetailed`. */
export interface RankedAutopilotCandidate {
  track: Track;
  seedIds: number[];
  genreFamily: GenreFamily | null;
  breakdown: AutopilotScoreBreakdown;
  stationDeviationReason?: string | null;
}

const ALTERED_RE =
  /\b(?:slowed|slowedreverb|sped\s*up|speed\s*up|spedup|nightcore|daycore|8d|reverb|bass\s*boost(?:ed)?|tik\s*tok\s+version|pitched|chopped\s*(?:&|and|n)\s*screwed|karaoke|instrumental|a\s*capp?ella|acapella|cover|live\s+(?:at|version))\b|(?:замедлен|ускорен|реверб|бас{1,2}\s*буст|караоке|минус|акапел+а)/i;

const NON_MUSIC_NOISE_RE =
  /\b(?:podcast|interview|full\s+album|type\s+beat|snippet|teaser|audiobook|audio\s+book|radio\s+episode)\b|(?:подкаст|интервью|сниппет|аудиокниг)/i;

const SPOKEN_GENRE_RE = /\b(?:spoken(?:\s*word)?|podcast|audiobook|audio\s*book|speech|news)\b/i;

const NEUTRAL_GENRE_RE = /^(?:other|none|unknown|misc|various|другое|разное)$/i;

const GENRE_FAMILY_RULES: readonly { family: GenreFamily; pattern: RegExp }[] = [
  {
    family: "metal",
    pattern: / (?:metal|metalcore|deathcore|hardcore|heavy metal|black metal|death metal|thrash|doom|djent|nu metal|grindcore|метал) /u,
  },
  {
    family: "chill",
    pattern: / (?:ambient|lofi|lo fi|chill|chillout|chillwave|chillhop|downtempo|instrumental|study|sleep|meditation|лаунж|эмбиент|лоу фай|чилл?) /u,
  },
  {
    family: "hiphop",
    pattern: / (?:hip ?hop|rap|trap|drill|phonk|boom ?bap|cloud rap|mumble|grime|gangsta|underground rap|plugg|rage|emo rap|рэп|хип хоп|трэп|фонк|дрилл?|кальян|андеграунд рэп) /u,
  },
  {
    family: "rnb",
    pattern: / (?:r ?b|rnb|rhythm and blues|soul|neo soul|funk|motown|соул|фанк) /u,
  },
  {
    family: "pop",
    pattern: / (?:synth ?pop|hyper ?pop|electro ?pop|dance ?pop|indie ?pop|dream ?pop|k ?pop|j ?pop|c ?pop|europop|glitchcore|digicore|pop|поп|попса|гиперпоп) /u,
  },
  {
    family: "electronic",
    pattern:
      / (?:electronic|edm|house|tech house|deep house|future house|techno|dnb|drum (?:and )?bass|jungle|trance|psytrance|dubstep|riddim|electro|garage|uk garage|ukg|idm|breakbeat|breaks|hardstyle|synthwave|retrowave|vaporwave|future bass|bass music|witch house|darkwave|coldwave|club|dance|электрон\p{L}*|хаус|техно|транс|дабстеп|драм н бэйс|вичуха|дарквейв) /u,
  },
  {
    family: "rock",
    pattern:
      / (?:rock|punk|pop punk|post punk|indie|alternative|alt rock|grunge|shoegaze|emo|britpop|classic rock|hard rock|psychedelic|garage rock|math rock|рок|панк|пост панк|постпанк|инди|альтернатив\p{L}*|шугейз|эмо) /u,
  },
  {
    family: "jazz",
    pattern: / (?:jazz|bebop|swing|bossa nova|fusion|blues|джаз|блюз) /u,
  },
  {
    family: "classical",
    pattern: / (?:classical|orchestra\p{L}*|symphon\p{L}*|piano|opera|baroque|chamber|классик\p{L}*) /u,
  },
  {
    family: "latin",
    pattern: / (?:latin|reggaeton|salsa|bachata|cumbia|baile funk|brazilian|latin pop|urbano|латино|реггетон) /u,
  },
  {
    family: "country",
    pattern: / (?:country|americana|bluegrass|folk|singer songwriter|acoustic|кантри|фолк) /u,
  },
  {
    family: "reggae",
    pattern: / (?:reggae|dub|dancehall|ska|ragga|регги|даб) /u,
  },
  {
    family: "soundtrack",
    pattern: / (?:soundtrack|ost|score|film|movie|anime|game|video game|vgm|саундтрек) /u,
  },
];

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

const PLAYABILITY_SCORE_V2: Record<Playability, number> = {
  ok: 2.0,
  preview: -2.5,
  drm: -1.5,
  blocked: -5.0,
};

const PLAYABILITY_SCORE_V3: Record<Playability, number> = {
  ok: 1.2,
  preview: -2.5,
  drm: -1.5,
  blocked: -5.0,
};

const DEFAULT_TEMPERATURE: Record<AutopilotMode, number> = {
  similar: 0.38,
  familiar: 0.32,
  discovery: 1.0,
};

const SOFTMAX_TOP_K: Record<AutopilotMode, number> = {
  similar: 6,
  familiar: 5,
  discovery: 12,
};

function softmaxTopK(mode: AutopilotMode): number {
  return SOFTMAX_TOP_K[mode];
}

const LETTER_RE = /\p{L}/gu;
const CYRILLIC_RE = /\p{Script=Cyrillic}/u;
const LATIN_RE = /\p{Script=Latin}/u;
const CJK_RE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u;

function detectScriptFromText(text: string): TrackScript | null {
  const letters = text.match(LETTER_RE);
  if (!letters || letters.length === 0) return null;
  let cyrillic = 0;
  let latin = 0;
  let cjk = 0;
  let other = 0;
  for (const ch of letters) {
    if (CYRILLIC_RE.test(ch)) cyrillic++;
    else if (LATIN_RE.test(ch)) latin++;
    else if (CJK_RE.test(ch)) cjk++;
    else other++;
  }
  const total = letters.length;
  const majorCount =
    (cyrillic * 4 >= total ? 1 : 0) +
    (latin * 4 >= total ? 1 : 0) +
    (cjk * 4 >= total ? 1 : 0) +
    (other * 4 >= total ? 1 : 0);
  if (majorCount >= 2) return "mixed";
  if (cyrillic * 4 >= total) return "cyrillic";
  if (latin * 4 >= total) return "latin";
  if (cjk * 4 >= total) return "cjk";
  return "mixed";
}

/**
 * Detects the primary Unicode script of a track by inspecting title letters first and falling back to
 * the artist name only when the title contains no letters. Returns `"mixed"` when two or more scripts
 * reach 25% of letters or when no recognized script dominates, keeping `"mixed"` strictly neutral.
 */
export function detectTrackScript(title: string, artist = ""): TrackScript {
  return detectScriptFromText(title) ?? detectScriptFromText(artist) ?? "mixed";
}

function resolveDominantSeedScript(seedTracks: Track[]): Exclude<TrackScript, "mixed"> | null {
  const counts: Record<Exclude<TrackScript, "mixed">, number> = {
    cyrillic: 0,
    latin: 0,
    cjk: 0,
  };
  let nonMixed = 0;
  for (const st of seedTracks) {
    const script = detectTrackScript(st.title, st.artist);
    if (script === "mixed") continue;
    counts[script]++;
    nonMixed++;
  }
  if (nonMixed === 0) return null;
  for (const script of ["cyrillic", "latin", "cjk"] as const) {
    if (counts[script] * 10 >= nonMixed * 7) return script;
  }
  return null;
}

function medianSeedLogPlays(seedTracks: Track[]): number | null {
  const logs = seedTracks
    .map((t) => t.plays)
    .filter((p): p is number => typeof p === "number" && Number.isFinite(p) && p > 0)
    .map((p) => Math.log10(p + 1))
    .sort((a, b) => a - b);
  if (logs.length === 0) return null;
  const mid = Math.floor(logs.length / 2);
  return logs.length % 2 === 1 ? logs[mid]! : (logs[mid - 1]! + logs[mid]!) / 2;
}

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
 * Normalizes and deduplicates raw SoundCloud tags using the same collapsing rules as candidate scoring.
 */
export function normalizeAutopilotTags(tags?: string[]): string[] {
  if (!tags || tags.length === 0) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const tag of tags) {
    const norm = collapseWords(stripDiacritics(tag));
    if (norm && !seen.has(norm)) {
      seen.add(norm);
      out.push(norm);
    }
  }
  return out;
}

const ADJACENT_GENRE_FAMILIES: Readonly<Partial<Record<GenreFamily, readonly GenreFamily[]>>> = {
  electronic: ["pop", "chill"],
  pop: ["electronic", "rock", "rnb", "latin"],
  chill: ["electronic", "jazz"],
  rock: ["pop", "metal", "country"],
  metal: ["rock"],
  rnb: ["pop", "hiphop", "jazz"],
  hiphop: ["rnb"],
  jazz: ["chill", "rnb"],
  latin: ["pop"],
  country: ["rock"],
};

/**
 * Returns true when two distinct genre families are soft-adjacent (e.g. `electronic` and `pop`,
 * or `rnb` and `hiphop`) so cross-overs incur only a gentle penalty rather than a hard vibe clash.
 */
export function areAdjacentGenreFamilies(a: GenreFamily, b: GenreFamily): boolean {
  if (a === b) return false;
  return ADJACENT_GENRE_FAMILIES[a]?.includes(b) ?? false;
}

/**
 * Classifies a free-text SoundCloud genre string into a canonical genre family, returning `null`
 * for empty, `"Other"`, `"None"`, `"Unknown"`, spoken, or unrecognized labels so they stay neutral.
 */
export function classifyGenreFamily(genre: string | null | undefined): GenreFamily | null {
  if (!genre) return null;
  const normalized = collapseWords(stripDiacritics(genre));
  if (!normalized || NEUTRAL_GENRE_RE.test(normalized) || SPOKEN_GENRE_RE.test(normalized)) {
    return null;
  }
  const padded = ` ${normalized} `;
  for (const rule of GENRE_FAMILY_RULES) {
    if (rule.pattern.test(padded)) return rule.family;
  }
  return null;
}

/**
 * Classifies a track into a canonical genre family by checking its `genre` string first and
 * falling back to its normalized `tags` when `genre` is empty, neutral, or unrecognized.
 */
export function classifyTrackGenreFamily(
  genre: string | null | undefined,
  tags?: readonly string[] | null,
): GenreFamily | null {
  if (genre) {
    const normalized = collapseWords(stripDiacritics(genre));
    if (normalized && SPOKEN_GENRE_RE.test(normalized)) {
      return null;
    }
  }
  const direct = classifyGenreFamily(genre);
  if (direct) return direct;
  if (!tags || tags.length === 0) return null;
  for (const tag of tags) {
    const fam = classifyGenreFamily(tag);
    if (fam) return fam;
  }
  return null;
}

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

const ARTIST_COLLAB_SPLIT_RE =
  /(?:\s*[,;/+]\s*|\s+(?:x|&|vs\.?|with|(?:feat|ft|featuring|prod(?:\.\s*by|\s+by)?)\b\.?)\s*|\s*[[({]\s*(?:feat|ft|featuring|prod(?:\.\s*by|\s+by)?)\b\.?\s*)/i;

const TITLE_FEAT_SEGMENT_RE = /(?:^|[\s[({])(?:feat|ft|featuring)\b\.?\s+([^()[\]{}]+)/gi;

const normalizeSingleArtistToken = (token: string): string => {
  const cleaned = token
    .replace(/[\])}]+\s*$/g, "")
    .replace(/\s*[-–—]\s*topic\s*$/i, "")
    .trim();
  if (!cleaned) return "";
  return primaryArtistKey({ artist: cleaned });
};

/**
 * Returns `seed.user.id` ONLY when the uploader's username matches `stationArtistKey` (confirming
 * the account belongs to the artist rather than a label, distributor, or repost channel).
 */
export function resolveStationUserId(seed: Track, stationArtistKey?: string | null): number | null {
  if (!seed.user || !Number.isFinite(seed.user.id) || seed.user.id <= 0) return null;
  const target = stationArtistKey ? normalizeSingleArtistToken(stationArtistKey) : primaryArtistKey(seed);
  if (!target) return null;
  const uploaderKey = normalizeSingleArtistToken(seed.user.username);
  return uploaderKey && uploaderKey === target ? seed.user.id : null;
}

/**
 * Returns `true` when `track` belongs to `stationArtistKey` via primary artist, credited
 * collaborations in `artist` or `feat.`/`ft.` credits in `title`, or a confirmed artist
 * `user.id` whose uploader name agrees with `track.artist` (never matching label uploads to
 * unrelated credited artists).
 */
export function isArtistMatch(
  track: Track,
  stationArtistKey: string | null | undefined,
  confirmedUserId?: number | null,
): boolean {
  if (!stationArtistKey) return false;
  const targetKey = normalizeSingleArtistToken(stationArtistKey);
  if (!targetKey) return false;

  if (primaryArtistKey(track) === targetKey) return true;

  if (track.artist) {
    const parts = track.artist.split(ARTIST_COLLAB_SPLIT_RE);
    for (const part of parts) {
      if (normalizeSingleArtistToken(part) === targetKey) return true;
    }
  }

  if (track.title) {
    TITLE_FEAT_SEGMENT_RE.lastIndex = 0;
    let match: RegExpExecArray | null;
    while ((match = TITLE_FEAT_SEGMENT_RE.exec(track.title)) !== null) {
      const segment = (match[1] ?? "").replace(TRAILING_NOISE_RE, " ").trim();
      if (!segment) continue;
      const parts = segment.split(ARTIST_COLLAB_SPLIT_RE);
      for (const part of parts) {
        if (normalizeSingleArtistToken(part) === targetKey) return true;
      }
    }
  }

  if (
    typeof confirmedUserId === "number" &&
    Number.isFinite(confirmedUserId) &&
    confirmedUserId > 0 &&
    track.user?.id === confirmedUserId
  ) {
    const uploaderKey = normalizeSingleArtistToken(track.user.username);
    const trackArtistNorm = track.artist.trim() ? primaryArtistKey(track) : uploaderKey;
    if (uploaderKey && trackArtistNorm === uploaderKey) return true;
  }

  return false;
}

const normalizePenaltyArtistKey = (artistKey: string): string => artistKey.trim().toLowerCase();

/**
 * Sets or refreshes a soft decaying session penalty for `artistKey` (default 5 new recommendations).
 * Repeating on the same artist refreshes up to `duration` without stacking unboundedly.
 */
export function applySoftArtistPenalty(
  map: Map<string, number>,
  artistKey: string,
  duration = SOFT_ARTIST_PENALTY_DURATION,
): Map<string, number> {
  const key = normalizePenaltyArtistKey(artistKey);
  if (!key || !Number.isFinite(duration) || duration <= 0) return map;
  const count = Math.min(SOFT_ARTIST_PENALTY_DURATION, Math.max(1, Math.floor(duration)));
  const prev = map.get(key) ?? 0;
  map.set(key, Math.max(prev, count));
  return map;
}

/**
 * Restores an artist's soft penalty count to `previousRemaining` (or deletes it when `<= 0`)
 * when undoing a "Less like this" action.
 */
export function revertSoftArtistPenalty(
  map: Map<string, number>,
  artistKey: string,
  previousRemaining = 0,
): Map<string, number> {
  const key = normalizePenaltyArtistKey(artistKey);
  if (!key) return map;
  if (!Number.isFinite(previousRemaining) || previousRemaining <= 0) {
    map.delete(key);
  } else {
    map.set(key, Math.min(SOFT_ARTIST_PENALTY_DURATION, Math.floor(previousRemaining)));
  }
  return map;
}

/**
 * Decrements every active soft artist penalty by `pickedCount` (default 1) after new
 * recommendations are emitted, deleting entries that reach 0 so the artist becomes available again.
 */
export function decaySoftArtistPenalties(map: Map<string, number>, pickedCount = 1): Map<string, number> {
  if (!Number.isFinite(pickedCount) || pickedCount <= 0 || map.size === 0) return map;
  const step = Math.floor(pickedCount);
  if (step <= 0) return map;
  for (const [key, remaining] of [...map.entries()]) {
    if (!Number.isFinite(remaining) || remaining <= step) {
      map.delete(key);
    } else {
      map.set(key, remaining - step);
    }
  }
  return map;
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
  tracksPlayedSinceStart?: number;
  isStation?: boolean;
  profileIds?: number[];
  likedSessionIds?: number[];
  completedIds: number[];
  autopilotCompletedIds?: number[];
  fallbackId: number | null;
  seedMultipliers?: Map<number, number>;
  maxSeeds?: number;
}

const clampSeedMultiplier = (mult: number | undefined): number =>
  typeof mult === "number" && Number.isFinite(mult) ? Math.min(1.6, Math.max(0.2, mult)) : 1;

/**
 * Selects prioritized, weighted seed tracks for Autopilot: preserves legacy behavior when only
 * legacy fields are supplied, and otherwise mixes stable context profile seeds (smoothly decaying
 * the non-station anchor down to a 0.5 floor, or keeping station seeds pinned at 1.1, plus up to
 * 2 distinct profile tracks at 0.95 / 0.85 when `maxSeeds > 3`) with fresh signals (session like
 * at 1.35, recent completions at 1.2 / 1.0, or 0.75× autopilot completions).
 */
export function pickWeightedAutopilotSeeds(opts: WeightedAutopilotSeedOptions): WeightedSeed[] {
  const maxSeeds =
    opts.maxSeeds !== undefined && Number.isFinite(opts.maxSeeds) ? Math.floor(opts.maxSeeds) : 3;
  if (maxSeeds <= 0) return [];

  const enhancedMode =
    Boolean(opts.isStation) ||
    opts.tracksPlayedSinceStart !== undefined ||
    opts.profileIds !== undefined ||
    opts.autopilotCompletedIds !== undefined;

  const multOf = (id: number) => clampSeedMultiplier(opts.seedMultipliers?.get(id));

  if (!enhancedMode) {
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
    const extraCompleted: { id: number; weight: number }[] = [];
    for (let i = opts.completedIds.length - 1; i >= 0; i--) {
      const id = opts.completedIds[i];
      if (!isValidTrackId(id) || seenCompleted.has(id)) continue;
      seenCompleted.add(id);
      if (seenCompleted.size <= 2) {
        addSeed(id, seenCompleted.size === 1 ? 1.2 : 1.0);
      } else if (maxSeeds > 3) {
        extraCompleted.push({ id, weight: Math.max(0.5, 1.0 - 0.15 * (seenCompleted.size - 2)) });
      } else {
        break;
      }
    }

    if (isValidTrackId(opts.anchorId) && !(opts.anchorStale && order.length >= 2)) {
      addSeed(opts.anchorId, opts.anchorStale ? 0.65 : 1.1);
    }

    for (const item of extraCompleted) {
      if (order.length >= maxSeeds) break;
      addSeed(item.id, item.weight);
    }

    if (order.length < 2) {
      addSeed(opts.fallbackId, 0.9);
    }

    return order.slice(0, maxSeeds).map((id) => ({ id, weight: weights.get(id)! * multOf(id) }));
  }

  const anchorId = isValidTrackId(opts.anchorId) ? opts.anchorId : null;
  let anchorWeight = 1.1;
  if (!opts.isStation) {
    if (opts.tracksPlayedSinceStart !== undefined && Number.isFinite(opts.tracksPlayedSinceStart)) {
      const played = Math.max(0, opts.tracksPlayedSinceStart);
      anchorWeight = Math.max(0.5, 1.1 - 0.04 * Math.max(0, played - 2));
    } else if (opts.anchorStale) {
      anchorWeight = 0.65;
    }
  }

  const profilePool: { id: number; weight: number }[] = [];
  const extraProfilePool: { id: number; weight: number }[] = [];
  const profileSeen = new Set<number>();
  if (anchorId !== null) {
    profileSeen.add(anchorId);
    profilePool.push({ id: anchorId, weight: anchorWeight });
  }
  const profileIds = opts.profileIds ?? [];
  let distinctProfileIdx = 0;
  for (let i = profileIds.length - 1; i >= 0; i--) {
    const id = profileIds[i];
    if (!isValidTrackId(id) || profileSeen.has(id)) continue;
    profileSeen.add(id);
    if (maxSeeds > 3) {
      if (distinctProfileIdx === 0) {
        profilePool.push({ id, weight: 0.95 });
      } else if (distinctProfileIdx === 1) {
        profilePool.push({ id, weight: 0.85 });
      } else {
        const extraWeight = Math.max(0.5, 0.85 - 0.1 * (distinctProfileIdx - 1));
        extraProfilePool.push({ id, weight: extraWeight });
      }
      distinctProfileIdx++;
    } else {
      profilePool.push({ id, weight: 1.0 });
    }
  }

  const freshPool: { id: number; weight: number }[] = [];
  const freshWeights = new Map<number, number>();
  const pushFresh = (id: number | null | undefined, weight: number) => {
    if (!isValidTrackId(id)) return;
    const prev = freshWeights.get(id);
    if (prev === undefined) {
      freshWeights.set(id, weight);
      freshPool.push({ id, weight });
    } else if (weight > prev) {
      freshWeights.set(id, weight);
      const item = freshPool.find((x) => x.id === id);
      if (item) item.weight = weight;
    }
  };

  const liked = opts.likedSessionIds ?? [];
  for (let i = liked.length - 1; i >= 0; i--) {
    const id = liked[i];
    if (isValidTrackId(id)) {
      pushFresh(id, 1.35);
      break;
    }
  }

  const seenCompleted = new Set<number>();
  for (let i = opts.completedIds.length - 1; i >= 0 && seenCompleted.size < 2; i--) {
    const id = opts.completedIds[i];
    if (!isValidTrackId(id) || seenCompleted.has(id)) continue;
    seenCompleted.add(id);
    pushFresh(id, seenCompleted.size === 1 ? 1.2 : 1.0);
  }

  const apCompleted = opts.autopilotCompletedIds ?? [];
  const seenApCompleted = new Set<number>();
  for (let i = apCompleted.length - 1; i >= 0 && seenApCompleted.size < 2; i--) {
    const id = apCompleted[i];
    if (!isValidTrackId(id) || seenApCompleted.has(id)) continue;
    seenApCompleted.add(id);
    pushFresh(id, (seenApCompleted.size === 1 ? 1.2 : 1.0) * 0.75);
  }

  const weights = new Map<number, number>();
  const order: number[] = [];
  const addSelected = (id: number, weight: number) => {
    const prev = weights.get(id);
    if (prev === undefined) {
      weights.set(id, weight);
      order.push(id);
    } else if (weight > prev) {
      weights.set(id, weight);
    }
  };

  const distinctFresh = freshPool.find((f) => f.id !== anchorId);
  const reserveFresh = maxSeeds >= 2 && distinctFresh !== undefined ? 1 : 0;
  const profileTarget = Math.min(2, maxSeeds - reserveFresh);

  for (const p of profilePool) {
    if (order.length >= profileTarget) break;
    const freshBoost = freshWeights.get(p.id);
    addSelected(p.id, freshBoost !== undefined && freshBoost > p.weight ? freshBoost : p.weight);
  }

  if (order.length < maxSeeds) {
    for (const f of freshPool) {
      if (weights.has(f.id)) {
        addSelected(f.id, f.weight);
      } else {
        addSelected(f.id, f.weight);
        break;
      }
    }
  }

  for (const p of profilePool) {
    if (order.length >= maxSeeds) break;
    const freshBoost = freshWeights.get(p.id);
    addSelected(p.id, freshBoost !== undefined && freshBoost > p.weight ? freshBoost : p.weight);
  }
  for (const f of freshPool) {
    if (order.length >= maxSeeds) break;
    addSelected(f.id, f.weight);
  }
  for (const p of extraProfilePool) {
    if (order.length >= maxSeeds) break;
    const freshBoost = freshWeights.get(p.id);
    addSelected(p.id, freshBoost !== undefined && freshBoost > p.weight ? freshBoost : p.weight);
  }
  if (order.length < 2 && isValidTrackId(opts.fallbackId)) {
    addSelected(opts.fallbackId, 0.9);
  }

  return order.slice(0, maxSeeds).map((id) => ({ id, weight: weights.get(id)! * multOf(id) }));
}

export interface RankAutopilotOptions {
  recentIds: Set<number>;
  recentTitleKeys: Set<string>;
  tailArtists: string[];
  skippedArtists: Map<string, number>;
  softPenalizedArtists?: Map<string, number>;
  penalizedGenreFamilies?: Map<string, number>;
  penalizedTags?: Map<string, number>;
  keyOf?: (track: Track) => string;
  anchorDurationMs?: number;
  anchorAltered?: boolean;
  limit?: number;
  rng?: () => number;
  seedIds?: number[];
  seedWeights?: number[];
  seedTracks?: Track[];
  boostedArtists?: Map<string, number>;
  likedIds?: Set<number>;
  familiarArtists?: Set<string>;
  rejectedIds?: Set<number>;
  mode?: AutopilotMode;
  scoringVersion?: AutopilotScoringVersion;
  temperature?: number;
  isFirstBatch?: boolean;
  preferFullPlayable?: boolean;
  maxPerArtist?: number;
  cooldownWindow?: number;
  stationArtistKey?: string | null;
  stationUserId?: number | null;
  stationAutoCount?: number;
  stationPrimaryCount?: number;
  lastPickedWasGuest?: boolean;
  lastGuestGlobalSlot?: number | null;
}

export interface OrderBatchOptions {
  tailArtists?: string[];
  cooldownWindow?: number;
  keyOf?: (track: Track) => string;
}

interface CoherentFeatures {
  artist: string;
  family: GenreFamily | null;
  tags: Set<string>;
  script: TrackScript;
  logPlays: number | null;
  durationMs: number;
}

function transitionSimilarity(prev: CoherentFeatures, cand: CoherentFeatures): number {
  let sim = 0;
  if (prev.family !== null && prev.family === cand.family) sim += 1.5;
  if (prev.tags.size > 0 && cand.tags.size > 0) {
    let shared = 0;
    for (const tag of cand.tags) {
      if (prev.tags.has(tag)) shared++;
    }
    sim += Math.min(1.0, shared * 0.5);
  }
  if (prev.script !== "mixed" && prev.script === cand.script) sim += 0.8;
  if (prev.logPlays !== null && cand.logPlays !== null && Math.abs(prev.logPlays - cand.logPlays) <= 1.0) {
    sim += 0.6;
  }
  if (prev.durationMs > 0 && cand.durationMs > 0) {
    const ratio = cand.durationMs / prev.durationMs;
    if (ratio >= 0.65 && ratio <= 1.5) sim += 0.4;
  }
  return sim;
}

function orderCoherentIndices(tracks: Track[], opts?: OrderBatchOptions): number[] {
  if (tracks.length <= 2) return tracks.map((_, i) => i);

  const keyOf = opts?.keyOf ?? primaryArtistKey;
  const cooldownSize = opts?.cooldownWindow ?? 4;
  const features: CoherentFeatures[] = tracks.map((track) => {
    const tags = new Set<string>();
    if (track.tags) {
      for (const tag of track.tags) {
        const norm = collapseWords(stripDiacritics(tag));
        if (norm) tags.add(norm);
      }
    }
    const logPlays =
      typeof track.plays === "number" && Number.isFinite(track.plays) && track.plays >= 0
        ? Math.log10(track.plays + 1)
        : null;
    return {
      artist: keyOf(track),
      family: classifyTrackGenreFamily(track.genre, track.tags),
      tags,
      script: detectTrackScript(track.title, track.artist),
      logPlays,
      durationMs: track.durationMs,
    };
  });

  const orderedIndices: number[] = [0];
  const remaining: number[] = [];
  for (let i = 1; i < tracks.length; i++) remaining.push(i);
  const recentArtists = [...(opts?.tailArtists ?? []), features[0]!.artist];

  while (remaining.length > 0) {
    const prevFeature = features[orderedIndices[orderedIndices.length - 1]!]!;
    const cooldownWindow = cooldownSize > 0 ? recentArtists.slice(-cooldownSize) : [];
    const eligiblePos: number[] = [];
    for (let r = 0; r < remaining.length; r++) {
      const artist = features[remaining[r]!]!.artist;
      if (!artist || !cooldownWindow.includes(artist)) {
        eligiblePos.push(r);
      }
    }
    if (eligiblePos.length === 0) {
      for (let r = 0; r < remaining.length; r++) eligiblePos.push(r);
    }

    let bestPos = eligiblePos[0]!;
    let bestSim = -Infinity;
    for (const r of eligiblePos) {
      const sim = transitionSimilarity(prevFeature, features[remaining[r]!]!);
      if (sim > bestSim) {
        bestSim = sim;
        bestPos = r;
      }
    }

    const [chosenIdx] = remaining.splice(bestPos, 1);
    orderedIndices.push(chosenIdx!);
    recentArtists.push(features[chosenIdx!]!.artist);
  }

  return orderedIndices;
}

/**
 * Keeps `tracks[0]` anchored first and greedily chains the remaining tracks to maximize smooth
 * transition similarity (genre family, shared tags, script, play count, and duration) while
 * preserving the artist cooldown window whenever possible.
 */
export function orderBatchCoherently(tracks: Track[], opts?: OrderBatchOptions): Track[] {
  return orderCoherentIndices(tracks, opts).map((i) => tracks[i]!);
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

function sampleSoftmaxIndex(
  eligibleIndices: number[],
  getScore: (poolIndex: number) => number,
  temperature: number,
  topK: number,
  rng: () => number,
): number {
  const first = eligibleIndices[0]!;
  if (temperature <= 0 || eligibleIndices.length <= 1) return first;

  const top = eligibleIndices.slice(0, topK);
  if (top.length <= 1) return first;

  const maxScore = getScore(top[0]!);
  const weights: number[] = [];
  let sumWeights = 0;
  for (const poolIdx of top) {
    const w = Math.exp((getScore(poolIdx) - maxScore) / temperature);
    weights.push(w);
    sumWeights += w;
  }
  if (!(sumWeights > 0) || !Number.isFinite(sumWeights)) return first;

  const rawRng = rng();
  const u = Number.isFinite(rawRng) ? Math.min(Math.max(rawRng, 0), 0.9999999999999999) : 0;
  const target = u * sumWeights;
  let acc = 0;
  for (let i = 0; i < top.length; i++) {
    acc += weights[i]!;
    if (target < acc) return top[i]!;
  }
  return top[top.length - 1]!;
}

/**
 * Deduplicates, filters, scores (RRF + co-occurrence, playability, genre/tag coherence, duration
 * proximity, engagement, mode, and user feedback), and returns selected tracks together with their
 * provenance seed IDs, classified genre family, and component score breakdown.
 */
export function rankAutopilotCandidatesDetailed(
  seedLists: Track[][],
  opts: RankAutopilotOptions,
): RankedAutopilotCandidate[] {
  const limit = opts.limit ?? 8;
  if (limit <= 0 || seedLists.length === 0) return [];

  const scoringVersion: AutopilotScoringVersion = opts.scoringVersion ?? "v3";
  const isV3 = scoringVersion === "v3";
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
  const baseTemperature = opts.temperature ?? DEFAULT_TEMPERATURE[mode];
  const temperature = isV3 && opts.isFirstBatch ? baseTemperature * 0.5 : baseTemperature;

  const seedGenres = new Set<string>();
  const seedFamilies = new Set<GenreFamily>();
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
    const fam = isV3 ? classifyTrackGenreFamily(st.genre, st.tags) : classifyGenreFamily(st.genre);
    if (fam) seedFamilies.add(fam);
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

  const stationKey = opts.stationArtistKey ? normalizeSingleArtistToken(opts.stationArtistKey) : "";
  const isStationMode = stationKey.length > 0;

  let candidateEntries = entries;
  if (mode === "discovery" && opts.likedIds && opts.likedIds.size > 0) {
    if (isStationMode) {
      const primaryEntries = entries.filter((entry) =>
        isArtistMatch(entry.track, stationKey, opts.stationUserId),
      );
      const guestEntries = entries.filter(
        (entry) => !isArtistMatch(entry.track, stationKey, opts.stationUserId),
      );
      const unlikedPrimary = primaryEntries.filter((entry) => !entry.isLiked);
      const unlikedGuests = guestEntries.filter((entry) => !entry.isLiked);
      const keepPrimary =
        unlikedPrimary.length >= Math.ceil(limit * 0.9) ? unlikedPrimary : primaryEntries;
      const keepGuests =
        unlikedGuests.length >= Math.max(1, Math.ceil(limit * 0.1)) ? unlikedGuests : guestEntries;
      candidateEntries = [...keepPrimary, ...keepGuests];
    } else {
      const nonLiked = entries.filter((entry) => !entry.isLiked);
      if (nonLiked.length >= limit) {
        candidateEntries = nonLiked;
      }
    }
  }

  if (isV3 && preferFullPlayable) {
    if (isStationMode) {
      const primaryEntries = candidateEntries.filter((entry) =>
        isArtistMatch(entry.track, stationKey, opts.stationUserId),
      );
      const guestEntries = candidateEntries.filter(
        (entry) => !isArtistMatch(entry.track, stationKey, opts.stationUserId),
      );
      const primaryOk = primaryEntries.filter((entry) => entry.track.playability === "ok");
      const guestOk = guestEntries.filter((entry) => entry.track.playability === "ok");
      const keepPrimary =
        primaryOk.length >= Math.max(1, Math.ceil(limit * 0.9)) ? primaryOk : primaryEntries;
      const keepGuests =
        guestOk.length >= Math.max(1, Math.ceil(limit * 0.1)) ? guestOk : guestEntries;
      candidateEntries = [...keepPrimary, ...keepGuests];
    } else {
      const okOnly = candidateEntries.filter((entry) => entry.track.playability === "ok");
      if (okOnly.length >= limit) {
        candidateEntries = okOnly;
      }
    }
  }

  const dominantSeedScript = isV3 ? resolveDominantSeedScript(seedTracks) : null;
  const seedMedianLogPlays = isV3 ? medianSeedLogPlays(seedTracks) : null;
  const penalizedTags = new Map<string, number>();
  if (isV3 && opts.penalizedTags) {
    for (const [rawTag, w] of opts.penalizedTags) {
      if (typeof w !== "number" || !Number.isFinite(w) || w <= 0) continue;
      const norm = collapseWords(stripDiacritics(rawTag));
      if (norm) penalizedTags.set(norm, (penalizedTags.get(norm) ?? 0) + w);
    }
  }
  const localSoftPenalties = new Map<string, number>();
  if (opts.softPenalizedArtists) {
    for (const [rawKey, rawRemaining] of opts.softPenalizedArtists) {
      if (typeof rawRemaining !== "number" || !Number.isFinite(rawRemaining) || rawRemaining <= 0) continue;
      const norm = normalizePenaltyArtistKey(rawKey);
      if (!norm) continue;
      const clamped = Math.min(SOFT_ARTIST_PENALTY_DURATION, rawRemaining);
      localSoftPenalties.set(norm, Math.max(localSoftPenalties.get(norm) ?? 0, clamped));
    }
  }

  const countTagMatches = (track: Track): number => {
    if (seedTags.size === 0 || !track.tags || track.tags.length === 0) return 0;
    const seen = new Set<string>();
    let matches = 0;
    for (const tag of track.tags) {
      const norm = collapseWords(stripDiacritics(tag));
      if (norm && !seen.has(norm) && seedTags.has(norm)) {
        seen.add(norm);
        matches++;
      }
    }
    return matches;
  };

  interface SeedGroupStats {
    bestRank: number;
    bestWeightedRrf: number;
    listCount: number;
  }

  const canonicalSeedKey = (seedIndex: number): number => {
    const explicitId = opts.seedIds?.[seedIndex];
    if (isValidTrackId(explicitId)) return explicitId;
    const trackId = seedTracks[seedIndex]?.id;
    if (isValidTrackId(trackId)) return trackId;
    return -(seedIndex + 1);
  };

  let prepared = candidateEntries.map((entry) => {
    const candFamily = isV3
      ? classifyTrackGenreFamily(entry.track.genre, entry.track.tags)
      : classifyGenreFamily(entry.track.genre);
    const tagMatches = countTagMatches(entry.track);
    const candScript = detectTrackScript(entry.track.title, entry.track.artist);
    const scriptMismatch =
      dominantSeedScript !== null && candScript !== "mixed" && candScript !== dominantSeedScript;

    const hasFamilyMatch = candFamily !== null && seedFamilies.has(candFamily);
    let isAdjacentFamily = false;
    if (!hasFamilyMatch && candFamily !== null && seedFamilies.size > 0) {
      for (const sf of seedFamilies) {
        if (areAdjacentGenreFamilies(candFamily, sf)) {
          isAdjacentFamily = true;
          break;
        }
      }
    }
    const hardGenreMismatch =
      isV3 && candFamily !== null && seedFamilies.size > 0 && !hasFamilyMatch && !isAdjacentFamily;

    const seedGroups = new Map<number, SeedGroupStats>();
    if (isV3) {
      for (const [seedIndex, rank] of entry.seedRanks) {
        const key = canonicalSeedKey(seedIndex);
        const weight = opts.seedWeights?.[seedIndex] ?? 1;
        const weightedRrf = weight * (42 / (12 + rank));
        const existingGroup = seedGroups.get(key);
        if (existingGroup) {
          if (rank < existingGroup.bestRank) existingGroup.bestRank = rank;
          if (weightedRrf > existingGroup.bestWeightedRrf) existingGroup.bestWeightedRrf = weightedRrf;
          existingGroup.listCount++;
        } else {
          seedGroups.set(key, {
            bestRank: rank,
            bestWeightedRrf: weightedRrf,
            listCount: 1,
          });
        }
      }
    }

    let singleUniqueSeedLowRank = false;
    if (isV3 && seedGroups.size === 1) {
      for (const group of seedGroups.values()) {
        if (group.bestRank >= 18) singleUniqueSeedLowRank = true;
      }
    }

    const isStationPrimary = isStationMode && isArtistMatch(entry.track, stationKey, opts.stationUserId);

    const isOutlier =
      isV3 &&
      !isStationPrimary &&
      singleUniqueSeedLowRank &&
      !hasFamilyMatch &&
      tagMatches === 0 &&
      (scriptMismatch || hardGenreMismatch);

    return {
      entry,
      candFamily,
      hasFamilyMatch,
      isAdjacentFamily,
      hardGenreMismatch,
      seedGroups,
      tagMatches,
      scriptMismatch,
      isStationPrimary,
      isOutlier,
    };
  });

  if (isV3) {
    const nonOutliers = prepared.filter((item) => !item.isOutlier);
    if (nonOutliers.length > 0) {
      prepared = nonOutliers;
    }
  }

  const scored = prepared.map(
    ({
      entry,
      candFamily,
      hasFamilyMatch,
      isAdjacentFamily,
      hardGenreMismatch,
      seedGroups,
      tagMatches,
      scriptMismatch,
      isStationPrimary,
    }) => {
      const { track } = entry;
      const candGenre = track.genre ? collapseWords(stripDiacritics(track.genre)) : "";

      let rrf = 0;
      let coOccurrence: number;
      if (isV3) {
        for (const group of seedGroups.values()) {
          rrf += group.bestWeightedRrf;
          if (group.listCount >= 2) rrf += 0.35;
        }
        coOccurrence = Math.max(0, seedGroups.size - 1) * 1.8;
      } else {
        for (const [seedIndex, rank] of entry.seedRanks) {
          const weight = opts.seedWeights?.[seedIndex] ?? 1;
          rrf += weight * (12 / (12 + rank));
        }
        coOccurrence = (entry.seedRanks.size - 1) * 2.5;
      }

      const playabilityBonus = preferFullPlayable
        ? (isV3 ? PLAYABILITY_SCORE_V3 : PLAYABILITY_SCORE_V2)[track.playability]
        : 0;

      let genreTagScore = 0;
      if (isV3) {
        if (hasFamilyMatch) genreTagScore += 0.8;
        else if (isAdjacentFamily) genreTagScore -= 0.5;
        else if (hardGenreMismatch) genreTagScore -= 2.2;
        if (candGenre && !seedIsSpoken && SPOKEN_GENRE_RE.test(candGenre)) genreTagScore -= 2.0;
        if (candFamily && opts.penalizedGenreFamilies) {
          const famPenalty = opts.penalizedGenreFamilies.get(candFamily);
          if (typeof famPenalty === "number" && Number.isFinite(famPenalty) && famPenalty > 0) {
            genreTagScore -= Math.min(1.5, famPenalty * 0.6);
          }
        }
        if (penalizedTags.size > 0 && track.tags && track.tags.length > 0) {
          let sumPenalizedTagWeight = 0;
          const seenPenalized = new Set<string>();
          for (const tag of track.tags) {
            const norm = collapseWords(stripDiacritics(tag));
            if (!norm || seenPenalized.has(norm)) continue;
            seenPenalized.add(norm);
            const tagWeight = penalizedTags.get(norm);
            if (tagWeight !== undefined) sumPenalizedTagWeight += tagWeight;
          }
          if (sumPenalizedTagWeight > 0) {
            genreTagScore -= Math.min(1.0, sumPenalizedTagWeight * 0.35);
          }
        }
      } else if (candGenre) {
        if (seedGenres.has(candGenre)) genreTagScore += 1.2;
        if (!seedIsSpoken && SPOKEN_GENRE_RE.test(candGenre)) genreTagScore -= 2.0;
      }

      if (tagMatches > 0) {
        genreTagScore += isV3 ? Math.min(1.2, tagMatches * 0.4) : Math.min(0.8, tagMatches * 0.4);
      }

    const dur = track.durationMs;
    let durationScore = 0;
    if (!longAnchor && dur >= 60_000 && dur <= 600_000) durationScore += isV3 ? 0.4 : 1.0;
    if (targetDurationMs !== null && dur >= targetDurationMs * 0.5 && dur <= targetDurationMs * 1.8) {
      durationScore += isV3 ? 0.3 : 0.4;
    }
    if ((dur > 0 && dur < 45_000) || (!longAnchor && dur > 720_000)) {
      durationScore -= 2.0;
    }

    let engagementScore = 0;
    if (typeof track.plays === "number" && Number.isFinite(track.plays) && track.plays >= 0) {
      if (track.plays < 50) {
        engagementScore -= isV3 ? 0.6 : 0.8;
      } else {
        engagementScore += isV3
          ? Math.min(0.3, Math.log10(track.plays + 1) * 0.05)
          : Math.min(0.4, Math.log10(track.plays + 1) * 0.07);
        if (
          typeof track.likes === "number" &&
          Number.isFinite(track.likes) &&
          track.likes >= 0 &&
          track.plays > 0
        ) {
          engagementScore += isV3
            ? Math.min(0.2, Math.max(0, (track.likes / track.plays) * 4))
            : Math.min(0.25, Math.max(0, (track.likes / track.plays) * 5));
        }
      }
    }

    let modeBonus = 0;
    if (mode === "discovery") {
      if (opts.familiarArtists && !hasArtist(opts.familiarArtists, entry.artist, entry.rawArtist)) {
        modeBonus += isV3 ? 0.5 : 0.6;
      }
      if (entry.isLiked) modeBonus -= isV3 ? 1.2 : 1.5;
    } else if (mode === "familiar") {
      if (hasArtist(opts.familiarArtists, entry.artist, entry.rawArtist) || entry.isLiked) {
        modeBonus += isV3 ? 1.0 : 1.4;
      }
    }

    const skipPenalty = (isV3 ? -4.5 : -4) * lookupArtistMap(opts.skippedArtists, entry.artist, entry.rawArtist);
    const artistBoost = isV3
      ? 1.2 * Math.min(2, lookupArtistMap(opts.boostedArtists, entry.artist, entry.rawArtist))
      : 2.2 * Math.min(3, lookupArtistMap(opts.boostedArtists, entry.artist, entry.rawArtist));
    const scriptPenalty = isV3 && scriptMismatch ? -1.5 : 0;
    let popularityPenalty = 0;
    if (isV3 && seedMedianLogPlays !== null && typeof track.plays === "number" && Number.isFinite(track.plays) && track.plays >= 0) {
      const diff = Math.log10(track.plays + 1) - seedMedianLogPlays;
      if (diff > 1.3) {
        popularityPenalty = -Math.min(2.0, (diff - 1.3) * 0.9);
      } else if (diff < -2.0) {
        popularityPenalty = -Math.min(1.5, (-diff - 2.0) * 0.75);
      }
    }
    const jitter = isV3 ? 0 : rng() * (mode === "discovery" ? 1.5 : 1.0);

    const deterministicTotal =
      rrf +
      coOccurrence +
      playabilityBonus +
      genreTagScore +
      durationScore +
      engagementScore +
      modeBonus +
      scriptPenalty +
      popularityPenalty +
      skipPenalty +
      artistBoost;
    const score = deterministicTotal + jitter;

    const seedIds: number[] = [];
    for (let seedIndex = 0; seedIndex < seedLists.length; seedIndex++) {
      if (!entry.seedRanks.has(seedIndex)) continue;
      const id = opts.seedIds?.[seedIndex] ?? seedTracks[seedIndex]?.id;
      if (isValidTrackId(id) && !seedIds.includes(id)) seedIds.push(id);
    }

    const isWorthyGuest =
      !isStationPrimary &&
      skipPenalty >= 0 &&
      scriptPenalty >= 0 &&
      !hardGenreMismatch &&
      playabilityBonus >= 0 &&
      score > 0;

    return {
      ...entry,
      seedIds,
      genreFamily: candFamily,
      isStationPrimary,
      isWorthyGuest,
      breakdown: {
        rrf,
        coOccurrence,
        playability: playabilityBonus,
        genreTag: genreTagScore,
        duration: durationScore,
        engagement: engagementScore,
        modeBonus,
        scriptPenalty,
        popularityPenalty,
        skipPenalty,
        softArtistPenalty: 0,
        artistBoost,
        total: score,
      },
      score,
    };
  });

  scored.sort((a, b) => b.score - a.score);

  const selected: RankedAutopilotCandidate[] = [];
  const recentArtists = [...opts.tailArtists];
  const artistCounts = new Map<string, number>();
  const pool = [...scored];

  let stationAutoCount = Math.max(0, Math.floor(opts.stationAutoCount ?? 0));
  let stationPrimaryCount = Math.min(
    stationAutoCount,
    Math.max(0, Math.floor(opts.stationPrimaryCount ?? stationAutoCount)),
  );
  let prevWasGuest = Boolean(opts.lastPickedWasGuest);
  const rawLastGuestSlot = opts.lastGuestGlobalSlot;
  let lastGuestGlobalSlot: number | null =
    typeof rawLastGuestSlot === "number" &&
    Number.isFinite(rawLastGuestSlot) &&
    rawLastGuestSlot >= 0 &&
    Math.floor(rawLastGuestSlot) < stationAutoCount
      ? Math.floor(rawLastGuestSlot)
      : prevWasGuest && stationAutoCount > 0
        ? stationAutoCount - 1
        : null;
  const guestsInBlock = new Map<number, number>();
  if (lastGuestGlobalSlot !== null) {
    guestsInBlock.set(Math.floor(lastGuestGlobalSlot / 10), 1);
  }

  while (selected.length < limit && pool.length > 0) {
    const cooldownWindow = cooldownSize > 0 ? recentArtists.slice(-cooldownSize) : [];
    const softPenaltiesByPoolIdx =
      localSoftPenalties.size > 0
        ? pool.map((candidate) => {
            const rem = lookupArtistMap(localSoftPenalties, candidate.artist, candidate.rawArtist);
            if (rem <= 0) return 0;
            return (
              -SOFT_ARTIST_PENALTY_WEIGHT *
              (Math.min(SOFT_ARTIST_PENALTY_DURATION, rem) / SOFT_ARTIST_PENALTY_DURATION)
            );
          })
        : null;

    const collectEligible = (predicate: (candidate: (typeof pool)[number], index: number) => boolean) => {
      const indices: number[] = [];
      for (let i = 0; i < pool.length; i++) {
        if (predicate(pool[i]!, i)) indices.push(i);
      }
      return indices;
    };

    const guestFitsCapAndCooldown = (candidate: (typeof pool)[number]): boolean => {
      if (!candidate.artist) return true;
      const inCooldown = cooldownWindow.includes(candidate.artist);
      const atCap = (artistCounts.get(candidate.artist) ?? 0) >= maxPerArtist;
      return !inCooldown && !atCap;
    };

    let eligible: number[];
    let deviationReason: string | null = null;

    if (isStationMode) {
      const globalSlot = stationAutoCount;
      const currentBlock = Math.floor(globalSlot / 10);
      const guestsSoFar = stationAutoCount - stationPrimaryCount;
      const maxGuestsSoFar = currentBlock + 1;
      const primaryIndices = collectEligible((candidate) => candidate.isStationPrimary);

      if (primaryIndices.length > 0) {
        const guestAllowedNow =
          globalSlot >= 3 &&
          !prevWasGuest &&
          guestsSoFar < maxGuestsSoFar &&
          (guestsInBlock.get(currentBlock) ?? 0) === 0 &&
          (lastGuestGlobalSlot === null || globalSlot - lastGuestGlobalSlot >= 6);

        if (guestAllowedNow) {
          eligible = collectEligible((candidate, i) => {
            if (candidate.isStationPrimary) return true;
            const soft = softPenaltiesByPoolIdx ? softPenaltiesByPoolIdx[i]! : 0;
            return candidate.isWorthyGuest && soft === 0 && guestFitsCapAndCooldown(candidate);
          });
        } else {
          eligible = primaryIndices;
        }
      } else {
        deviationReason = "primary_catalog_exhausted";
        eligible = collectEligible((candidate, i) => {
          const soft = softPenaltiesByPoolIdx ? softPenaltiesByPoolIdx[i]! : 0;
          return candidate.isWorthyGuest && soft === 0 && guestFitsCapAndCooldown(candidate);
        });
        if (eligible.length === 0) {
          eligible = collectEligible((candidate) => guestFitsCapAndCooldown(candidate));
        }
        if (eligible.length === 0) {
          eligible = collectEligible((candidate) => !candidate.artist || !cooldownWindow.includes(candidate.artist));
        }
        if (eligible.length === 0) {
          eligible = pool.map((_, i) => i);
        }
      }
    } else {
      eligible = collectEligible((candidate) => guestFitsCapAndCooldown(candidate));
      // Relax maxPerArtist first while keeping the cooldown window intact.
      if (eligible.length === 0) {
        eligible = collectEligible((candidate) => !candidate.artist || !cooldownWindow.includes(candidate.artist));
      }
      // Relax the artist cooldown only when every remaining candidate is inside the cooldown window.
      if (eligible.length === 0) {
        eligible = pool.map((_, i) => i);
      }
    }

    if (softPenaltiesByPoolIdx) {
      eligible.sort((a, b) => {
        const diff = pool[b]!.score + softPenaltiesByPoolIdx[b]! - (pool[a]!.score + softPenaltiesByPoolIdx[a]!);
        return diff !== 0 ? diff : a - b;
      });
    }

    const effectiveScore = (poolIndex: number): number =>
      pool[poolIndex]!.score + (softPenaltiesByPoolIdx ? softPenaltiesByPoolIdx[poolIndex]! : 0);

    const idx =
      scoringVersion === "v3"
        ? sampleSoftmaxIndex(eligible, effectiveScore, temperature, softmaxTopK(mode), rng)
        : eligible[0]!;

    const pickedSoftPenalty = softPenaltiesByPoolIdx ? softPenaltiesByPoolIdx[idx]! : 0;
    const [picked] = pool.splice(idx, 1);
    const pickedTotal = picked!.score + pickedSoftPenalty;
    selected.push({
      track: picked!.track,
      seedIds: picked!.seedIds,
      genreFamily: picked!.genreFamily,
      breakdown: {
        ...picked!.breakdown,
        softArtistPenalty: pickedSoftPenalty,
        total: pickedTotal,
      },
      ...(deviationReason !== null ? { stationDeviationReason: deviationReason } : {}),
    });
    recentArtists.push(picked!.artist);
    if (picked!.artist && (!isStationMode || !picked!.isStationPrimary)) {
      artistCounts.set(picked!.artist, (artistCounts.get(picked!.artist) ?? 0) + 1);
    }
    if (isStationMode) {
      const pickedIsPrimary = picked!.isStationPrimary;
      const pickedSlot = stationAutoCount;
      stationAutoCount++;
      if (pickedIsPrimary) {
        stationPrimaryCount++;
      } else {
        lastGuestGlobalSlot = pickedSlot;
        const pickedBlock = Math.floor(pickedSlot / 10);
        guestsInBlock.set(pickedBlock, (guestsInBlock.get(pickedBlock) ?? 0) + 1);
      }
      prevWasGuest = !pickedIsPrimary;
    }
    if (localSoftPenalties.size > 0) {
      decaySoftArtistPenalties(localSoftPenalties, 1);
    }
  }

  if (isV3 && !isStationMode && selected.length > 2) {
    const order = orderCoherentIndices(
      selected.map((item) => item.track),
      { tailArtists: opts.tailArtists, cooldownWindow: cooldownSize, keyOf },
    );
    return order.map((idx) => selected[idx]!);
  }

  return selected;
}

/**
 * Deduplicates, filters, scores (RRF + co-occurrence, playability, genre/tag coherence, duration proximity, engagement,
 * mode, and user feedback), and orders related-track candidates while enforcing artist caps and cooldown windows.
 */
export function rankAutopilotCandidates(seedLists: Track[][], opts: RankAutopilotOptions): Track[] {
  return rankAutopilotCandidatesDetailed(seedLists, opts).map((item) => item.track);
}

/**
 * Ranks a single fallback candidate pool (such as shuffled user likes or downloaded offline tracks)
 * using zero RRF weight so arbitrary storage/page order does not override playability, genre vibe,
 * `rejectedIds`, `softPenalizedArtists`, or station pacing rules.
 */
export function rankFallbackCandidatesDetailed(
  tracks: Track[],
  opts: RankAutopilotOptions,
): RankedAutopilotCandidate[] {
  if (tracks.length === 0) return [];
  return rankAutopilotCandidatesDetailed([tracks], {
    ...opts,
    seedWeights: opts.seedWeights ?? [0],
  });
}

/**
 * Ranks a single fallback candidate pool (`likes`, `offline`, etc.) while enforcing `rejectedIds`,
 * `softPenalizedArtists`, and station pacing rules.
 */
export function rankFallbackCandidates(tracks: Track[], opts: RankAutopilotOptions): Track[] {
  return rankFallbackCandidatesDetailed(tracks, opts).map((item) => item.track);
}
