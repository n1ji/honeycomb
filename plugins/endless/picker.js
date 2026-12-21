// Chooses the next songs for the endless queue. Nothing in here talks to Honeycomb.

/** @typedef {import("../../src/api").Track} Track */

const HALF_DAY = 12 * 3600;
const ARTIST_GAP = 4;

export const FORGOTTEN_ALBUM_BONUS = 1;

export const PRESETS = {
  balanced: { grit: 34, punch: 33, density: 33 },
  guitars: { grit: 60, punch: 15, density: 25 },
  drums: { grit: 15, punch: 65, density: 20 },
  dense: { grit: 25, punch: 20, density: 55 },
};

const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));

/** @param {string | null | undefined} text */
export const genresOf = (text) =>
  (text ?? "")
    .split(/[;,/]/)
    .map((g) => g.trim().toLowerCase())
    .filter(Boolean);

/** @param {{ grit?: number, punch?: number, density?: number } | null | undefined} weights */
export const normalizeWeights = (weights) => {
  const g = Math.max(0, Number(weights?.grit) || 0);
  const p = Math.max(0, Number(weights?.punch) || 0);
  const d = Math.max(0, Number(weights?.density) || 0);
  const sum = g + p + d;
  return sum > 0 ? [g / sum, p / sum, d / sum] : [1 / 3, 1 / 3, 1 / 3];
};

/** @param {Track | null | undefined} t */
export const hasSound = (t) =>
  !!t && Number.isFinite(t.grit) && Number.isFinite(t.punch) && Number.isFinite(t.density);

/** @param {Track | null | undefined} t */
export const hardnessOf = (t, weights = PRESETS.balanced) => {
  if (!hasSound(t)) return null;
  const [wg, wp, wd] = normalizeWeights(weights);
  return wg * t.grit + wp * t.punch + wd * t.density;
};

/** How far apart two tempos are. Half and double count as the same, since measuring mixes them up. */
const tempoGap = (a, b) => {
  const octaves = Math.log2(a / b);
  return Math.abs(octaves - Math.round(octaves));
};

const artistOf = (t) => (t.albumArtist || t.artist || "").toLowerCase();
const albumKey = (t) => `${t.album}\u0000${t.albumArtist || t.artist || ""}`;
const isLiked = (t) => !!(t.loved || t.rating >= 8);

/** Keep the `k` highest-scoring `{ t, s }` entries using a min-heap (O(N log K)). */
function topK(items, k) {
  /** @type {{ t: Track, s: number }[]} */
  const heap = [];
  const siftUp = (i) => {
    while (i > 0) {
      const p = (i - 1) >> 1;
      if (heap[p].s <= heap[i].s) break;
      const tmp = heap[p];
      heap[p] = heap[i];
      heap[i] = tmp;
      i = p;
    }
  };
  const siftDown = (i) => {
    const n = heap.length;
    while (true) {
      let m = i;
      const l = i * 2 + 1;
      const r = l + 1;
      if (l < n && heap[l].s < heap[m].s) m = l;
      if (r < n && heap[r].s < heap[m].s) m = r;
      if (m === i) break;
      const tmp = heap[i];
      heap[i] = heap[m];
      heap[m] = tmp;
      i = m;
    }
  };
  return {
    push(t, s) {
      if (heap.length < k) {
        heap.push({ t, s });
        siftUp(heap.length - 1);
      } else if (s > heap[0].s) {
        heap[0] = { t, s };
        siftDown(0);
      }
    },
    sorted() {
      return heap.sort((a, b) => b.s - a.s);
    },
  };
}

/**
 * @param {Track[]} tracks what may be picked from
 * @param {object} o
 * @param {number[]} o.queue track ids already in the queue
 * @param {number} o.count how many to pick
 * @param {number} [o.familiar] 0 (hardly played) to 100 (played a lot)
 * @param {string} [o.genre] "" for any, "same" for the seed's, or a genre
 * @param {boolean} [o.lovedOnly]
 * @param {boolean} [o.forgottenAlbums] boost never-played songs from albums with another liked song
 * @param {Set<number>} [o.skipped]
 * @param {number} [o.now] Unix seconds
 * @param {() => number} [o.random]
 * @param {number} [o.seedId] explicit seed track id (defaults to queue tail)
 * @param {"follow" | "target"} [o.hardnessMode]
 * @param {number} [o.hardnessTarget] 0..100
 * @param {{ grit?: number, punch?: number, density?: number }} [o.weights]
 * @param {number} [o.nudgeHardness] session offset (-45..+45)
 * @param {number} [o.nudgeTempo] session multiplier (0.70..1.45)
 * @param {number | null} [o.nudgeBaseHardness] anchored base hardness (0..100)
 * @param {number | null} [o.nudgeBaseBpm] anchored base BPM
 * @param {boolean} [o.moreLikeThis] tighter sound/tempo matching around seed
 * @returns {number[]}
 */
