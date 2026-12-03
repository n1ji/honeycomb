// Chooses the next songs for the endless queue. Nothing in here talks to Honeycomb.

/** @typedef {import("../../src/api").Track} Track */

const HALF_DAY = 12 * 3600;
const ARTIST_GAP = 4;

/** @param {string | null | undefined} text */
export const genresOf = (text) =>
  (text ?? "")
    .split(/[;,/]/)
    .map((g) => g.trim().toLowerCase())
    .filter(Boolean);

/** How far apart two tempos are. Half and double count as the same, since measuring mixes them up. */
const tempoGap = (a, b) => {
  const octaves = Math.log2(a / b);
  return Math.abs(octaves - Math.round(octaves));
};

const artistOf = (t) => (t.albumArtist || t.artist || "").toLowerCase();

/**
 * @param {Track[]} tracks what may be picked from
 * @param {object} o
 * @param {number[]} o.queue track ids already in the queue
 * @param {number} o.count how many to pick
 * @param {number} o.familiar 0 (hardly played) to 100 (played a lot)
 * @param {string} o.genre "" for any, "same" for the last song's, or a genre
 * @param {boolean} o.lovedOnly
 * @param {Set<number>} o.skipped
 * @param {number} o.now Unix seconds
 * @param {() => number} [o.random]
 * @returns {number[]}
 */
export function pick(tracks, { queue, count, familiar, genre, lovedOnly, skipped, now, random = Math.random }) {
  const byId = new Map(tracks.map((t) => [t.id, t]));
  const seed = byId.get(queue[queue.length - 1]);
  const seedGenres = new Set(genresOf(seed?.genre));
  const wanted = genre === "same" ? seedGenres : new Set(genresOf(genre));

  const allowed = tracks.filter((t) => (!lovedOnly || t.loved) && (!wanted.size || genresOf(t.genre).some((g) => wanted.has(g))));
  const queued = new Set(queue);
  let pool = allowed.filter((t) => !queued.has(t.id) && !skipped.has(t.id) && now - (t.lastPlayed ?? 0) > HALF_DAY);
  if (pool.length < count) {
    // A small library has to repeat itself: leave out only what came up last.
    const recent = new Set([...new Set(queue.slice().reverse())].slice(0, Math.floor(allowed.length / 2)));
    pool = allowed.filter((t) => !recent.has(t.id));
  }

  const most = Math.log1p(pool.reduce((m, t) => Math.max(m, t.playCount), 1));
  const lean = (familiar - 50) / 50;
  const score = (t) => {
    let s = random() * 1.5;
    if (genresOf(t.genre).some((g) => seedGenres.has(g))) s += 2;
    if (seed && artistOf(t) === artistOf(seed)) s += 0.5;
    if (seed?.year && t.year) s += Math.max(0, 1 - Math.abs(t.year - seed.year) / 15);
    if (seed?.bpm && t.bpm) s += 1.5 * Math.max(0, 1 - tempoGap(seed.bpm, t.bpm) / 0.15);
    if (t.loved) s += 0.75;
    if (t.rating) s += (t.rating - 5) / 5;
    if (skipped.has(t.id)) s -= 3;
    return s + lean * 2 * ((2 * Math.log1p(t.playCount)) / most - 1);
  };
  const ranked = pool.map((t) => ({ t, s: score(t) })).sort((a, b) => b.s - a.s);

  const artists = queue.slice(-ARTIST_GAP).map((id) => (byId.has(id) ? artistOf(byId.get(id)) : ""));
  const picked = [];
  while (picked.length < count && ranked.length) {
    const near = artists.slice(-ARTIST_GAP);
    const at = ranked.findIndex(({ t }) => !artistOf(t) || !near.includes(artistOf(t)));
    const [{ t }] = ranked.splice(Math.max(at, 0), 1);
    picked.push(t.id);
    artists.push(artistOf(t));
  }
  return picked;
}
