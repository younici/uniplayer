import type { Track } from "@shared/types";

/** Track fields needed to identify an artist across uploads. */
export type ArtistKeyInput = {
  artist: string;
  user?: Pick<Track["user"], "id">;
  userId?: number;
};

/**
 * Normalizes a track's artist for grouping and cooldown checks, falling back to the uploader id when the artist tag
 * is blank so anonymous uploads by the same account still space apart.
 */
export function artistKey(track: ArtistKeyInput): string {
  const normalized = track.artist.trim().toLowerCase();
  if (normalized) return normalized;
  const uid = track.user?.id ?? track.userId ?? 0;
  return `u:${uid}`;
}

export interface BalancedShuffleOptions<T> {
  keyOf: (item: T) => string;
  idOf?: (item: T) => number;
  recentIds?: Set<number>;
  rng?: () => number;
}

/**
 * Eliminates adjacent identical keys in place with a single-pass nearest-valid swap so the evenly spaced order stays
 * intact as much as possible.
 */
function separateAdjacentKeys<T>(items: T[], keyOf: (item: T) => string, lockedFirstKey?: string): T[] {
  if (items.length <= 1) return items;
  const keys = items.map(keyOf);
  const suffixCounts = new Map<string, number>();
  for (const k of keys) suffixCounts.set(k, (suffixCounts.get(k) ?? 0) + 1);
  if (suffixCounts.size <= 1) return items;

  const canSwap = (i: number, j: number): boolean => {
    const ki = keys[i]!;
    const kj = keys[j]!;
    if (ki === kj) return false;

    // Check placing kj at i.
    const leftI = i > 0 ? keys[i - 1]! : lockedFirstKey;
    if (leftI !== undefined && kj === leftI) return false;
    if (j === i + 1) {
      return i + 2 >= keys.length || ki !== keys[i + 2]!;
    }
    if (i + 1 < keys.length && kj === keys[i + 1]!) return false;

    // Check placing ki at j.
    const leftJ = j > 0 ? keys[j - 1]! : lockedFirstKey;
    if (leftJ !== undefined && ki === leftJ) return false;
    if (j + 1 < keys.length && ki === keys[j + 1]!) return false;
    return true;
  };

  const unswappableBackward = new Set<string>();

  const swap = (i: number, j: number) => {
    const ki = keys[i]!;
    const kj = keys[j]!;
    if (j > i) {
      suffixCounts.set(kj, (suffixCounts.get(kj) ?? 1) - 1);
      suffixCounts.set(ki, (suffixCounts.get(ki) ?? 0) + 1);
    }
    [items[i], items[j]] = [items[j]!, items[i]!];
    [keys[i], keys[j]] = [keys[j]!, keys[i]!];
    unswappableBackward.clear();
  };

  for (let i = 0; i < items.length; i++) {
    const ki = keys[i]!;
    suffixCounts.set(ki, (suffixCounts.get(ki) ?? 1) - 1);

    const prevKey = i === 0 ? lockedFirstKey : keys[i - 1];
    if (prevKey === undefined || ki !== prevKey) continue;

    let swapped = false;
    const hasOtherAhead = (suffixCounts.get(ki) ?? 0) < items.length - 1 - i;
    if (hasOtherAhead) {
      for (let j = i + 1; j < items.length; j++) {
        if (canSwap(i, j)) {
          swap(i, j);
          swapped = true;
          break;
        }
      }
    }
    if (!swapped && !unswappableBackward.has(ki)) {
      for (let j = i - 2; j >= 0; j--) {
        if (canSwap(i, j)) {
          swap(i, j);
          swapped = true;
          break;
        }
      }
      if (!swapped) {
        // Fallback: relocate `items[i]` into an earlier gap `pos` without creating a new adjacency
        // (handles e.g. `[b, c, a, a]` -> `[b, a, c, a]`), matching Rust's `rotate_right(1)`.
        for (let pos = 0; pos < i; pos++) {
          const left = pos === 0 ? lockedFirstKey : keys[pos - 1];
          const right = keys[pos];
          if (left !== ki && right !== ki) {
            const [movedItem] = items.splice(i, 1);
            items.splice(pos, 0, movedItem!);
            const [movedKey] = keys.splice(i, 1);
            keys.splice(pos, 0, movedKey!);
            unswappableBackward.clear();
            swapped = true;
            break;
          }
        }
      }
      if (!swapped) unswappableBackward.add(ki);
    }
  }

  return items;
}

/**
 * Shuffles items like Spotify's balanced shuffle: groups by key, shuffles within each group, spreads each group across
 * `[0, 1)` with random offset and jitter, biases recently played IDs toward the second half, then cleans up any
 * remaining adjacent duplicates.
 */
export function balancedShuffle<T>(items: T[], opts: BalancedShuffleOptions<T>): T[] {
  if (items.length <= 1) return [...items];
  const rng = opts.rng ?? Math.random;
  const groups = new Map<string, T[]>();

  for (const item of items) {
    const key = opts.keyOf(item);
    let group = groups.get(key);
    if (!group) {
      group = [];
      groups.set(key, group);
    }
    group.push(item);
  }

  const placed: { item: T; pos: number }[] = [];
  for (const group of groups.values()) {
    for (let i = group.length - 1; i > 0; i--) {
      const j = Math.floor(rng() * (i + 1));
      [group[i], group[j]] = [group[j]!, group[i]!];
    }

    const offset = rng();
    for (let i = 0; i < group.length; i++) {
      const item = group[i]!;
      let pos = (((i + rng() * 0.65) / group.length + offset) % 1 + 1) % 1;
      if (opts.recentIds && opts.idOf && opts.recentIds.has(opts.idOf(item))) {
        pos = 0.55 + pos * 0.45;
      }
      placed.push({ item, pos });
    }
  }

  placed.sort((a, b) => a.pos - b.pos);
  const result = placed.map((entry) => entry.item);
  if (groups.size <= 1) return result;
  return separateAdjacentKeys(result, opts.keyOf);
}

/**
 * Reorders a small hydrated chunk so it avoids colliding with the tail artist(s) already in the queue and minimizes
 * adjacent duplicate artists inside the chunk.
 */
export function spaceBatch<T>(batch: T[], tailKeys: string[], keyOf: (item: T) => string): T[] {
  if (batch.length <= 1) {
    return [...batch];
  }

  const remaining = [...batch];
  const recent = [...tailKeys];
  const out: T[] = [];

  while (remaining.length > 0) {
    const last1 = recent[recent.length - 1];
    const window3 = recent.slice(-3);

    let pickIdx = remaining.findIndex((item) => !window3.includes(keyOf(item)));
    if (pickIdx < 0) {
      pickIdx = remaining.findIndex((item) => keyOf(item) !== last1);
    }
    if (pickIdx < 0) pickIdx = 0;

    const [picked] = remaining.splice(pickIdx, 1);
    out.push(picked!);
    recent.push(keyOf(picked!));
  }

  return separateAdjacentKeys(out, keyOf, tailKeys[tailKeys.length - 1]);
}
