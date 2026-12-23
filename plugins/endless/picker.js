// Chooses the next songs for the endless queue. Nothing in here talks to Honeycomb.

/** @typedef {import("../../src/api").Track} Track */

const HALF_DAY = 12 * 3600;
const ARTIST_GAP = 4;
const COPY_WINDOW = 200;
const COPY_SECONDS = 2;
const REF_WEIGHTS = [0.5, 0.3, 0.2];
const DIRECTION_CHANGE = 0.35;
const EPS = 1e-9;
const CURVE_HARDNESS_STEP = 3;
const CURVE_HARDNESS_CAP = 36;
const CURVE_TEMPO_STEP = 1.01;
const CURVE_TEMPO_UP_CAP = 1.15;
const CURVE_TEMPO_DOWN_CAP = 0.87;
const CURVE_SLACK = 2;
const CURVE_LEVEL_SLACK = 8;
const CURVE_AXIS_SLACK = 10;
const CURVE_STYLE_SLACK = 15;
/** The climb stops where only this many fitting songs are left beyond it. */
const CURVE_ROOM = 12;
const CURVE_LEAST = 6;
const SHORTEST = 45;
const CURVE_HARDNESS_JUMP = 15;
const CURVE_TEMPO_JUMP = 0.2;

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

const hasBpm = (t) => !!t && Number.isFinite(t.bpm) && t.bpm > 0;

/** @param {Track | null | undefined} t */
export const hardnessOf = (t, weights = PRESETS.balanced) => {
  if (!hasSound(t)) return null;
  const [wg, wp, wd] = normalizeWeights(weights);
  return wg * t.grit + wp * t.punch + wd * t.density;
};

/**
 * Target hardness and BPM for the `step`-th (1-based) song of a direction curve.
 * @param {"up" | "down"} direction
 * @param {number} baseHardness
 * @param {number | null} baseBpm
 * @param {number} step
 * @param {number} [nudgeHardness]
 * @param {number} [nudgeTempo]
 * @returns {{ hardness: number, bpm: number | null }}
 */
export function curveTarget(direction, baseHardness, baseBpm, step, nudgeHardness = 0, nudgeTempo = 1) {
  const n = Math.max(0, step);
  const up = direction === "up";
  const baseH = Number.isFinite(baseHardness) ? baseHardness : 50;
  const dh = Math.min(CURVE_HARDNESS_CAP, CURVE_HARDNESS_STEP * n);
  const nh = Number.isFinite(nudgeHardness) ? nudgeHardness : 0;
  const hardness = clamp(baseH + (up ? dh : -dh) + nh, 0, 100);

  let bpm = null;
  if (Number.isFinite(baseBpm) && baseBpm > 0) {
    const factor = up
      ? Math.min(CURVE_TEMPO_UP_CAP, CURVE_TEMPO_STEP ** n)
      : Math.max(CURVE_TEMPO_DOWN_CAP, CURVE_TEMPO_STEP ** -n);
    const nt = Number.isFinite(nudgeTempo) && nudgeTempo > 0 ? nudgeTempo : 1;
    bpm = clamp(baseBpm * factor * nt, 60, 200);
  }
  return { hardness, bpm };
}

/**
 * Whether a direction curve has reached its cap or limits at `step` and won't move further.
 * @param {"up" | "down"} direction
 * @param {number} baseHardness
 * @param {number | null} baseBpm
 * @param {number} step
 * @param {number} [nudgeHardness]
 * @param {number} [nudgeTempo]
 */
export function curveAtEnd(direction, baseHardness, baseBpm, step, nudgeHardness = 0, nudgeTempo = 1) {
  const n = Math.max(0, step);
  const up = direction === "up";
  const t = curveTarget(direction, baseHardness, baseBpm, n, nudgeHardness, nudgeTempo);
  const hardnessDone = CURVE_HARDNESS_STEP * n >= CURVE_HARDNESS_CAP || (up ? t.hardness >= 100 : t.hardness <= 0);
  const hasBaseBpm = Number.isFinite(baseBpm) && baseBpm > 0;
  const tempoDone =
    !hasBaseBpm ||
    (up
      ? CURVE_TEMPO_STEP ** n >= CURVE_TEMPO_UP_CAP || (t.bpm !== null && t.bpm >= 200)
      : CURVE_TEMPO_STEP ** -n <= CURVE_TEMPO_DOWN_CAP || (t.bpm !== null && t.bpm <= 60));
  return hardnessDone && tempoDone;
}