export function pick(
  tracks,
  {
    queue,
    count,
    familiar = 50,
    genre = "",
    lovedOnly = false,
    forgottenAlbums = false,
    skipped = new Set(),
    now = Date.now() / 1000,
    random = Math.random,
    seedId = undefined,
    hardnessMode = "follow",
    hardnessTarget = 50,
    weights = PRESETS.balanced,
    nudgeHardness = 0,
    nudgeTempo = 1,
    nudgeBaseHardness = null,
    nudgeBaseBpm = null,
    moreLikeThis = false,
  },
) {
  if (!tracks.length || count <= 0) return [];
  // The picks follow the seed, so it must not come up again and its artist counts as just played.
  if (seedId !== undefined) queue = [...queue, seedId];

  // Look up only the seed and the last ARTIST_GAP queued tracks (<= 5 IDs) without allocating a 100k Map.
  const targetSeedId = seedId ?? queue[queue.length - 1];
  const tailIds = queue.slice(-ARTIST_GAP);
  const lookupIds = new Set(tailIds);
  if (targetSeedId !== undefined) lookupIds.add(targetSeedId);
  /** @type {Map<number, Track>} */
  const looked = new Map();
  for (let i = 0; i < tracks.length && looked.size < lookupIds.size; i++) {
    const t = tracks[i];
    if (lookupIds.has(t.id)) looked.set(t.id, t);
  }
  const seed = targetSeedId !== undefined ? looked.get(targetSeedId) : undefined;
  const seedGenres = new Set(genresOf(seed?.genre));
  const wanted = genre === "same" ? seedGenres : new Set(genresOf(genre));
  const needGenres = wanted.size > 0 || seedGenres.size > 0;

  const queued = new Set(queue);
  /** @type {Track[]} */
  const allowed = [];
  /** @type {Track[]} */
  let pool = [];
  /** @type {Set<number>} */
  const seedGenreMatches = new Set();

  for (let i = 0; i < tracks.length; i++) {
    const t = tracks[i];
    if (lovedOnly && !t.loved) continue;
    let gs = null;
    if (needGenres && t.genre) {
      gs = genresOf(t.genre);
    }
    if (wanted.size) {
      if (!gs || !gs.some((g) => wanted.has(g))) continue;
    }
    allowed.push(t);
    if (gs && seedGenres.size && gs.some((g) => seedGenres.has(g))) seedGenreMatches.add(t.id);
    if (!queued.has(t.id) && !skipped.has(t.id) && now - (t.lastPlayed ?? 0) > HALF_DAY) {
      pool.push(t);
    }
  }

  if (pool.length < count) {
    // A small library has to repeat itself: leave out only what came up last.
    const recent = new Set([...new Set(queue.slice().reverse())].slice(0, Math.floor(allowed.length / 2)));
    pool = allowed.filter((t) => !recent.has(t.id));
  }
  if (!pool.length) return [];

  /** @type {Set<string> | null} */
  let likedAlbums = null;
  /** @type {Set<string> | null} */
  let multiLikedAlbums = null;
  if (forgottenAlbums) {
    likedAlbums = new Set();
    multiLikedAlbums = new Set();
    for (let i = 0; i < tracks.length; i++) {
      const t = tracks[i];
      if (isLiked(t) && t.album) {
        const key = albumKey(t);
        if (likedAlbums.has(key)) multiLikedAlbums.add(key);
        else likedAlbums.add(key);
      }
    }
    if (!likedAlbums.size) likedAlbums = null;
  }

  let maxPlays = 1;
  for (let i = 0; i < pool.length; i++) {
    if (pool[i].playCount > maxPlays) maxPlays = pool[i].playCount;
  }
  const most = Math.log1p(maxPlays);
  const lean = (familiar - 50) / 50;

  const [wg, wp, wd] = normalizeWeights(weights);
  const seedHasSound = hasSound(seed);
  const seedArtist = seed ? artistOf(seed) : "";
  const hasHardnessNudge = Number.isFinite(nudgeHardness) && nudgeHardness !== 0;
  const useTargetHardness = !moreLikeThis && (hardnessMode === "target" || hasHardnessNudge);
  const effTargetHardness = useTargetHardness
    ? clamp(
        (hardnessMode === "target"
          ? Number.isFinite(hardnessTarget)
            ? hardnessTarget
            : 50
          : Number.isFinite(nudgeBaseHardness)
            ? nudgeBaseHardness
            : 50) + (Number.isFinite(nudgeHardness) ? nudgeHardness : 0),
        0,
        100,
      )
    : null;

  const tempoMult = Number.isFinite(nudgeTempo) && nudgeTempo > 0 ? nudgeTempo : 1;
  const targetBpm =
    !moreLikeThis && tempoMult !== 1 && Number.isFinite(nudgeBaseBpm) && nudgeBaseBpm > 0
      ? clamp(nudgeBaseBpm * tempoMult, 60, 200)
      : seed?.bpm && seed.bpm > 0
        ? seed.bpm
        : null;

  const jitter = moreLikeThis ? 0.5 : 1.5;
  const tempoWeight = moreLikeThis ? 2.0 : 1.5;
  const soundWeight = moreLikeThis ? 4.0 : 2.5;

  const score = (t) => {
    let s = random() * jitter;
    if (seedGenreMatches.has(t.id)) s += 2;
    if (seed && artistOf(t) === seedArtist) s += 0.5;
    if (seed?.year && t.year) s += Math.max(0, 1 - Math.abs(t.year - seed.year) / 15);
    if (targetBpm && t.bpm > 0) s += tempoWeight * Math.max(0, 1 - tempoGap(targetBpm, t.bpm) / 0.15);

    if (hasSound(t)) {
      if (useTargetHardness) {
        const h = wg * t.grit + wp * t.punch + wd * t.density;
        s += 3.0 * Math.max(0, 1 - Math.abs(h - effTargetHardness) / 35);
      } else if (seedHasSound) {
        const dg = t.grit - seed.grit;
        const dp = t.punch - seed.punch;
        const dd = t.density - seed.density;
        const dist = Math.sqrt(Math.max(0, wg * dg * dg + wp * dp * dp + wd * dd * dd)) / 100;
        s += soundWeight * Math.max(0, 1 - dist / 0.45);
      }
    }

    if (t.loved) s += 0.375;
    if (t.rating) s += (t.rating - 5) / (t.rating > 5 ? 10 : 5);
    if (likedAlbums && !t.playCount && !(t.rating >= 1 && t.rating <= 5) && t.album) {
      if ((isLiked(t) ? multiLikedAlbums : likedAlbums).has(albumKey(t))) s += FORGOTTEN_ALBUM_BONUS;
    }
    if (skipped.has(t.id)) s -= 3;
    return s + lean * 2 * ((2 * Math.log1p(t.playCount || 0)) / most - 1);
  };

  const k = Math.max(count * 20, 200);
  const pickFrom = (ranked) => {
    const artists = tailIds.map((id) => (looked.has(id) ? artistOf(looked.get(id)) : ""));
    const picked = [];
    while (picked.length < count && ranked.length) {
      const near = artists.slice(-ARTIST_GAP);
      const at = ranked.findIndex(({ t }) => !artistOf(t) || !near.includes(artistOf(t)));
      const [{ t }] = ranked.splice(Math.max(at, 0), 1);
      picked.push(t.id);
      artists.push(artistOf(t));
    }
    return picked;
  };

  if (pool.length <= k) {
    return pickFrom(pool.map((t) => ({ t, s: score(t) })).sort((a, b) => b.s - a.s));
  }
  const heap = topK(pool, k);
  for (let i = 0; i < pool.length; i++) {
    heap.push(pool[i], score(pool[i]));
  }
  return pickFrom(heap.sorted());
}