/** How far apart two tempos are. Half and double count as the same, since measuring mixes them up. */
const tempoGap = (a, b) => {
  const octaves = Math.log2(a / b);
  return Math.abs(octaves - Math.round(octaves));
};

const soundDist = (a, b, wg, wp, wd) => {
  const dg = a.grit - b.grit;
  const dp = a.punch - b.punch;
  const dd = a.density - b.density;
  return Math.sqrt(Math.max(0, wg * dg * dg + wp * dp * dp + wd * dd * dd)) / 100;
};

const averageSound = (entries) => {
  let g = 0;
  let p = 0;
  let d = 0;
  let wSum = 0;
  for (const { t, w } of entries) {
    if (!hasSound(t)) continue;
    g += t.grit * w;
    p += t.punch * w;
    d += t.density * w;
    wSum += w;
  }
  return wSum > 0 ? { grit: g / wSum, punch: p / wSum, density: d / wSum } : null;
};

const averageBpm = (entries) => {
  let anchor = 0;
  let sum = 0;
  let wSum = 0;
  for (const { t, w } of entries) {
    if (!hasBpm(t)) continue;
    if (!anchor) anchor = t.bpm;
    const adjusted = t.bpm * 2 ** Math.round(Math.log2(anchor / t.bpm));
    sum += adjusted * w;
    wSum += w;
  }
  return wSum > 0 ? sum / wSum : null;
};

const artistOf = (t) => (t.albumArtist || t.artist || "").toLowerCase();
const albumKey = (t) => `${t.album}\u0000${t.albumArtist || t.artist || ""}`;
const titleKey = (t) => {
  const title = (t.title || "").toLowerCase();
  return title.replace(/[^\p{L}\p{N}]+/gu, "") || title.trim();
};

/** Remembers songs to spot the same one saved again under another album or artist. */
const copySpotter = () => {
  /** @type {Map<string, number[]>} */
  const seen = new Map();
  return {
    add(t) {
      const key = titleKey(t);
      if (!key || !Number.isFinite(t.duration)) return;
      if (seen.has(key)) seen.get(key).push(t.duration);
      else seen.set(key, [t.duration]);
    },
    has: (t) => Number.isFinite(t.duration) && !!seen.get(titleKey(t))?.some((d) => Math.abs(d - t.duration) <= COPY_SECONDS),
  };
};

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
 * @param {{ hardness?: number | null, bpm?: number | null }[] | null} [o.targets] per-position targets
 * @param {"steady" | "up" | "down"} [o.direction] active curve direction (for reasons)
 * @param {number | null} [o.baseHardness] anchored base hardness (for reasons)
 * @param {{ grit: number, punch: number, density: number } | null} [o.baseSound] sound of the song a direction started from
 * @returns {{ id: number, why: string }[]}
 */
export function pickWithReasons(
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
    targets = null,
    direction = "steady",
    baseHardness = null,
    baseSound = null,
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
  const recentIds = new Set(queue.slice(-COPY_WINDOW));
  const copies = copySpotter();
  /** @type {Track[]} */
  const allowed = [];
  /** @type {Track[]} */
  let pool = [];
  /** @type {Set<number>} */
  const seedGenreMatches = new Set();

  for (let i = 0; i < tracks.length; i++) {
    const t = tracks[i];
    if (recentIds.has(t.id)) copies.add(t);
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
    if (!queued.has(t.id) && !skipped.has(t.id) && now - (t.lastPlayed ?? 0) > HALF_DAY && !(t.duration < SHORTEST)) {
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

  /** @type {{ t: Track | undefined, w: number }[]} */
  let refEntries = [];
  if (seedId !== undefined) {
    if (seed) refEntries = [{ t: seed, w: 1 }];
  } else {
    for (let i = 0; i < REF_WEIGHTS.length && i < queue.length; i++) {
      refEntries.push({ t: looked.get(queue[queue.length - 1 - i]), w: REF_WEIGHTS[i] });
    }
    if (refEntries.length > 1 && hasSound(refEntries[0].t)) {
      const olderSound = averageSound(refEntries.slice(1));
      if (olderSound && soundDist(refEntries[0].t, olderSound, wg, wp, wd) > DIRECTION_CHANGE + EPS) {
        refEntries = [refEntries[0]];
      }
    }
  }
  const refSound = averageSound(refEntries);
  const refBpm = averageBpm(refEntries);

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
      : refBpm;

  const jitter = moreLikeThis ? 0.5 : 1.5;
  const tempoWeight = moreLikeThis ? 2.0 : 1.5;
  const soundWeight = moreLikeThis ? 4.0 : 2.5;

  const gotForgottenBonus = (t) =>
    Boolean(
      likedAlbums &&
        !t.playCount &&
        !(t.rating >= 1 && t.rating <= 5) &&
        t.album &&
        (isLiked(t) ? multiLikedAlbums : likedAlbums).has(albumKey(t)),
    );

  const score = (t) => {
    let s = random() * jitter;
    if (seedGenreMatches.has(t.id)) s += 2;
    if (seed && artistOf(t) === seedArtist) s += 0.5;
    if (seed?.year && t.year) s += Math.max(0, 1 - Math.abs(t.year - seed.year) / 15);
    if (targetBpm && hasBpm(t)) s += tempoWeight * Math.max(0, 1 - tempoGap(targetBpm, t.bpm) / 0.15);

    if (hasSound(t)) {
      if (useTargetHardness) {
        const h = wg * t.grit + wp * t.punch + wd * t.density;
        s += 3.0 * Math.max(0, 1 - Math.abs(h - effTargetHardness) / 35);
      } else if (refSound) {
        const dist = soundDist(t, refSound, wg, wp, wd);
        s += soundWeight * Math.max(0, 1 - dist / 0.45);
      }
    }

    if (t.loved) s += 0.375;
    if (t.rating) s += (t.rating - 5) / (t.rating > 5 ? 10 : 5);
    if (gotForgottenBonus(t)) s += FORGOTTEN_ALBUM_BONUS;
    if (skipped.has(t.id)) s -= 3;
    return s + lean * 2 * ((2 * Math.log1p(t.playCount || 0)) / most - 1);
  };

  const tempoReason = (t, bpmTarget) => {
    if (!bpmTarget || !hasBpm(t)) return null;
    const diff = t.bpm - bpmTarget;
    const abs = Math.abs(diff);
    if (abs <= 2 + EPS) return "same tempo";
    if (abs <= 15 + EPS) {
      const d = Math.round(diff);
      return d > 0 ? `+${d} BPM` : `−${Math.abs(d)} BPM`;
    }
    if (
      Math.abs(t.bpm * 2 - bpmTarget) / bpmTarget <= 0.04 + EPS ||
      Math.abs(t.bpm / 2 - bpmTarget) / bpmTarget <= 0.04 + EPS
    ) {
      return "matching tempo";
    }
    return null;
  };

  const soundReason = (t, targetH) => {
    if (!hasSound(t)) return null;
    if (targetH !== null) {
      const h = wg * t.grit + wp * t.punch + wd * t.density;
      return Math.abs(h - targetH) <= 10 + EPS ? "as hard as you asked" : null;
    }
    if (refSound) {
      const dg = Math.abs(t.grit - refSound.grit);
      const dp = Math.abs(t.punch - refSound.punch);
      const dd = Math.abs(t.density - refSound.density);
      if (dg <= 12 + EPS && dp <= 12 + EPS && dd <= 12 + EPS) return "similar sound";
      const best = Math.min(dg, dp, dd);
      if (best <= 10 + EPS) {
        return best === dg ? "similar grit" : best === dp ? "similar punch" : "similar density";
      }
    }
    return null;
  };

  const useTargets = !moreLikeThis && Array.isArray(targets) && targets.length > 0;
  if (useTargets) {
    const curveDir = direction === "up" || direction === "down" ? direction : null;
    const curveBase = Number.isFinite(baseHardness)
      ? baseHardness
      : Number.isFinite(nudgeBaseHardness)
        ? nudgeBaseHardness
        : hardnessMode === "target" && Number.isFinite(hardnessTarget)
          ? hardnessTarget
          : refSound
            ? wg * refSound.grit + wp * refSound.punch + wd * refSound.density
            : null;

    const hardnessFit = (dh) => (curveDir ? 5 * Math.max(0, 1 - dh / 25) : 3 * Math.max(0, 1 - dh / 35));
    const tempoFit = (gap) => (curveDir ? 3 * Math.max(0, 1 - gap / 0.1) : tempoWeight * Math.max(0, 1 - gap / 0.15));

    const slots = Math.min(count, pool.length);
    /** @type {(number | null)[]} */
    const posHardness = new Array(slots);
    /** @type {(number | null)[]} */
    const posBpm = new Array(slots);
    /** @type {(number | null)[]} */
    const posLogBpm = new Array(slots);
    let anyNullHardness = false;
    for (let p = 0; p < slots; p++) {
      const tgt = targets[Math.min(p, targets.length - 1)];
      const h = Number.isFinite(tgt?.hardness) ? clamp(tgt.hardness, 0, 100) : null;
      const b = Number.isFinite(tgt?.bpm) && tgt.bpm > 0 ? clamp(tgt.bpm, 60, 200) : null;
      posHardness[p] = h;
      posBpm[p] = b;
      posLogBpm[p] = b !== null ? Math.log2(b) : null;
      if (h === null) anyNullHardness = true;
    }

    const style = curveDir && hasSound(baseSound) ? baseSound : null;
    const sign = curveDir === "down" ? -1 : 1;
    const axes = ["grit", "punch", "density"];
    const leavesStyle = (t) => axes.some((axis) => t[axis] * sign < style[axis] * sign - CURVE_STYLE_SLACK);
    if (style) {
      const goal = posBpm[slots - 1];
      const fitting = pool
        .filter((t) => hasSound(t) && !leavesStyle(t) && (goal === null || (hasBpm(t) && tempoGap(goal, t.bpm) <= 0.1)))
        .map((t) => hardnessOf(t, weights) * sign)
        .sort((a, b) => b - a);
      if (fitting.length) {
        const least = hardnessOf(style, weights) * sign + CURVE_LEAST;
        const end = Math.max(least, fitting[Math.min(CURVE_ROOM, Math.floor(fitting.length / 3))]);
        for (let p = 0; p < slots; p++) {
          if (posHardness[p] !== null) posHardness[p] = clamp(Math.min(posHardness[p] * sign, end) * sign, 0, 100);
        }
      }
    }

    /** Per position, the starting song's sound moved along by as much as the target. */
    const goals = posHardness.map((target) => {
      if (!style || target === null) return null;
      const moved = target - hardnessOf(style, weights);
      return axes.map((axis) => clamp(style[axis] + moved, 0, 100));
    });
    const styleFit = (t, goal) => {
      const dg = t.grit - goal[0];
      const dp = t.punch - goal[1];
      const dd = t.density - goal[2];
      return 4 * Math.max(0, 1 - Math.sqrt((dg * dg + dp * dp + dd * dd) / 3) / 40);
    };

    const k = Math.max(slots * 8, 64);
    const useHeaps = pool.length > k;
    const heaps = useHeaps ? Array.from({ length: slots }, () => topK(pool, k)) : null;
    /** @type {{ t: Track, s: number }[][] | null} */
    const lists = useHeaps ? null : Array.from({ length: slots }, () => []);

    for (let i = 0; i < pool.length; i++) {
      const t = pool[i];
      let base = random() * jitter;
      if (seedGenreMatches.has(t.id)) base += 2;
      if (seed && artistOf(t) === seedArtist) base += 0.5;
      if (seed?.year && t.year) base += Math.max(0, 1 - Math.abs(t.year - seed.year) / 15);
      if (t.loved) base += 0.375;
      if (t.rating) base += (t.rating - 5) / (t.rating > 5 ? 10 : 5);
      if (gotForgottenBonus(t)) base += FORGOTTEN_ALBUM_BONUS;
      if (skipped.has(t.id)) base -= 3;
      base += lean * 2 * ((2 * Math.log1p(t.playCount || 0)) / most - 1);

      const tHasSound = hasSound(t);
      const h = tHasSound ? wg * t.grit + wp * t.punch + wd * t.density : 0;
      const refSoundBonus =
        tHasSound && anyNullHardness && refSound
          ? soundWeight * Math.max(0, 1 - soundDist(t, refSound, wg, wp, wd) / 0.45)
          : 0;
      const tHasBpm = hasBpm(t);
      const logBpm = tHasBpm ? Math.log2(t.bpm) : 0;

      for (let p = 0; p < slots; p++) {
        let s = base;
        if (tHasSound) {
          const ph = posHardness[p];
          if (ph !== null) {
            s += hardnessFit(h > ph ? h - ph : ph - h);
            if (goals[p]) s += styleFit(t, goals[p]);
          } else if (refSoundBonus > 0) {
            s += refSoundBonus;
          }
        }
        if (tHasBpm) {
          const pl = posLogBpm[p];
          if (pl !== null) {
            const oct = pl - logBpm;
            s += tempoFit(Math.abs(oct - Math.round(oct)));
          }
        }
        if (useHeaps) heaps[p].push(t, s);
        else lists[p].push({ t, s });
      }
    }

    const reasonForPos = (t, ph, pb, back) => {
      const parts = [];
      if (curveDir) {
        if (!back && hasSound(t) && curveBase !== null) {
          const h = wg * t.grit + wp * t.punch + wd * t.density;
          if (curveDir === "up" && h >= curveBase + 2 - EPS) parts.push("building up");
          else if (curveDir === "down" && h <= curveBase - 2 + EPS) parts.push("winding down");
        }
        const tr = tempoReason(t, pb);
        const against = curveDir === "up" ? "−" : "+";
        if (tr && !(parts.length && tr.startsWith(against))) parts.push(tr);
        if (parts.length < 2 && gotForgottenBonus(t)) parts.push("from an album you like");
      } else {
        if (gotForgottenBonus(t)) parts.push("from an album you like");
        const sr = parts.length < 2 ? soundReason(t, ph) : null;
        if (sr) parts.push(sr);
        const tr = parts.length < 2 ? tempoReason(t, pb) : null;
        if (tr) parts.push(tr);
      }
      if (parts.length < 2 && seedGenreMatches.has(t.id)) parts.push("same genre");
      if (parts.length < 2 && t.loved) parts.push("one of your hearts");
      return parts.length ? parts.join(" · ") : "from your library";
    };

    const artists = tailIds.map((id) => (looked.has(id) ? artistOf(looked.get(id)) : ""));
    const used = new Set();
    const picked = [];
    const last = looked.get(tailIds[tailIds.length - 1]);
    let prevBpm = hasBpm(last) ? last.bpm : null;
    let climbBpm = prevBpm;
    /** The last two measured songs, newest first. */
    let climb = hasSound(last) ? [last] : [];
    /** Once the targets stop moving, songs may wander a little both ways. */
    const slackAt = (goals, p) => (goals.length > 1 && goals[p] === goals[p ? p - 1 : 1] ? CURVE_LEVEL_SLACK : CURVE_SLACK);
    /** Whether a song's sound moves against the direction, coming from the songs before it. */
    const soundGoesBack = (t, p) => {
      if (!curveDir || !hasSound(t) || !climb.length) return false;
      const from = hardnessOf(climb[0], weights) * sign;
      const floor = posHardness[p] === null ? from : Math.min(from, posHardness[p] * sign);
      if (hardnessOf(t, weights) * sign < floor - slackAt(posHardness, p)) return true;
      if (style) return leavesStyle(t) || hardnessOf(t, weights) * sign < hardnessOf(style, weights) * sign - CURVE_SLACK;
      return axes.some(
        (axis) => t[axis] * sign < Math.min(...climb.map((c) => c[axis] * sign)) - CURVE_AXIS_SLACK,
      );
    };
    const offCourse = (t, p) => {
      if (!curveDir) return false;
      if (soundGoesBack(t, p)) return true;
      if (hasSound(t) && posHardness[p] !== null) {
        if ((hardnessOf(t, weights) - posHardness[p]) * sign > CURVE_HARDNESS_JUMP) return true;
      }
      const bpm = posBpm[p];
      if (!hasBpm(t) || bpm === null) return false;
      if (tempoGap(bpm, t.bpm) > CURVE_TEMPO_JUMP) return true;
      const fold = (b) => b * 2 ** Math.round(Math.log2(bpm / b)) * sign;
      return climbBpm !== null && fold(t.bpm) < Math.min(fold(climbBpm), bpm * sign) - slackAt(posBpm, p);
    };
    for (let p = 0; p < slots; p++) {
      const ranked = useHeaps ? heaps[p].sorted() : lists[p].sort((a, b) => b.s - a.s);
      const near = artists.slice(-ARTIST_GAP);
      let chosen = null;
      let fallback = null;
      let inStyle = null;
      let inStyleGap = Infinity;
      for (let j = 0; j < ranked.length; j++) {
        const t = ranked[j].t;
        if (used.has(t.id)) continue;
        const a = artistOf(t);
        if ((a && near.includes(a)) || copies.has(t)) continue;
        fallback ??= t;
        if (style && hasSound(t) && !soundGoesBack(t, p)) {
          // Out of songs at this tempo: keep the style and take the smallest tempo change.
          const gap = climbBpm !== null && hasBpm(t) ? tempoGap(climbBpm, t.bpm) : 1;
          if (gap < inStyleGap) {
            inStyle = t;
            inStyleGap = gap;
          }
        }
        if (!offCourse(t, p)) {
          chosen = t;
          break;
        }
      }
      chosen ??= inStyle ?? fallback;
      if (!chosen && useHeaps) {
        let bestScore = -Infinity;
        for (let i = 0; i < pool.length; i++) {
          const t = pool[i];
          if (used.has(t.id)) continue;
          const a = artistOf(t);
          if ((a && near.includes(a)) || copies.has(t)) continue;
          let s = 0;
          if (seedGenreMatches.has(t.id)) s += 2;
          if (seed && a === seedArtist) s += 0.5;
          if (seed?.year && t.year) s += Math.max(0, 1 - Math.abs(t.year - seed.year) / 15);
          if (posLogBpm[p] !== null && hasBpm(t)) {
            const oct = posLogBpm[p] - Math.log2(t.bpm);
            s += tempoFit(Math.abs(oct - Math.round(oct)));
          }
          if (hasSound(t)) {
            if (posHardness[p] !== null) {
              s += hardnessFit(Math.abs(wg * t.grit + wp * t.punch + wd * t.density - posHardness[p]));
              if (goals[p]) s += styleFit(t, goals[p]);
            } else if (refSound) {
              s += soundWeight * Math.max(0, 1 - soundDist(t, refSound, wg, wp, wd) / 0.45);
            }
          }
          if (t.loved) s += 0.375;
          if (t.rating) s += (t.rating - 5) / (t.rating > 5 ? 10 : 5);
          if (gotForgottenBonus(t)) s += FORGOTTEN_ALBUM_BONUS;
          if (skipped.has(t.id)) s -= 3;
          s += lean * 2 * ((2 * Math.log1p(t.playCount || 0)) / most - 1);
          if (s > bestScore) {
            bestScore = s;
            chosen = t;
          }
        }
      }
      if (!chosen) {
        const left = ranked.map((r) => r.t).filter((t) => !used.has(t.id));
        chosen = left.find((t) => !copies.has(t)) ?? left.find((t) => !near.includes(artistOf(t))) ?? left[0];
      }
      if (!chosen) break;
      used.add(chosen.id);
      copies.add(chosen);
      const back = soundGoesBack(chosen, p);
      picked.push({ id: chosen.id, why: reasonForPos(chosen, posHardness[p], curveDir ? prevBpm : posBpm[p], back) });
      prevBpm = hasBpm(chosen) ? chosen.bpm : null;
      climbBpm = prevBpm ?? climbBpm;
      if (hasSound(chosen)) climb = [chosen, ...climb].slice(0, 2);
      artists.push(artistOf(chosen));
    }
    return picked;
  }

  const reasonFor = (t) => {
    const parts = [];
    if (gotForgottenBonus(t)) parts.push("from an album you like");

    const sr = parts.length < 2 ? soundReason(t, useTargetHardness ? effTargetHardness : null) : null;
    if (sr) parts.push(sr);

    const tr = parts.length < 2 ? tempoReason(t, targetBpm) : null;
    if (tr) parts.push(tr);

    if (parts.length < 2 && seedGenreMatches.has(t.id)) parts.push("same genre");
    if (parts.length < 2 && t.loved) parts.push("one of your hearts");

    return parts.length ? parts.join(" · ") : "from your library";
  };

  const k = Math.max(count * 20, 200);
  const pickFrom = (ranked) => {
    const artists = tailIds.map((id) => (looked.has(id) ? artistOf(looked.get(id)) : ""));
    const picked = [];
    while (picked.length < count && ranked.length) {
      const near = artists.slice(-ARTIST_GAP);
      const apart = ({ t }) => !artistOf(t) || !near.includes(artistOf(t));
      let at = ranked.findIndex((r) => apart(r) && !copies.has(r.t));
      if (at < 0) at = ranked.findIndex((r) => !copies.has(r.t));
      if (at < 0) at = ranked.findIndex(apart);
      const [{ t }] = ranked.splice(Math.max(at, 0), 1);
      copies.add(t);
      picked.push({ id: t.id, why: reasonFor(t) });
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

/**
 * @param {Track[]} tracks
 * @param {Parameters<typeof pickWithReasons>[1]} options
 * @returns {number[]}
 */
export function pick(tracks, options) {
  return pickWithReasons(tracks, options).map((r) => r.id);
}
