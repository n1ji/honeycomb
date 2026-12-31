// Tests for the endless queue plugin. Run with: npm run test:plugins

import assert from "node:assert/strict";
import { test } from "node:test";
import { activate, deactivate } from "../../plugins/endless/main.js";
import { curveAtEnd, curveTarget, FORGOTTEN_ALBUM_BONUS, hardnessOf, normalizeWeights, pick, pickWithReasons, PRESETS } from "../../plugins/endless/picker.js";
import { createRuntime } from "../../src/plugin-runtime.js";

const song = (id, more = {}) => ({ id, artist: `Artist ${id}`, albumArtist: null, genre: "Metal", year: 2000, rating: 0, playCount: 0, lastPlayed: null, loved: false, ...more });
const options = { queue: [1], count: 5, familiar: 50, genre: "", lovedOnly: false, skipped: new Set(), now: 1e9, random: () => 0.5 };
const songs = (n, more = () => ({})) => Array.from({ length: n }, (_, i) => song(i + 1, more(i + 1)));

/** What `work` returns and its fastest of three runs, so a busy machine doesn't fail the speed tests. */
function fastest(work) {
  let result;
  let best = Infinity;
  for (let i = 0; i < 3; i++) {
    const t0 = performance.now();
    result = work();
    best = Math.min(best, performance.now() - t0);
  }
  return [result, best];
}

test("keeps to the genre and hearts asked for, and off the queue, skips and recent plays", () => {
  const lib = songs(40, (id) => ({ genre: id % 2 ? "Metal; Doom" : "Jazz", loved: id > 10, lastPlayed: id === 11 ? 1e9 - 60 : null }));
  const ids = pick(lib, { ...options, genre: "doom", lovedOnly: true, skipped: new Set([13]), queue: [1, 15] });
  assert.equal(ids.length, 5);
  assert.ok(ids.every((id) => id % 2 && id > 10 && ![11, 13, 15].includes(id)), String(ids));
});

test("the slider leans towards songs played a lot or hardly at all", () => {
  const lib = songs(40, (id) => ({ playCount: id }));
  assert.ok(pick(lib, { ...options, familiar: 100 }).every((id) => id > 30));
  assert.ok(pick(lib, { ...options, familiar: 0 }).every((id) => id < 10));
});

test("a heart doesn't outweigh a song that fits better", () => {
  const lib = songs(40, (id) => ({ year: id === 1 || id === 20 ? 2000 : 2007, loved: id === 5 }));
  assert.deepEqual(pick(lib, { ...options, count: 2 }), [20, 5]);
});

test("prefers a close tempo, half and double included", () => {
  const bpms = [140, 141, 70, 280, 139, 138];
  const lib = songs(40, (id) => ({ bpm: bpms[id - 1] ?? 105 }));
  assert.deepEqual(pick(lib, options).sort((a, b) => a - b), [2, 3, 4, 5, 6]);
});

test("spaces artists out, and a tiny library repeats instead of stopping", () => {
  const lib = songs(30, (id) => ({ artist: `Artist ${id % 6}` }));
  const artists = [1, ...pick(lib, { ...options, count: 10 })].map((id) => id % 6);
  artists.forEach((a, i) => assert.ok(!artists.slice(Math.max(0, i - 4), i).includes(a), String(artists)));
  assert.deepEqual(pick([song(1)], options), [1]);
  assert.ok(pick(songs(4), { ...options, queue: [1, 2, 3, 4] }).every((id) => id < 3));
  assert.deepEqual(pick([], options), []);
});

test("tops up once while the player catches up, and not with repeat on", async (t) => {
  const q = { trackIds: [1], current: 0, shuffle: false, repeat: "all" };
  const added = [];
  let changed;
  const values = { on: "1" };
  const ctx = {
    settings: { get: (k) => values[k], set: async (k, v) => void (values[k] = v) },
    library: { tracks: async () => songs(60) },
    player: { queue: async () => ({ ...q }), enqueue: async (ids) => void added.push(ids), onQueue: (fn) => (changed = fn), onNowPlaying() {}, onListened() {} },
    ui: { addSidebarItem: () => ({ setBadge() {} }), addSettingsSection() {}, toast() {} },
  };
  t.after(deactivate);
  const change = async () => (changed(), await new Promise((r) => setTimeout(r, 10)));
  activate(ctx);
  await change();
  assert.equal(added.length, 0);
  q.repeat = "off";
  await change();
  await change();
  assert.equal(added.length, 1);
  q.trackIds = [1, ...added[0]];
  await change();
  assert.equal(added.length, 1, "ten songs ahead is enough");
  q.current = 1;
  await change();
  assert.equal(added.length, 2);
});

test("the settings section draws and saves what's chosen", async (t) => {
  const { port1: host, port2 } = new MessageChannel();
  t.after(() => (deactivate(), host.close(), port2.close()));
  const ops = [];
  const saved = {};
  const answers = {
    "library.tracks": () => songs(4, (id) => ({ genre: id % 2 ? "Metal" : "Jazz" })),
    "player.queue": () => ({ trackIds: [], current: null, shuffle: false, repeat: "off" }),
    "settings.set": (key, value) => void (saved[key] = value),
  };
  host.onmessage = ({ data }) => {
    if (data.ops) ops.push(...data.ops);
    if (data.call) host.postMessage({ reply: data.id, ok: true, value: answers[data.call](...data.args) });
  };
  const wait = () => new Promise((r) => setTimeout(r, 150));
  const manifest = { id: "endless", name: "Endless queue", version: "1.0.0", main: "main.js" };
  await createRuntime(port2, { manifest, settings: { genre: "jazz" }, main: "main.js" }, async () => ({ activate, deactivate })).start();
  host.postMessage({ event: "section", index: 0, key: "s1" });
  await wait();
  const words = ops.flatMap((op) => (op[0] === "add" || op[0] === "set" ? op[2] : [])).filter((k) => typeof k === "string");
  for (const w of ["Any genre", "jazz", "metal", "Only songs with a heart"]) assert.ok(words.includes(w), w);
  const select = ops.find(([kind, , tag]) => kind === "new" && tag === "select")[1];
  host.postMessage({ event: "dom", id: select, type: "change", value: "metal" });
  await wait();
  assert.equal(saved.genre, "metal");
  assert.ok(ops.some(([kind, , name]) => kind === "attr" && name === "selected"), "the saved genre is selected");
});

test("hardness presets rank expected axes highest and invalid weights sanitize cleanly", () => {
  const lib = [
    song(1, { grit: 50, punch: 50, density: 50 }),
    ...Array.from({ length: 8 }, (_, i) => song(2 + i, { grit: 95, punch: 15, density: 20 })),
    ...Array.from({ length: 8 }, (_, i) => song(10 + i, { grit: 15, punch: 95, density: 20 })),
    ...Array.from({ length: 8 }, (_, i) => song(18 + i, { grit: 20, punch: 15, density: 95 })),
  ];
  const guitars = pick(lib, { ...options, hardnessMode: "target", hardnessTarget: 90, weights: PRESETS.guitars });
  const drums = pick(lib, { ...options, hardnessMode: "target", hardnessTarget: 90, weights: PRESETS.drums });
  const dense = pick(lib, { ...options, hardnessMode: "target", hardnessTarget: 90, weights: PRESETS.dense });
  assert.ok(guitars.every((id) => id >= 2 && id <= 9), `guitars=${guitars}`);
  assert.ok(drums.every((id) => id >= 10 && id <= 17), `drums=${drums}`);
  assert.ok(dense.every((id) => id >= 18 && id <= 25), `dense=${dense}`);

  // Defensive weight sanitization: 0/0/0, negative, NaN -> equal 1/3 weights, no NaN.
  assert.deepEqual(normalizeWeights({ grit: 0, punch: 0, density: 0 }), [1 / 3, 1 / 3, 1 / 3]);
  assert.deepEqual(normalizeWeights({ grit: -10, punch: Number.NaN, density: 0 }), [1 / 3, 1 / 3, 1 / 3]);
  const safe = pick(lib, { ...options, hardnessMode: "target", hardnessTarget: 80, weights: { grit: 0, punch: -5, density: Number.NaN } });
  assert.equal(safe.length, 5);
  assert.ok(Number.isFinite(hardnessOf(lib[0], { grit: 0, punch: 0, density: 0 })));
});

test("target hardness slider picks hard or soft tracks", () => {
  const lib = songs(40, (id) => {
    const v = Math.round(((id - 1) / 39) * 100);
    return { grit: v, punch: v, density: v };
  });
  const hard = pick(lib, { ...options, hardnessMode: "target", hardnessTarget: 90 });
  const soft = pick(lib, { ...options, hardnessMode: "target", hardnessTarget: 10 });
  assert.ok(hard.every((id) => id >= 28), `hard=${hard}`);
  assert.ok(soft.every((id) => id <= 14), `soft=${soft}`);
});

test("unanalyzed tracks participate gracefully without crashing", () => {
  const lib = songs(20, (id) => (id % 2 === 0 ? { grit: null, punch: null, density: null, bpm: null } : { grit: 80, punch: 80, density: 80, bpm: 120 }));
  const ids = pick(lib, { ...options, hardnessMode: "target", hardnessTarget: 80 });
  assert.equal(ids.length, 5);
  const onlyUnanalyzed = songs(10, () => ({ grit: null, punch: null, density: null, bpm: null }));
  const uIds = pick(onlyUnanalyzed, { ...options, hardnessMode: "target", hardnessTarget: 80 });
  assert.equal(uIds.length, 5);
});

test("moreLikeThis never picks the seed again, or its artist right after it", () => {
  const lib = songs(60, (id) => ({ grit: id, punch: id, density: id, loved: id === 30, artist: id === 30 || id === 31 ? "Same" : `Artist ${id}` }));
  const ids = pick(lib, { ...options, queue: [1], count: 10, seedId: 30, moreLikeThis: true });
  assert.ok(!ids.includes(30), String(ids));
  assert.notEqual(ids[0], 31);
});

test("moreLikeThis with explicit seedId clusters around seed even when other tracks follow it", () => {
  const lib = [
    song(1, { grit: 85, punch: 80, density: 90, bpm: 140 }),
    song(2, { grit: 10, punch: 10, density: 15, bpm: 80 }), // later track in queue
    ...Array.from({ length: 6 }, (_, i) => song(3 + i, { grit: 84, punch: 81, density: 88, bpm: 141 })),
    ...Array.from({ length: 20 }, (_, i) => song(10 + i, { grit: 12, punch: 12, density: 14, bpm: 80 })),
  ];
  const ids = pick(lib, { ...options, queue: [1, 2], seedId: 1, moreLikeThis: true });
  assert.ok(ids.every((id) => id >= 3 && id <= 8), `expected cluster around seed 1, got ${ids}`);
});

test("anchored nudges do not compound across topUps and safely replace only auto-added upcoming tracks", async (t) => {
  const lib = songs(60, (id) => {
    const v = Math.min(100, Math.round((id / 60) * 100));
    return { grit: v, punch: v, density: v, bpm: 80 + id * 2 };
  });
  // Track 20 has hardness ~33; user manually queued track 20 again after current (index 1).
  const q = { trackIds: [20, 20], current: 0, shuffle: false, repeat: "off" };
  const added = [];
  const removed = [];
  let onQueueCb;
  const values = { on: "1" };
  let sidebarClick;
  let trackMenuCb;
  let style = "";
  const buttons = new Map();
  const makeEl = (tag, attrs = {}, kids = []) => {
    const el = {
      tagName: tag,
      isConnected: true,
      value: String(attrs.value ?? ""),
      checked: !!attrs.checked,
      disabled: false,
      textContent: kids.filter((k) => typeof k === "string").join(""),
      listeners: new Map(),
      addEventListener(type, fn) {
        this.listeners.set(type, fn);
      },
      setAttribute(name, v) {
        if (name === "style") style = v;
      },
      replaceChildren(...c) {
        for (const x of c) if (x && x._btn) buttons.set(x._btn, x._click);
      },
    };
    if (attrs.onclick) el._click = attrs.onclick;
    return el;
  };
  const ctx = {
    settings: { get: (k) => values[k], set: async (k, v) => void (values[k] = v) },
    library: { tracks: async () => lib, onChange() {} },
    player: {
      queue: async () => ({ ...q, trackIds: [...q.trackIds] }),
      enqueue: async (ids, next) => {
        added.push({ ids, next: !!next });
        if (next && q.current !== null) q.trackIds.splice(q.current + 1, 0, ...ids);
        else q.trackIds.push(...ids);
      },
      remove: async (indices) => {
        removed.push([...indices]);
        for (const i of [...indices].sort((a, b) => b - a)) {
          if (q.current !== null && i > q.current) q.trackIds.splice(i, 1);
        }
      },
      play: async (ids, idx = 0) => {
        q.trackIds = [...ids];
        q.current = idx;
      },
      onQueue: (fn) => (onQueueCb = fn),
      onNowPlaying() {},
      onListened() {},
    },
    ui: {
      addSidebarItem: ({ onClick }) => ((sidebarClick = onClick), { setBadge() {}, remove() {} }),
      addTrackMenuItem: ({ onClick }) => ((trackMenuCb = onClick), { remove() {} }),
      addSettingsSection() {},
      toast() {},
      h: (tag, attrs = {}, ...kids) => {
        const walk = (arr) => {
          for (const k of arr) {
            if (k?._btn) buttons.set(k._btn, k._click);
            else if (k?._kids) walk(k._kids);
          }
        };
        walk(kids);
        const el = makeEl(tag, attrs, kids);
        el._kids = kids;
        return el;
      },
      button: (label, onclick) => ({ _btn: label, _click: onclick, disabled: false }),
      modal: () => ({ body: makeEl("div"), footer: makeEl("div"), close() {} }),
    },
  };
  t.after(deactivate);
  const fireQueue = async () => (onQueueCb(), await new Promise((r) => setTimeout(r, 15)));

  activate(ctx);
  await new Promise((r) => setTimeout(r, 15));
  assert.equal(added.length, 1, "initial topUp adds 10 tracks after user-queued index 1");
  await fireQueue();

  // Open modal and click "Harder" -> should remove ONLY auto-added indices (>= 2), never index 0 (current) or index 1 (user pick).
  sidebarClick();
  await new Promise((r) => setTimeout(r, 15));
  assert.match(style, /opacity/, "the hardness slider is faded while matching the queue");
  buttons.get("Harder")();
  await new Promise((r) => setTimeout(r, 15));
  assert.equal(removed.length, 1);
  assert.ok(removed[0].every((i) => i >= 2), `must not touch current (0) or user-queued (1): ${removed[0]}`);
  // Premature topUp must NOT have fired before onQueue!
  assert.equal(added.length, 1, "topUp waits for onQueue after player.remove");
  await fireQueue();
  assert.equal(added.length, 2, "onQueue triggers topUp with nudged picks");

  // Verify anchored nudge does not drift when topUp runs again (picker pure check):
  const firstNudge = pick(lib, { ...options, queue: [20], nudgeHardness: 15, nudgeBaseHardness: 33 });
  const secondNudge = pick(lib, { ...options, queue: [20, ...firstNudge], nudgeHardness: 15, nudgeBaseHardness: 33 });
  const avg = (ids) => ids.reduce((s, id) => s + lib[id - 1].grit, 0) / ids.length;
  assert.ok(Math.abs(avg(secondNudge) - avg(firstNudge)) < 15, `should stay anchored, not drift: ${avg(firstNudge)} vs ${avg(secondNudge)}`);

  // Track context menu "More like this" on a non-playing track calls play([seed, ...picked], 0).
  trackMenuCb([50]);
  await new Promise((r) => setTimeout(r, 15));
  assert.equal(q.trackIds[0], 50);
  assert.equal(q.current, 0);
  assert.equal(q.trackIds.length, 11);
});

test("100k-track performance smoke test completes under 150 ms", () => {
  const lib = Array.from({ length: 100_000 }, (_, i) => ({
    id: i + 1,
    artist: `Artist ${i % 2000}`,
    albumArtist: null,
    genre: i % 3 === 0 ? "Metal; Doom" : i % 3 === 1 ? "Electronic" : "Jazz",
    year: 1970 + (i % 56),
    rating: i % 11,
    playCount: i % 50,
    lastPlayed: null,
    loved: i % 7 === 0,
    bpm: 70 + (i % 110),
    grit: i % 101,
    punch: (i * 7) % 101,
    density: (i * 13) % 101,
  }));
  const [ids, ms] = fastest(() => pick(lib, {
    ...options,
    count: 10,
    hardnessMode: "target",
    hardnessTarget: 75,
    weights: PRESETS.guitars,
    random: () => 0.5,
  }));
  assert.equal(ids.length, 10);
  assert.equal(new Set(ids).size, 10);
  assert.ok(ms < 150, `100k pick took ${ms.toFixed(1)} ms (budget < 150 ms)`);
});

test("in-flight onQueue events during enqueue or remove+enqueue do not wipe autoCounts", async (t) => {
  const lib = songs(60, (id) => ({ grit: id, punch: id, density: id, bpm: 120 }));
  const q = { trackIds: [10], current: 0, shuffle: false, repeat: "off" };
  const removed = [];
  let onQueueCb;
  let sidebarClick;
  let trackMenuCb;
  const buttons = new Map();
  const values = { on: "1" };
  const makeEl = (tag) => ({
    tagName: tag,
    isConnected: true,
    value: "",
    checked: false,
    disabled: false,
    textContent: "",
    addEventListener() {},
    setAttribute() {},
    replaceChildren() {},
  });
  let delayEnqueue = null;
  const ctx = {
    settings: { get: (k) => values[k], set: async (k, v) => void (values[k] = v) },
    library: { tracks: async () => lib, onChange() {} },
    player: {
      queue: async () => ({ ...q, trackIds: [...q.trackIds] }),
      enqueue: async (ids, next) => {
        if (delayEnqueue) {
          // Simulate player thread: stale onQueue fires BEFORE enqueue lands.
          delayEnqueue = () => {
            if (next && q.current !== null) q.trackIds.splice(q.current + 1, 0, ...ids);
            else q.trackIds.push(...ids);
          };
          return;
        }
        if (next && q.current !== null) q.trackIds.splice(q.current + 1, 0, ...ids);
        else q.trackIds.push(...ids);
      },
      remove: async (indices) => {
        removed.push([...indices]);
        for (const i of [...indices].sort((a, b) => b - a)) {
          if (q.current !== null && i > q.current) q.trackIds.splice(i, 1);
        }
      },
      play: async (ids, idx = 0) => {
        q.trackIds = [...ids];
        q.current = idx;
      },
      onQueue: (fn) => (onQueueCb = fn),
      onNowPlaying() {},
      onListened() {},
    },
    ui: {
      addSidebarItem: ({ onClick }) => ((sidebarClick = onClick), { setBadge() {}, remove() {} }),
      addTrackMenuItem: ({ onClick }) => ((trackMenuCb = onClick), { remove() {} }),
      addSettingsSection() {},
      toast() {},
      h: (tag, _attrs, ...kids) => {
        const walk = (arr) => {
          for (const k of arr) {
            if (k?._btn) buttons.set(k._btn, k._click);
            else if (k?._kids) walk(k._kids);
          }
        };
        walk(kids);
        const el = makeEl(tag);
        el._kids = kids;
        return el;
      },
      button: (label, onclick) => ({ _btn: label, _click: onclick, disabled: false }),
      modal: () => ({ body: makeEl("div"), footer: makeEl("div"), close() {} }),
    },
  };
  t.after(deactivate);
  const tick = () => new Promise((r) => setTimeout(r, 15));

  // 1. Stale onQueue while initial enqueue is in flight must not wipe autoCounts.
  delayEnqueue = true;
  activate(ctx);
  await tick();
  onQueueCb(); // stale pre-enqueue queue (length still 1)
  await tick();
  delayEnqueue(); // now enqueue lands
  delayEnqueue = null;
  onQueueCb();
  await tick();

  // 2. "More like this" on currently playing track 10: remove runs, intermediate onQueue fires BEFORE enqueue lands.
  delayEnqueue = true;
  trackMenuCb([10]);
  await tick();
  assert.equal(removed.length, 1, "first auto-added batch was tracked and removed despite stale onQueue");
  onQueueCb(); // intermediate post-remove, pre-enqueue queue
  await tick();
  delayEnqueue(); // now More-like-this enqueue lands
  delayEnqueue = null;
  onQueueCb();
  await tick();

  // 3. Subsequent nudge must STILL find and remove the More-like-this tracks (autoCounts was not wiped).
  sidebarClick();
  await tick();
  buttons.get("Harder")();
  await tick();
  assert.equal(removed.length, 2, "autoCounts survived intermediate onQueue during remove+enqueue");
  assert.ok(removed[1].length > 0);
});

test("forgottenAlbums boosts never-played songs from albums with a hearted or 4-star song", () => {
  assert.equal(FORGOTTEN_ALBUM_BONUS, 1);

  const hearted = [
    song(1, { album: "Seed", artist: "Seed" }),
    song(2, { album: "Other", artist: "Other" }),
    song(3, { album: "Loved Album", artist: "Band", loved: true, playCount: 5, lastPlayed: 1e9 }),
    song(4, { album: "Loved Album", artist: "Band", playCount: 0 }),
  ];
  assert.deepEqual(pick(hearted, { ...options, count: 1, forgottenAlbums: true }), [4]);

  const missingPlayCount = [
    song(1, { album: "Seed", artist: "Seed" }),
    song(2, { album: "Other", artist: "Other" }),
    song(3, { album: "Loved Album", artist: "Band", loved: true, playCount: 5, lastPlayed: 1e9 }),
    song(4, { album: "Loved Album", artist: "Band", playCount: undefined }),
  ];
  assert.deepEqual(pick(missingPlayCount, { ...options, count: 1, forgottenAlbums: true }), [4]);

  const fourStar = [
    song(1, { album: "Seed", artist: "Seed" }),
    song(2, { album: "Other", artist: "Other" }),
    song(3, { album: "Four Stars", artist: "Band", rating: 8, playCount: 5, lastPlayed: 1e9 }),
    song(4, { album: "Four Stars", artist: "Band", playCount: 0 }),
  ];
  assert.deepEqual(pick(fourStar, { ...options, count: 1, forgottenAlbums: true }), [4]);

  // 3.5 stars (rating 7) is below the 4-star threshold.
  const threeHalf = [
    song(1, { album: "Seed", artist: "Seed" }),
    song(2, { album: "Other", artist: "Other", rating: 6 }),
    song(3, { album: "Three Half", artist: "Band", rating: 7, playCount: 5, lastPlayed: 1e9 }),
    song(4, { album: "Three Half", artist: "Band", playCount: 0 }),
  ];
  assert.deepEqual(pick(threeHalf, { ...options, count: 1, forgottenAlbums: true }), [2]);

  // Same album + albumArtist matches even when track artists differ.
  const compilation = [
    song(1, { album: "Seed", artist: "Seed" }),
    song(2, { album: "Other", artist: "Other" }),
    song(3, { album: "Mix", artist: "Feat A", albumArtist: "Various", loved: true, playCount: 5, lastPlayed: 1e9 }),
    song(4, { album: "Mix", artist: "Feat B", albumArtist: "Various", playCount: 0 }),
  ];
  assert.deepEqual(pick(compilation, { ...options, count: 1, forgottenAlbums: true }), [4]);
});

test("forgottenAlbums is off by default and leaves picks unchanged", () => {
  const lib = songs(30, (id) => ({
    album: id <= 10 ? "Loved Album" : `Album ${id}`,
    artist: id <= 10 ? "Same Band" : `Artist ${id}`,
    loved: id === 2,
    playCount: id === 2 ? 5 : 0,
    year: 1995 + (id % 10),
  }));
  const makeRng = () => {
    let s = 12345;
    return () => ((s = (s * 1103515245 + 12345) & 0x7fffffff) / 0x80000000);
  };
  assert.deepEqual(pick(lib, { ...options, forgottenAlbums: false, random: makeRng() }), pick(lib, { ...options, random: makeRng() }));

  const pair = [
    song(1, { album: "Seed", artist: "Seed" }),
    song(2, { album: "Other", artist: "Other" }),
    song(3, { album: "Loved Album", artist: "Band", loved: true, playCount: 5, lastPlayed: 1e9 }),
    song(4, { album: "Loved Album", artist: "Band", playCount: 0 }),
  ];
  assert.deepEqual(pick(pair, { ...options, count: 1 }), [2]);
  assert.deepEqual(pick(pair, { ...options, count: 1, forgottenAlbums: false }), [2]);
});

test("forgottenAlbums gives no bonus to played, low-rated, albumless, other-artist, or self-liked songs", () => {
  const seed = song(1, { album: "Seed", artist: "Seed" });
  const rival = song(99, { album: "Rival Album", artist: "Rival Artist", rating: 6 }); // +0.1 over unrated
  const run = (tracks) => pick([seed, ...tracks, rival], { ...options, count: 1, forgottenAlbums: true });

  // Already played
  assert.deepEqual(
    run([
      song(2, { album: "Fav", artist: "Band", playCount: 1 }),
      song(3, { album: "Fav", artist: "Band", loved: true, playCount: 5, lastPlayed: 1e9 }),
    ]),
    [99],
  );

  // Low rating (1..5)
  assert.deepEqual(
    run([
      song(2, { album: "Fav", artist: "Band", rating: 5, playCount: 0 }),
      song(3, { album: "Fav", artist: "Band", loved: true, playCount: 5, lastPlayed: 1e9 }),
    ]),
    [99],
  );
  assert.deepEqual(
    run([
      song(2, { album: "Fav", artist: "Band", rating: 2, playCount: 0 }),
      song(3, { album: "Fav", artist: "Band", loved: true, playCount: 5, lastPlayed: 1e9 }),
    ]),
    [99],
  );

  // Missing or empty album
  assert.deepEqual(
    run([
      song(2, { artist: "Band", playCount: 0 }),
      song(3, { artist: "Band", loved: true, playCount: 5, lastPlayed: 1e9 }),
    ]),
    [99],
  );
  assert.deepEqual(
    run([
      song(2, { album: "", artist: "Band", playCount: 0 }),
      song(3, { album: "", artist: "Band", loved: true, playCount: 5, lastPlayed: 1e9 }),
    ]),
    [99],
  );

  // Same album title by another artist
  assert.deepEqual(
    run([
      song(2, { album: "Greatest Hits", artist: "Band B", playCount: 0 }),
      song(3, { album: "Greatest Hits", artist: "Band A", loved: true, playCount: 5, lastPlayed: 1e9 }),
    ]),
    [99],
  );

  // Album whose only liked song is the song itself
  const strongRival = song(98, { album: "Rival Album", artist: "Rival Artist", rating: 10, playCount: 1 }); // +0.5
  assert.deepEqual(
    pick([seed, song(2, { album: "Solo", artist: "Band", loved: true, playCount: 0 }), strongRival], {
      ...options,
      count: 1,
      forgottenAlbums: true,
    }),
    [98],
  );
  assert.deepEqual(
    pick([seed, song(2, { album: "Solo", artist: "Band", rating: 8, playCount: 0 }), strongRival], {
      ...options,
      count: 1,
      forgottenAlbums: true,
    }),
    [98],
  );
  assert.deepEqual(
    pick(
      [
        seed,
        song(2, { album: "Solo", artist: "Band", loved: true, playCount: 0 }),
        song(3, { album: "Solo", artist: "Band", rating: 8, playCount: 5, lastPlayed: 1e9 }),
        strongRival,
      ],
      { ...options, count: 1, forgottenAlbums: true },
    ),
    [2],
  );
});

test("forgottenAlbums still counts a liked song left out by the genre filter", () => {
  const lib = [
    song(1, { album: "Seed", artist: "Seed", genre: "Metal" }),
    song(2, { album: "Other", artist: "Other", genre: "Metal" }),
    song(3, { album: "Cross Genre", artist: "Band", genre: "Jazz", loved: true, playCount: 5 }),
    song(4, { album: "Cross Genre", artist: "Band", genre: "Metal", playCount: 0 }),
  ];
  assert.deepEqual(pick(lib, { ...options, count: 1, genre: "metal", forgottenAlbums: true }), [4]);
});

test("forgottenAlbums is a lean, so a much better sound match still beats a boosted misfit", () => {
  const lib = [
    song(1, { album: "Seed", artist: "Seed", grit: 85, punch: 85, density: 85 }),
    song(2, { album: "Fav", artist: "Band", grit: 10, punch: 10, density: 10, playCount: 0 }),
    song(3, { album: "Fav", artist: "Band", grit: 85, punch: 85, density: 85, loved: true, playCount: 5, lastPlayed: 1e9 }),
    song(4, { album: "Other", artist: "Other", grit: 84, punch: 86, density: 85, playCount: 5 }),
  ];
  assert.deepEqual(pick(lib, { ...options, count: 1, forgottenAlbums: true }), [4]);
});

test("100k-track performance smoke test with forgottenAlbums completes under 150 ms", () => {
  const lib = Array.from({ length: 100_000 }, (_, i) => ({
    id: i + 1,
    artist: `Artist ${Math.floor(i / 10) % 2000}`,
    albumArtist: null,
    album: `Album ${Math.floor(i / 10)}`,
    genre: i % 3 === 0 ? "Metal; Doom" : i % 3 === 1 ? "Electronic" : "Jazz",
    year: 1970 + (i % 56),
    rating: i % 11,
    playCount: i % 50,
    lastPlayed: null,
    loved: i % 7 === 0,
    bpm: 70 + (i % 110),
    grit: i % 101,
    punch: (i * 7) % 101,
    density: (i * 13) % 101,
  }));
  const [ids, ms] = fastest(() => pick(lib, {
    ...options,
    count: 10,
    hardnessMode: "target",
    hardnessTarget: 75,
    weights: PRESETS.guitars,
    forgottenAlbums: true,
    random: () => 0.5,
  }));
  assert.equal(ids.length, 10);
  assert.equal(new Set(ids).size, 10);
  assert.ok(ms < 150, `100k forgottenAlbums pick took ${ms.toFixed(1)} ms (budget < 150 ms)`);
});

test("ticking the forgottenAlbums checkbox saves the setting, syncs controls, and applies to next picks", async (t) => {
  const realRandom = Math.random;
  Math.random = () => 0.5;
  const { port1: host, port2 } = new MessageChannel();
  t.after(() => {
    Math.random = realRandom;
    deactivate();
    host.close();
    port2.close();
  });

  const now = Date.now() / 1000;
  const lib = [
    song(1, { album: "Seed", artist: "Seed" }),
    song(2, { album: "Fav Album", artist: "Band F", loved: true, playCount: 5, lastPlayed: now }),
    song(3, { album: "Fav Album", artist: "Band F", playCount: 0 }),
    ...Array.from({ length: 24 }, (_, i) => song(4 + i, { loved: true, playCount: 0 })),
  ];
  const q = { trackIds: [1], current: 0, shuffle: false, repeat: "off" };
  const enqueued = [];
  const ops = [];
  const saved = {};
  const answers = {
    "library.tracks": () => lib,
    "player.queue": () => ({ ...q, trackIds: [...q.trackIds] }),
    "player.enqueue": (ids) => {
      enqueued.push([...ids]);
      q.trackIds.push(...ids);
    },
    "settings.set": (key, value) => void (saved[key] = value),
  };
  host.onmessage = ({ data }) => {
    if (data.ops) ops.push(...data.ops);
    if (data.call) host.postMessage({ reply: data.id, ok: true, value: answers[data.call](...data.args) });
  };
  const wait = () => new Promise((r) => setTimeout(r, 100));

  const manifest = { id: "endless", name: "Endless queue", version: "1.0.0", main: "main.js" };
  await createRuntime(port2, { manifest, settings: { on: "1" }, main: "main.js" }, async () => ({ activate, deactivate })).start();
  await wait();

  assert.equal(enqueued.length, 1);
  assert.ok(!enqueued[0].includes(3), `expected track 3 not picked while off, got ${enqueued[0]}`);
  host.postMessage({ event: "queue" });
  await wait();

  // Open both Settings and the sidebar panel to verify sync across them.
  host.postMessage({ event: "section", index: 0, key: "s1" });
  const sidebarOp = ops.find(([kind]) => kind === "sidebar");
  host.postMessage({ event: "sidebar", id: sidebarOp[1] });
  await wait();

  const labelOps = ops.filter(([kind, , kids]) => kind === "add" && Array.isArray(kids) && kids.includes("Dig up songs from albums I like"));
  assert.equal(labelOps.length, 2, "checkbox appears in both Settings and panel");
  const [firstCheckbox, secondCheckbox] = labelOps.map((op) => op[2][0]);
  assert.ok(
    ops.some(
      ([kind, id, name, val]) =>
        kind === "attr" &&
        id === labelOps[0][1] &&
        name === "title" &&
        val === "Leans towards songs you've never played, from albums where you gave a song a heart or at least 4 stars",
    ),
    "tooltip title is set on the checkbox label",
  );

  const opsBeforeTick = ops.length;
  host.postMessage({ event: "dom", id: firstCheckbox, type: "change", checked: true });
  await wait();
  assert.equal(saved.forgottenAlbums, "1");
  assert.ok(
    ops.slice(opsBeforeTick).some(([kind, id, name, val]) => kind === "prop" && id === secondCheckbox && name === "checked" && val === true),
    "other open controls stay in sync",
  );

  q.current = 1;
  host.postMessage({ event: "queue" });
  await wait();
  assert.equal(enqueued.length, 2);
  assert.equal(enqueued[1][0], 3, `expected boosted track 3 first, got ${enqueued[1]}`);
});

test("follows a 0.5 / 0.3 / 0.2 weighted reference of the last three songs, averaging each axis and tempo", () => {
  // Oldest (0.2): (20, 60, 40) 100 BPM; Middle (0.3): (40, 40, 50) 120 BPM; Newest (0.5): (50, 50, 80) 110 BPM.
  // Older avg: (32, 48, 46), dist to newest ~0.222 (<= 0.35), so all three blend to (41, 49, 63) and 111 BPM.
  const lib = [
    song(1, { grit: 20, punch: 60, density: 40, bpm: 100 }),
    song(2, { grit: 40, punch: 40, density: 50, bpm: 120 }),
    song(3, { grit: 50, punch: 50, density: 80, bpm: 110 }),
    song(10, { grit: 41, punch: 49, density: 63, bpm: 111 }), // exact 0.5/0.3/0.2 reference
    song(11, { grit: 50, punch: 50, density: 80, bpm: 110 }), // newest song only
    song(12, { grit: 37, punch: 50, density: 57, bpm: 110 }), // unweighted average
    song(13, { grit: 32, punch: 52, density: 51, bpm: 108 }), // reversed weights 0.2/0.3/0.5
    song(14, { grit: 51, punch: 51, density: 51, bpm: 111 }), // same hardness (~50.9) but wrong per-axis shape
  ];
  const res = pickWithReasons(lib, { ...options, queue: [1, 2, 3], count: 1 });
  assert.deepEqual(res, [{ id: 10, why: "similar sound · same tempo" }]);
});

test("missing sound or tempo values in the last three songs scale up the remaining weights", () => {
  // Middle lacks sound: weights 0.5 and 0.2 scale to 5/7 and 2/7 -> (0.5*48 + 0.2*20) / 0.7 = 40.
  const middleMissing = [
    song(1, { grit: 20, punch: 20, density: 20 }),
    song(2, { grit: null, punch: null, density: null }),
    song(3, { grit: 48, punch: 48, density: 48 }),
    song(10, { grit: 40, punch: 40, density: 40 }),
    song(11, { grit: 48, punch: 48, density: 48 }),
    song(12, { grit: 34, punch: 34, density: 34 }),
  ];
  assert.deepEqual(pick(middleMissing, { ...options, queue: [1, 2, 3], count: 1 }), [10]);

  // Newest lacks sound: weights 0.3 and 0.2 scale to 0.6 and 0.4 -> 0.6*40 + 0.4*20 = 32.
  const newestMissing = [
    song(1, { grit: 20, punch: 20, density: 20 }),
    song(2, { grit: 40, punch: 40, density: 40 }),
    song(3, { grit: null, punch: null, density: null }),
    song(10, { grit: 32, punch: 32, density: 32 }),
    song(11, { grit: 30, punch: 30, density: 30 }),
    song(12, { grit: 40, punch: 40, density: 40 }),
  ];
  assert.deepEqual(pick(newestMissing, { ...options, queue: [1, 2, 3], count: 1 }), [10]);

  // Only two songs in queue: weights 0.5 and 0.3 scale to 5/8 and 3/8 -> 0.625*44 + 0.375*20 = 35.
  const twoSongs = [
    song(1, { grit: 20, punch: 20, density: 20 }),
    song(2, { grit: 44, punch: 44, density: 44 }),
    song(10, { grit: 35, punch: 35, density: 35 }),
    song(11, { grit: 32, punch: 32, density: 32 }),
    song(12, { grit: 44, punch: 44, density: 44 }),
  ];
  assert.deepEqual(pick(twoSongs, { ...options, queue: [1, 2], count: 1 }), [10]);

  // Middle lacks BPM: (0.5*114 + 0.2*100) / 0.7 = 110.
  const missingBpm = [
    song(1, { bpm: 100 }),
    song(2, { bpm: null }),
    song(3, { bpm: 114 }),
    song(10, { bpm: 110 }),
    song(11, { bpm: 114 }),
    song(12, { bpm: 107 }),
  ];
  assert.deepEqual(pick(missingBpm, { ...options, queue: [1, 2, 3], count: 1 }), [10]);
});

test("tempo reference folds older BPMs into the octave closest to the newest song before averaging", () => {
  // Oldest 290 -> 145 (w=0.2), middle 75 -> 150 (w=0.3), newest 140 (w=0.5) => 0.5*140 + 0.3*150 + 0.2*145 = 144.
  const lib = [
    song(1, { bpm: 290 }),
    song(2, { bpm: 75 }),
    song(3, { bpm: 140 }),
    song(10, { bpm: 144 }),
    song(11, { bpm: 151 }), // close to naive un-folded avg (150.5)
    song(12, { bpm: 140 }), // newest only
  ];
  assert.deepEqual(pickWithReasons(lib, { ...options, queue: [1, 2, 3], count: 1 }), [{ id: 10, why: "same tempo · same genre" }]);

  // Confirm reference is 144 via BPM diff reason (+4 BPM for 148).
  const checkDelta = [
    song(1, { bpm: 290, genre: "Jazz" }),
    song(2, { bpm: 75, genre: "Jazz" }),
    song(3, { bpm: 140, genre: "Jazz" }),
    song(10, { bpm: 148, genre: "Metal" }),
  ];
  assert.deepEqual(pickWithReasons(checkDelta, { ...options, queue: [1, 2, 3], count: 1 }), [{ id: 10, why: "+4 BPM" }]);

  // Newest lacks BPM: middle (72) becomes anchor, oldest (140) halves to 70 -> avg 71.2.
  const newestNoBpm = [
    song(1, { bpm: 140 }),
    song(2, { bpm: 72 }),
    song(3, { bpm: null }),
    song(10, { bpm: 71 }),
    song(11, { bpm: 106 }),
  ];
  assert.deepEqual(pick(newestNoBpm, { ...options, queue: [1, 2, 3], count: 1 }), [10]);
});

test("direction change (> 0.35 weighted sound distance) switches the reference to only the newest song", () => {
  // Big jump (dist = 0.70 > 0.35): both sound and tempo follow only newest song (85, 130 BPM).
  const jumped = [
    song(1, { grit: 15, punch: 15, density: 15, bpm: 80 }),
    song(2, { grit: 15, punch: 15, density: 15, bpm: 80 }),
    song(3, { grit: 85, punch: 85, density: 85, bpm: 130 }),
    song(10, { grit: 85, punch: 85, density: 85, bpm: 130 }),
    song(11, { grit: 50, punch: 50, density: 50, bpm: 145 }), // blended sound & octave-blended tempo
  ];
  assert.deepEqual(pickWithReasons(jumped, { ...options, queue: [1, 2, 3], count: 1 }), [{ id: 10, why: "similar sound · same tempo" }]);

  // Tempo alone also drops the older songs after a direction change.
  const tempoOnly = [
    song(1, { grit: 15, punch: 15, density: 15, bpm: 80 }),
    song(2, { grit: 15, punch: 15, density: 15, bpm: 80 }),
    song(3, { grit: 85, punch: 85, density: 85, bpm: 130 }),
    song(10, { bpm: 130 }),
    song(11, { bpm: 145 }),
  ];
  assert.deepEqual(pickWithReasons(tempoOnly, { ...options, queue: [1, 2, 3], count: 1 }), [{ id: 10, why: "same tempo · same genre" }]);

  // Threshold boundary: dist = 0.35 still blends (0.5*55 + 0.5*20 = 37.5); dist = 0.36 uses newest (56).
  const atBoundary = [
    song(1, { grit: 20, punch: 20, density: 20 }),
    song(2, { grit: 20, punch: 20, density: 20 }),
    song(3, { grit: 55, punch: 55, density: 55 }),
    song(10, { grit: 38, punch: 38, density: 38 }),
    song(11, { grit: 55, punch: 55, density: 55 }),
  ];
  assert.deepEqual(pick(atBoundary, { ...options, queue: [1, 2, 3], count: 1 }), [10]);

  const overBoundary = [
    song(1, { grit: 20, punch: 20, density: 20 }),
    song(2, { grit: 20, punch: 20, density: 20 }),
    song(3, { grit: 56, punch: 56, density: 56 }),
    song(10, { grit: 38, punch: 38, density: 38 }),
    song(11, { grit: 56, punch: 56, density: 56 }),
  ];
  assert.deepEqual(pick(overBoundary, { ...options, queue: [1, 2, 3], count: 1 }), [11]);

  // Respects the active axis weights: 50-point grit shift is > 0.35 under guitars (0.387), <= 0.35 under drums (0.194).
  const weighted = [
    song(1, { grit: 80, punch: 50, density: 50 }),
    song(2, { grit: 80, punch: 50, density: 50 }),
    song(3, { grit: 30, punch: 50, density: 50 }),
    song(10, { grit: 30, punch: 50, density: 50 }),
    song(11, { grit: 55, punch: 50, density: 50 }),
  ];
  assert.deepEqual(pick(weighted, { ...options, queue: [1, 2, 3], count: 1, weights: PRESETS.guitars }), [10]);
  assert.deepEqual(pick(weighted, { ...options, queue: [1, 2, 3], count: 1, weights: PRESETS.drums }), [11]);
});

test("explicit seed ('More like this') uses only that song, not earlier songs in the queue", () => {
  // Queue songs are within 0.20 of seed 3 (so 3-song blending would average to 40 and 106 BPM if used).
  const lib = [
    song(1, { grit: 30, punch: 30, density: 30, bpm: 100 }),
    song(2, { grit: 30, punch: 30, density: 30, bpm: 100 }),
    song(3, { grit: 50, punch: 50, density: 50, bpm: 112 }),
    song(10, { grit: 50, punch: 50, density: 50, bpm: 112 }), // matches explicit seed 3
    song(11, { grit: 40, punch: 40, density: 40, bpm: 106 }), // would match 3-song blend
  ];
  assert.deepEqual(pickWithReasons(lib, { ...options, queue: [1, 2], seedId: 3, moreLikeThis: true, count: 1 }), [
    { id: 10, why: "similar sound · same tempo" },
  ]);
  assert.deepEqual(pickWithReasons(lib, { ...options, queue: [1, 2], seedId: 3, count: 1 }), [
    { id: 10, why: "similar sound · same tempo" },
  ]);
});

test("pickWithReasons produces each reason kind, respects preference order, and falls back to 'from your library'", () => {
  const only = (seedProps, candProps, extraOpts = {}, extraTracks = []) =>
    pickWithReasons([song(1, { genre: "Jazz", ...seedProps }), song(2, { genre: "Metal", ...candProps }), ...extraTracks], {
      ...options,
      count: 1,
      ...extraOpts,
    })[0].why;

  // 1. Forgotten album bonus
  const likedAlbumMate = song(3, { album: "Fav", artist: "Band", genre: "Rock", loved: true, playCount: 5, lastPlayed: 1e9 });
  assert.equal(only({}, { album: "Fav", artist: "Band", playCount: 0 }, { forgottenAlbums: true }, [likedAlbumMate]), "from an album you like");

  // 2. Sound: target hardness / nudge, similar sound, similar grit/punch/density
  assert.equal(only({}, { grit: 88, punch: 88, density: 88 }, { hardnessMode: "target", hardnessTarget: 80 }), "as hard as you asked");
  assert.equal(only({}, { grit: 60, punch: 60, density: 60 }, { nudgeHardness: 20, nudgeBaseHardness: 50 }), "as hard as you asked");
  assert.equal(only({ grit: 50, punch: 50, density: 50 }, { grit: 62, punch: 38, density: 55 }), "similar sound");
  assert.equal(only({ grit: 50, punch: 50, density: 50 }, { grit: 54, punch: 75, density: 85 }), "similar grit");
  assert.equal(only({ grit: 50, punch: 50, density: 50 }, { grit: 80, punch: 45, density: 58 }), "similar punch");
  assert.equal(only({ grit: 50, punch: 50, density: 50 }, { grit: 90, punch: 90, density: 60 }), "similar density");

  // 3. Tempo: same tempo, +N BPM, −N BPM (real minus sign), rounded delta, matching tempo (half/double within 4%)
  assert.equal(only({ bpm: 120 }, { bpm: 122 }), "same tempo");
  assert.equal(only({ bpm: 120 }, { bpm: 124 }), "+4 BPM");
  assert.equal(only({ bpm: 120 }, { bpm: 114 }), "−6 BPM");
  assert.equal(only({ bpm: 140 }, { bpm: 70 }), "matching tempo");
  assert.equal(only({ bpm: 140 }, { bpm: 72 }), "matching tempo");
  assert.equal(only({ bpm: 70 }, { bpm: 144 }), "matching tempo");
  assert.equal(only({ bpm: 140 }, { bpm: 280 }), "matching tempo");

  // Rounded BPM delta against a fractional weighted reference: 0.5*120 + 0.3*121 + 0.2*112 = 118.7.
  const fracRef = [
    song(1, { bpm: 112, genre: "Jazz" }),
    song(2, { bpm: 121, genre: "Jazz" }),
    song(3, { bpm: 120, genre: "Jazz" }),
    song(4, { bpm: 123, genre: "Metal" }),
  ];
  assert.equal(pickWithReasons(fracRef, { ...options, queue: [1, 2, 3], count: 1 })[0].why, "+4 BPM");
  const fracRefNeg = [...fracRef.slice(0, 3), song(4, { bpm: 113, genre: "Metal" })];
  assert.equal(pickWithReasons(fracRefNeg, { ...options, queue: [1, 2, 3], count: 1 })[0].why, "−6 BPM");

  // 4. Same genre
  assert.equal(only({ genre: "Metal; Doom" }, { genre: "Doom" }), "same genre");

  // 5. One of your hearts
  assert.equal(only({}, { loved: true }), "one of your hearts");

  // Fallback: nothing holds
  assert.equal(only({ grit: 10, punch: 10, density: 10, bpm: 80 }, { grit: 80, punch: 80, density: 80, bpm: 130 }), "from your library");
  assert.equal(only({}, {}), "from your library");

  // Preference order and at most two parts joined by " · "
  assert.equal(
    only(
      { genre: "Metal", grit: 50, punch: 50, density: 50, bpm: 120 },
      { genre: "Metal", album: "Fav", artist: "Band", playCount: 0, grit: 50, punch: 50, density: 50, bpm: 120, loved: true },
      { forgottenAlbums: true },
      [likedAlbumMate],
    ),
    "from an album you like · similar sound",
  );
  assert.equal(
    only(
      { genre: "Metal", bpm: 120 },
      { genre: "Metal", album: "Fav", artist: "Band", playCount: 0, bpm: 120, loved: true },
      { forgottenAlbums: true },
      [likedAlbumMate],
    ),
    "from an album you like · same tempo",
  );
  assert.equal(
    only(
      { genre: "Metal", grit: 50, punch: 50, density: 50, bpm: 120 },
      { genre: "Metal", grit: 52, punch: 48, density: 50, bpm: 124, loved: true },
    ),
    "similar sound · +4 BPM",
  );
  assert.equal(
    only(
      { genre: "Metal", grit: 50, punch: 50, density: 50, bpm: 120 },
      { genre: "Metal", grit: 54, punch: 80, density: 80, bpm: 160, loved: true },
    ),
    "similar grit · same genre",
  );
  assert.equal(
    only({ genre: "Metal", bpm: 120 }, { genre: "Metal", bpm: 114, loved: true }),
    "−6 BPM · same genre",
  );
  assert.equal(only({ genre: "Metal" }, { genre: "Metal", loved: true }), "same genre · one of your hearts");
});

test("reasons never claim something untrue against the reference or target used to score", () => {
  const only = (seedProps, candProps, extraOpts = {}, extraTracks = []) =>
    pickWithReasons([song(1, { genre: "Jazz", ...seedProps }), song(2, { genre: "Metal", ...candProps }), ...extraTracks], {
      ...options,
      count: 1,
      ...extraOpts,
    })[0].why;

  const likedAlbumMate = song(3, { album: "Fav", artist: "Band", genre: "Rock", loved: true, playCount: 5, lastPlayed: 1e9 });

  // Forgotten albums off or already played -> never "from an album you like"
  assert.equal(only({}, { album: "Fav", artist: "Band", playCount: 0 }, { forgottenAlbums: false }, [likedAlbumMate]), "from your library");
  assert.equal(only({}, { album: "Fav", artist: "Band", playCount: 1 }, { forgottenAlbums: true }, [likedAlbumMate]), "from your library");

  // Target hardness active: matching the seed's sound (20) does not match target 90
  assert.equal(
    only({ grit: 20, punch: 20, density: 20 }, { grit: 20, punch: 20, density: 20 }, { hardnessMode: "target", hardnessTarget: 90 }),
    "from your library",
  );

  // Tempo nudge active (target = 125): matching the un-nudged seed BPM (100) is 25 away from target
  assert.equal(only({ bpm: 100 }, { bpm: 100 }, { nudgeTempo: 1.25, nudgeBaseBpm: 100 }), "from your library");

  // Sound diffs (11, 11, 13): not all <= 12 and closest (11) > 10
  assert.equal(only({ grit: 50, punch: 50, density: 50 }, { grit: 61, punch: 61, density: 63 }), "from your library");

  // Tempo outside 15 BPM and outside 4% half/double (or quarter speed)
  assert.equal(only({ bpm: 120 }, { bpm: 136 }), "from your library");
  assert.equal(only({ bpm: 140 }, { bpm: 73 }), "from your library");
  assert.equal(only({ bpm: 140 }, { bpm: 35 }), "from your library");

  // High rating without heart is not "one of your hearts"
  assert.equal(only({}, { rating: 10, loved: false }), "from your library");

  // Explicit genre filter different from seed's genre does not count as "same genre"
  assert.equal(only({ genre: "Jazz" }, { genre: "Metal" }, { genre: "metal" }), "from your library");

  // Against 3-song reference (30, 30, 30), candidate at (43, 43, 43) is 13 away even though within 3 of newest song (40)
  const threeRef = [
    song(1, { genre: "Jazz", grit: 20, punch: 20, density: 20 }),
    song(2, { genre: "Jazz", grit: 20, punch: 20, density: 20 }),
    song(3, { genre: "Jazz", grit: 40, punch: 40, density: 40 }),
    song(4, { genre: "Metal", grit: 43, punch: 43, density: 43 }),
  ];
  assert.equal(pickWithReasons(threeRef, { ...options, queue: [1, 2, 3], count: 1 })[0].why, "from your library");
});

test("pick and pickWithReasons return the exact same ids for the same random numbers", () => {
  const lib = songs(60, (id) => ({
    artist: `Artist ${id % 15}`,
    album: `Album ${id % 12}`,
    genre: id % 3 === 0 ? "Metal; Doom" : id % 3 === 1 ? "Jazz" : "Electronic",
    year: 1985 + (id % 35),
    rating: id % 11,
    playCount: id % 5 === 0 ? 0 : id % 20,
    loved: id % 6 === 0,
    bpm: id % 9 === 0 ? null : 75 + (id % 95),
    grit: id % 8 === 0 ? null : (id * 17) % 101,
    punch: id % 8 === 0 ? null : (id * 29) % 101,
    density: id % 8 === 0 ? null : (id * 41) % 101,
  }));
  const makeRng = () => {
    let s = 424242;
    return () => ((s = (s * 1103515245 + 12345) & 0x7fffffff) / 0x80000000);
  };
  const cases = [
    { queue: [1, 2, 3], count: 10 },
    { queue: [1, 2, 3], count: 10, forgottenAlbums: true },
    { queue: [1, 2, 3], count: 10, hardnessMode: "target", hardnessTarget: 75, weights: PRESETS.guitars },
    { queue: [1, 2, 3], count: 10, nudgeHardness: -15, nudgeBaseHardness: 60, nudgeTempo: 1.15, nudgeBaseBpm: 120 },
    { queue: [1, 2, 3], count: 10, seedId: 15, moreLikeThis: true },
  ];
  for (const extra of cases) {
    const ids = pick(lib, { ...options, ...extra, random: makeRng() });
    const withReasons = pickWithReasons(lib, { ...options, ...extra, random: makeRng() });
    assert.deepEqual(
      withReasons.map((r) => r.id),
      ids,
    );
    assert.ok(withReasons.every((r) => typeof r.why === "string" && r.why.length > 0));
  }
});

test("main.js passes notes for both topUp and More like this", async (t) => {
  const lib = songs(40, (id) => ({
    genre: id % 2 ? "Metal" : "Jazz",
    bpm: 120 + (id % 5),
    grit: 60 + (id % 8),
    punch: 60 + (id % 8),
    density: 60 + (id % 8),
  }));
  const q = { trackIds: [1], current: 0, shuffle: false, repeat: "off" };
  const enqueued = [];
  const played = [];
  let trackMenuCb;
  let onQueueCb;
  const values = { on: "1" };
  const ctx = {
    settings: { get: (k) => values[k], set: async (k, v) => void (values[k] = v) },
    library: { tracks: async () => lib, onChange() {} },
    player: {
      queue: async () => ({ ...q, trackIds: [...q.trackIds] }),
      enqueue: async (ids, next, notes) => {
        enqueued.push({ ids, next, notes });
        if (next && q.current !== null) q.trackIds.splice(q.current + 1, 0, ...ids);
        else q.trackIds.push(...ids);
      },
      remove: async (indices) => {
        for (const i of [...indices].sort((a, b) => b - a)) {
          if (q.current !== null && i > q.current) q.trackIds.splice(i, 1);
        }
      },
      play: async (ids, index, notes) => {
        played.push({ ids, index, notes });
        q.trackIds = [...ids];
        q.current = index;
      },
      onQueue: (fn) => (onQueueCb = fn),
      onNowPlaying() {},
      onListened() {},
    },
    ui: {
      addSidebarItem: () => ({ setBadge() {}, remove() {} }),
      addTrackMenuItem: ({ onClick }) => ((trackMenuCb = onClick), { remove() {} }),
      addSettingsSection() {},
      toast() {},
    },
  };
  t.after(deactivate);
  const tick = () => new Promise((r) => setTimeout(r, 20));

  // 1. Initial topUp passes notes for every enqueued id.
  activate(ctx);
  await tick();
  assert.equal(enqueued.length, 1);
  assert.equal(enqueued[0].next, false);
  assert.ok(enqueued[0].notes && typeof enqueued[0].notes === "object");
  for (const id of enqueued[0].ids) {
    assert.equal(typeof enqueued[0].notes[id], "string");
    assert.ok(enqueued[0].notes[id].length > 0);
  }
  onQueueCb();
  await tick();

  // 2. More like this on currently playing track calls enqueue(..., true, notes).
  trackMenuCb([1]);
  await tick();
  assert.equal(enqueued.length, 2);
  assert.equal(enqueued[1].next, true);
  assert.ok(enqueued[1].notes && typeof enqueued[1].notes === "object");
  for (const id of enqueued[1].ids) {
    assert.equal(typeof enqueued[1].notes[id], "string");
    assert.ok(enqueued[1].notes[id].length > 0);
  }
  onQueueCb();
  await tick();

  // 3. More like this on another track calls play([seed, ...picked], 0, notes) with notes only for picked tracks.
  trackMenuCb([20]);
  await tick();
  assert.equal(played.length, 1);
  assert.equal(played[0].ids[0], 20);
  assert.equal(played[0].index, 0);
  assert.equal(played[0].notes[20], undefined);
  for (const id of played[0].ids.slice(1)) {
    assert.equal(typeof played[0].notes[id], "string");
    assert.ok(played[0].notes[id].length > 0);
  }
});

test("curveTarget rises and falls by the right step, caps at the end, clamps to limits, and adds nudges on top", () => {
  // Build up from (50, 100): +3 hardness/song up to +36 (step 12), *1.01^n BPM up to *1.15 (step 15).
  const u1 = curveTarget("up", 50, 100, 1);
  assert.equal(u1.hardness, 53);
  assert.ok(Math.abs(u1.bpm - 101) < 1e-9);
  const u2 = curveTarget("up", 50, 100, 2);
  assert.equal(u2.hardness, 56);
  assert.ok(Math.abs(u2.bpm - 100 * 1.01 ** 2) < 1e-9);
  const u12 = curveTarget("up", 50, 100, 12);
  assert.equal(u12.hardness, 86);
  assert.ok(Math.abs(u12.bpm - 100 * 1.01 ** 12) < 1e-9);
  assert.equal(curveAtEnd("up", 50, 100, 12), false);
  assert.equal(curveAtEnd("up", 50, 100, 14), false);
  const u15 = curveTarget("up", 50, 100, 15);
  assert.equal(u15.hardness, 86);
  assert.ok(Math.abs(u15.bpm - 115) < 1e-9);
  assert.equal(curveAtEnd("up", 50, 100, 15), true);
  assert.deepEqual(curveTarget("up", 50, 100, 30), u15);

  // Wind down from (50, 100): -3 hardness/song down to -36 (step 12), *1.01^-n BPM down to *0.87 (step 14).
  const d1 = curveTarget("down", 50, 100, 1);
  assert.equal(d1.hardness, 47);
  assert.ok(Math.abs(d1.bpm - 100 * 1.01 ** -1) < 1e-9);
  const d12 = curveTarget("down", 50, 100, 12);
  assert.equal(d12.hardness, 14);
  assert.ok(Math.abs(d12.bpm - 100 * 1.01 ** -12) < 1e-9);
  assert.equal(curveAtEnd("down", 50, 100, 12), false);
  assert.equal(curveAtEnd("down", 50, 100, 13), false);
  const d14 = curveTarget("down", 50, 100, 14);
  assert.equal(d14.hardness, 14);
  assert.ok(Math.abs(d14.bpm - 87) < 1e-9);
  assert.equal(curveAtEnd("down", 50, 100, 14), true);
  assert.deepEqual(curveTarget("down", 50, 100, 30), d14);

  // Limits at 0, 100, 60, and 200.
  const hi = curveTarget("up", 92, 192, 10);
  assert.equal(hi.hardness, 100);
  assert.equal(hi.bpm, 200);
  assert.equal(curveAtEnd("up", 92, 192, 3), false);
  assert.equal(curveAtEnd("up", 92, 192, 5), true);

  const lo = curveTarget("down", 8, 63, 10);
  assert.equal(lo.hardness, 0);
  assert.equal(lo.bpm, 60);
  assert.equal(curveAtEnd("down", 8, 63, 4), false);
  assert.equal(curveAtEnd("down", 8, 63, 5), true);

  // Null BPM stays null and reaches end once hardness caps.
  assert.deepEqual(curveTarget("up", 50, null, 5), { hardness: 65, bpm: null });
  assert.equal(curveAtEnd("up", 50, null, 11), false);
  assert.equal(curveAtEnd("up", 50, null, 12), true);

  // Nudges add on top and stay clamped to 0..100 and 60..200.
  const nudgedUp = curveTarget("up", 40, 100, 3, 15, 1.15);
  assert.equal(nudgedUp.hardness, 64);
  assert.ok(Math.abs(nudgedUp.bpm - 100 * 1.01 ** 3 * 1.15) < 1e-9);
  const nudgedDown = curveTarget("down", 60, 120, 4, -15, 0.87);
  assert.equal(nudgedDown.hardness, 33);
  assert.ok(Math.abs(nudgedDown.bpm - 120 * 1.01 ** -4 * 0.87) < 1e-9);
  assert.deepEqual(curveTarget("up", 80, 180, 10, 30, 1.3), { hardness: 100, bpm: 200 });
  assert.deepEqual(curveTarget("down", 20, 70, 10, -30, 0.7), { hardness: 0, bpm: 60 });
});

test("pickWithReasons with per-position targets gives rising targets, keeps half/double tempo, artist gap, no repeats, and works unmeasured", () => {
  // 1. Ten songs added at once get rising targets.
  const ladder = [
    song(1, { grit: 30, punch: 30, density: 30, bpm: 100 }),
    ...Array.from({ length: 10 }, (_, i) => {
      const n = i + 1;
      const h = 30 + 3 * n;
      return song(10 + n, { grit: h, punch: h, density: h, bpm: 100 * 1.01 ** n });
    }),
    ...Array.from({ length: 20 }, (_, i) => song(30 + i, { grit: 30, punch: 30, density: 30, bpm: 100 })),
  ];
  const risingTargets = Array.from({ length: 10 }, (_, i) => curveTarget("up", 30, 100, i + 1));
  const rising = pickWithReasons(ladder, {
    ...options,
    queue: [1],
    count: 10,
    targets: risingTargets,
    direction: "up",
    baseHardness: 30,
  });
  assert.deepEqual(
    rising.map((r) => r.id),
    [11, 12, 13, 14, 15, 16, 17, 18, 19, 20],
  );
  assert.ok(rising.every((r) => r.why === "building up · same tempo"));

  // 2. Half and double tempo still count as the same.
  const octaveLib = [
    song(1, { genre: "Jazz", grit: 50, punch: 50, density: 50, bpm: 120 }),
    song(2, { genre: "Metal", grit: 56, punch: 56, density: 56, bpm: 61.2 }),
    song(3, { genre: "Metal", grit: 56, punch: 56, density: 56, bpm: 100 }),
    song(4, { genre: "Metal", grit: 59, punch: 59, density: 59, bpm: 247.3 }),
    song(5, { genre: "Metal", grit: 59, punch: 59, density: 59, bpm: 100 }),
  ];
  assert.deepEqual(
    pickWithReasons(octaveLib, {
      ...options,
      queue: [1],
      count: 2,
      targets: [
        { hardness: 56, bpm: 122.4 },
        { hardness: 59, bpm: 123.6 },
      ],
      direction: "up",
      baseHardness: 50,
    }),
    [
      { id: 2, why: "building up · matching tempo" },
      { id: 4, why: "building up" },
    ],
  );

  // 3. No repeats and artist gap of 4, even when targets coincide.
  const grouped = songs(30, (id) => ({
    artist: `Artist ${id % 6}`,
    grit: 50 + (id % 30),
    punch: 50 + (id % 30),
    density: 50 + (id % 30),
    bpm: 110 + (id % 20),
  }));
  const upTargets = Array.from({ length: 10 }, (_, i) => curveTarget("up", 50, 110, i + 1));
  const spaced = pick(grouped, { ...options, queue: [1], count: 10, targets: upTargets, direction: "up", baseHardness: 50 });
  assert.equal(spaced.length, 10);
  assert.equal(new Set(spaced).size, 10);
  const artists = [1, ...spaced].map((id) => id % 6);
  artists.forEach((a, i) => assert.ok(!artists.slice(Math.max(0, i - 4), i).includes(a), String(artists)));

  const sameTargets = Array.from({ length: 10 }, () => ({ hardness: 70, bpm: 120 }));
  const uniqueIds = pick(grouped, { ...options, queue: [1], count: 10, targets: sameTargets, direction: "up", baseHardness: 50 });
  assert.equal(uniqueIds.length, 10);
  assert.equal(new Set(uniqueIds).size, 10);

  // 4. A library without measured songs still gives songs with no repeats and artist gap.
  const unmeasured = songs(20, (id) => ({ artist: `Artist ${id % 6}`, grit: null, punch: null, density: null, bpm: null }));
  const uTargets = Array.from({ length: 10 }, (_, i) => curveTarget("up", 50, null, i + 1));
  const uRes = pickWithReasons(unmeasured, { ...options, queue: [1], count: 10, targets: uTargets, direction: "up", baseHardness: 50 });
  assert.equal(uRes.length, 10);
  assert.equal(new Set(uRes.map((r) => r.id)).size, 10);
  const uArtists = [1, ...uRes.map((r) => r.id)].map((id) => id % 6);
  uArtists.forEach((a, i) => assert.ok(!uArtists.slice(Math.max(0, i - 4), i).includes(a), String(uArtists)));
  assert.ok(uRes.every((r) => !r.why.includes("building up") && !r.why.includes("winding down")));
});

test("pickWithReasons reason texts for building up and winding down", () => {
  const only = (seedProps, candProps, extraOpts = {}, extraTracks = []) =>
    pickWithReasons([song(1, { genre: "Jazz", ...seedProps }), song(2, { genre: "Metal", ...candProps }), ...extraTracks], {
      ...options,
      count: 1,
      ...extraOpts,
    })[0].why;

  // At least 2 above base -> "building up" first, then tempo part if it holds.
  assert.equal(
    only(
      { grit: 50, punch: 50, density: 50, bpm: 120 },
      { grit: 52, punch: 52, density: 52, bpm: 121 },
      { targets: [{ hardness: 53, bpm: 121.2 }], direction: "up", baseHardness: 50 },
    ),
    "building up · same tempo",
  );
  assert.equal(
    only(
      { grit: 50, punch: 50, density: 50, bpm: 120 },
      { grit: 56, punch: 56, density: 56, bpm: 127 },
      { targets: [{ hardness: 56, bpm: 122 }], direction: "up", baseHardness: 50 },
    ),
    "building up · +7 BPM",
  );
  assert.equal(
    only(
      { grit: 50, punch: 50, density: 50, bpm: 120 },
      { grit: 56, punch: 56, density: 56, bpm: 61 },
      { targets: [{ hardness: 56, bpm: 122 }], direction: "up", baseHardness: 50 },
    ),
    "building up · matching tempo",
  );
  assert.equal(
    only(
      { grit: 50, punch: 50, density: 50, bpm: 120 },
      { grit: 56, punch: 56, density: 56, bpm: 180 },
      { targets: [{ hardness: 56, bpm: 122 }], direction: "up", baseHardness: 50 },
    ),
    "building up",
  );

  // Tempo is compared with the song right before it, and says nothing after an unmeasured one.
  const steps = [
    song(1, { grit: 50, punch: 50, density: 50, bpm: 120, genre: "Jazz" }),
    song(2, { grit: 60, punch: 60, density: 60, bpm: 125, genre: "Metal" }),
    song(3, { grit: 70, punch: 70, density: 70, bpm: 131, genre: "Metal" }),
    song(4, { grit: 80, punch: 80, density: 80, bpm: null, genre: "Metal" }),
    song(5, { grit: 90, punch: 90, density: 90, bpm: 131, genre: "Metal" }),
  ];
  assert.deepEqual(
    pickWithReasons(steps, {
      ...options,
      count: 4,
      targets: [60, 70, 80, 90].map((hardness, i) => ({ hardness, bpm: [125, 131, null, 131][i] })),
      direction: "up",
      baseHardness: 50,
    }),
    [
      { id: 2, why: "building up · +5 BPM" },
      { id: 3, why: "building up · +6 BPM" },
      { id: 4, why: "building up" },
      { id: 5, why: "building up" },
    ],
  );

  // "building up" comes first even when forgotten album also applies, followed by tempo.
  const likedAlbumMate = song(3, { album: "Fav", artist: "Band", genre: "Rock", loved: true, playCount: 5, lastPlayed: 1e9 });
  assert.equal(
    only(
      { grit: 50, punch: 50, density: 50, bpm: 120 },
      { album: "Fav", artist: "Band", playCount: 0, grit: 56, punch: 56, density: 56, bpm: 122 },
      { targets: [{ hardness: 56, bpm: 122 }], direction: "up", baseHardness: 50, forgottenAlbums: true },
      [likedAlbumMate],
    ),
    "building up · same tempo",
  );

  // Less than 2 above base (or unmeasured) must not say "building up".
  assert.equal(
    only(
      { grit: 50, punch: 50, density: 50, bpm: 120 },
      { grit: 51, punch: 51, density: 51, bpm: 121 },
      { targets: [{ hardness: 53, bpm: 121.2 }], direction: "up", baseHardness: 50 },
    ),
    "same tempo",
  );
  assert.equal(
    only(
      { grit: 50, punch: 50, density: 50, bpm: 120 },
      { grit: 45, punch: 45, density: 45, bpm: 180 },
      { targets: [{ hardness: 53, bpm: 121.2 }], direction: "up", baseHardness: 50 },
    ),
    "from your library",
  );
  assert.equal(
    only(
      { grit: 50, punch: 50, density: 50, bpm: 120 },
      { grit: null, punch: null, density: null, bpm: null },
      { targets: [{ hardness: 56, bpm: 122 }], direction: "up", baseHardness: 50 },
    ),
    "from your library",
  );

  // Wind down: at least 2 below base -> "winding down", less than 2 -> omitted.
  assert.equal(
    only(
      { grit: 50, punch: 50, density: 50, bpm: 120 },
      { grit: 48, punch: 48, density: 48, bpm: 114 },
      { targets: [{ hardness: 47, bpm: 118 }], direction: "down", baseHardness: 50 },
    ),
    "winding down · −6 BPM",
  );
  assert.equal(
    only(
      { grit: 50, punch: 50, density: 50, bpm: 120 },
      { grit: 49, punch: 49, density: 49, bpm: 180 },
      { targets: [{ hardness: 47, bpm: 118 }], direction: "down", baseHardness: 50 },
    ),
    "from your library",
  );
});

test("100k-track performance smoke test with per-position targets completes under 250 ms", () => {
  const lib = Array.from({ length: 100_000 }, (_, i) => ({
    id: i + 1,
    artist: `Artist ${i % 2000}`,
    albumArtist: null,
    genre: i % 3 === 0 ? "Metal; Doom" : i % 3 === 1 ? "Electronic" : "Jazz",
    year: 1970 + (i % 56),
    rating: i % 11,
    playCount: i % 50,
    lastPlayed: null,
    loved: i % 7 === 0,
    bpm: 70 + (i % 110),
    grit: i % 101,
    punch: (i * 7) % 101,
    density: (i * 13) % 101,
  }));
  const targets = Array.from({ length: 10 }, (_, i) => curveTarget("up", 40, 110, i + 1));
  const [res, ms] = fastest(() => pickWithReasons(lib, {
    ...options,
    count: 10,
    weights: PRESETS.guitars,
    targets,
    direction: "up",
    baseHardness: 40,
    baseSound: { grit: 40, punch: 40, density: 40 },
    random: () => 0.5,
  }));
  assert.equal(res.length, 10);
  assert.equal(new Set(res.map((r) => r.id)).size, 10);
  assert.ok(ms < 250, `100k targeted pick took ${ms.toFixed(1)} ms (budget < 250 ms)`);
});

test("a direction keeps the starting song's style and level all the way, and stops where fitting songs run out", () => {
  const start = song(1, { title: "Start", grit: 80, punch: 65, density: 60, bpm: 130, duration: 200 });
  // 40 songs with the same kind of sound up to 85, and lots of harder ones that are all distortion and no punch.
  const fitting = Array.from({ length: 40 }, (_, i) =>
    song(100 + i, { title: `Fits ${i}`, grit: 78 + (i % 10), punch: 63 + (i % 10), density: 60 + (i % 10), bpm: 130 + (i % 12), duration: 200 }));
  const flat = Array.from({ length: 200 }, (_, i) =>
    song(500 + i, { title: `Flat ${i}`, grit: 100, punch: 20 + (i % 20), density: 95, bpm: 130 + (i % 15), duration: 200, loved: true, rating: 10 }));
  const lib = [start, ...fitting, ...flat];
  const queue = [1];
  for (let batch = 0; batch < 3; batch++) {
    const ids = pick(lib, {
      ...options,
      queue,
      count: 10,
      targets: Array.from({ length: 10 }, (_, i) => curveTarget("up", 68, 130, batch * 10 + i + 1)),
      direction: "up",
      baseHardness: 68,
      baseSound: { grit: 80, punch: 65, density: 60 },
    });
    assert.ok(ids.every((id) => id < 500), `batch ${batch}: ${ids}`);
    queue.push(...ids);
  }
});

test("jingles are left out unless the library has little else", () => {
  const lib = [song(1), song(2, { duration: 21, loved: true, rating: 10 }), ...Array.from({ length: 8 }, (_, i) => song(3 + i, { duration: 180 }))];
  assert.ok(!pick(lib, { ...options, count: 5 }).includes(2));
  assert.deepEqual(pick([song(1), song(2, { duration: 21 })], { ...options, count: 1 }), [2]);
});

test("the same song saved twice comes up once, in every mode", () => {
  const at = (h) => ({ grit: h, punch: h, density: h, bpm: 142 });
  const lib = [
    song(1, { ...at(80), title: "Start", duration: 200 }),
    song(2, { ...at(83), title: "Funky Beat", artist: "A", duration: 205, loved: true, rating: 10 }),
    song(3, { ...at(83), title: "FUNKY BEAT!", artist: "B", duration: 205.6, loved: true, rating: 10 }),
    song(4, { ...at(83), title: "Funky Beat", artist: "C", duration: 260 }),
    song(5, { ...at(84), title: "Start", artist: "D", duration: 201, loved: true, rating: 10 }),
    song(6, { ...at(84), title: "Other", artist: "E", duration: 205 }),
  ];
  const targets = [83, 84, 85].map((hardness) => ({ hardness, bpm: 142 }));
  for (const extra of [{}, { targets, direction: "up", baseHardness: 80 }, { seedId: 1, queue: [], moreLikeThis: true }]) {
    const ids = pick(lib, { ...options, queue: [1], count: 3, ...extra });
    assert.equal(ids.filter((id) => id === 2 || id === 3).length, 1, `${ids}`);
    assert.ok(ids.includes(4) && ids.includes(6), "another length is another song");
    assert.ok(!ids.includes(5), "a copy of a queued song");
  }
  // A tiny library may still repeat itself rather than run dry.
  const two = [song(1, { title: "Same", duration: 100 }), song(2, { title: "Same", duration: 100 })];
  assert.deepEqual(pick(two, { ...options, queue: [1], count: 1 }), [2]);
  assert.deepEqual(pick(two, { ...options, queue: [1], count: 1, targets, direction: "up", baseHardness: 50 }), [2]);
});

test("a direction doesn't step back, jump ahead, or lose its punch, even for a matching genre", () => {
  const near = { genre: "Breakcore", loved: true, rating: 10 };
  const from = song(1, { genre: "Breakcore", grit: 78, punch: 31, density: 85, bpm: 133 });
  const next = song(2, { genre: "Jazz", grit: 80, punch: 38, density: 84, bpm: 134 });
  const first = (extra, dir = "up") =>
    pickWithReasons([from, next, song(3, { ...near, ...extra })], {
      ...options,
      count: 1,
      targets: [{ hardness: dir === "up" ? 67 : 62, bpm: dir === "up" ? 134 : 132 }],
      direction: dir,
      baseHardness: 64.6,
    })[0].id;

  assert.equal(first({ grit: 81, punch: 37, density: 84, bpm: 134 }), 3, "the matching genre wins when it fits");
  assert.equal(first({ grit: 99, punch: 4, density: 92, bpm: 133 }), 2, "loud, but nothing hits");
  assert.equal(first({ grit: 70, punch: 30, density: 80, bpm: 134 }), 2, "softer");
  assert.equal(first({ grit: 97, punch: 100, density: 69, bpm: 134 }), 2, "far harder than its turn");
  assert.equal(first({ grit: 80, punch: 38, density: 84, bpm: 126 }), 2, "slower");
  assert.equal(first({ grit: 80, punch: 38, density: 84, bpm: 97 }), 2, "another tempo altogether");
  assert.equal(first({ grit: 80, punch: 38, density: 84, bpm: 67 }), 3, "half tempo still counts as the same");
});

test("with nothing better left, a song that steps back is picked but not called building up or shown as slower", () => {
  const only = (cand) =>
    pickWithReasons([song(1, { genre: "Jazz", grit: 60, punch: 60, density: 60, bpm: 130 }), song(2, { genre: "Metal", ...cand })], {
      ...options,
      count: 1,
      targets: [{ hardness: 53, bpm: 131 }],
      direction: "up",
      baseHardness: 40,
    })[0].why;
  assert.equal(only({ grit: 45, punch: 45, density: 45, bpm: 130 }), "same tempo");
  assert.equal(only({ grit: 60, punch: 60, density: 60, bpm: 125 }), "building up");
});

test("Build up and Wind down in main.js track n across batches, removals, skips, nudges, direction changes, resets, More like this, and turning off", async (t) => {
  const realRandom = Math.random;
  Math.random = () => 0.5;
  t.after(() => {
    Math.random = realRandom;
    deactivate();
  });

  const now = Date.now() / 1000;
  const lib = [
    song(1, { grit: 40, punch: 40, density: 40, bpm: 100, artist: "Seed 1" }),
    song(2, { grit: 80, punch: 80, density: 80, bpm: 140, artist: "Seed 2", lastPlayed: now }),
    song(999, { grit: 40, punch: 40, density: 40, bpm: 100, artist: "User Song" }),
    ...Array.from({ length: 101 }, (_, h) => song(100 + h, { grit: h, punch: h, density: h, bpm: null, artist: `Band ${h}` })),
  ];
  const q = { trackIds: [1, 999], current: 0, shuffle: false, repeat: "off" };
  const enqueued = [];
  const badges = [];
  const savedKeys = [];
  let onQueueCb;
  let onNowPlayingCb;
  let sidebarClick;
  const values = { on: "1" };
  const buttons = new Map();
  let dirSelect = null;
  let onCheckbox = null;
  let nudgeInfo = null;

  const makeEl = (tag, attrs = {}, kids = []) => {
    const el = {
      tagName: tag,
      isConnected: true,
      value: String(attrs.value ?? ""),
      checked: !!attrs.checked,
      disabled: false,
      textContent: kids.filter((k) => typeof k === "string").join(""),
      onchange: attrs.onchange,
      _kids: kids,
      addEventListener() {},
      setAttribute() {},
      replaceChildren(...c) {
        for (const x of c) {
          if (x?.tagName === "p" && !nudgeInfo) nudgeInfo = x;
        }
      },
    };
    if (tag === "select" && kids.some((k) => k?.textContent === "Keep it steady")) dirSelect = el;
    if (tag === "label" && kids.includes("Keep adding songs when the queue runs low")) onCheckbox = kids[0];
    return el;
  };

  const ctx = {
    settings: {
      get: (k) => values[k],
      set: async (k, v) => {
        values[k] = v;
        savedKeys.push(k);
      },
    },
    library: { tracks: async () => lib, onChange() {} },
    player: {
      queue: async () => ({ ...q, trackIds: [...q.trackIds] }),
      enqueue: async (ids, next, notes) => {
        enqueued.push({ ids: [...ids], next: !!next, notes });
        if (next && q.current !== null) q.trackIds.splice(q.current + 1, 0, ...ids);
        else q.trackIds.push(...ids);
      },
      remove: async (indices) => {
        for (const i of [...indices].sort((a, b) => b - a)) {
          if (q.current !== null && i > q.current) q.trackIds.splice(i, 1);
        }
      },
      play: async (ids, idx = 0) => {
        q.trackIds = [...ids];
        q.current = idx;
      },
      onQueue: (fn) => (onQueueCb = fn),
      onNowPlaying: (fn) => (onNowPlayingCb = fn),
      onListened() {},
    },
    ui: {
      addSidebarItem: ({ onClick }) => ((sidebarClick = onClick), { setBadge: (b) => badges.push(b), remove() {} }),
      addTrackMenuItem: () => ({ remove() {} }),
      addSettingsSection() {},
      toast() {},
      h: (tag, attrs = {}, ...kids) => {
        const walk = (arr) => {
          for (const k of arr) {
            if (k?._btn) buttons.set(k._btn, k._click);
            else if (k?._kids) walk(k._kids);
          }
        };
        walk(kids);
        return makeEl(tag, attrs, kids);
      },
      button: (label, onclick) => ({ _btn: label, _click: onclick, disabled: false }),
      modal: () => ({ body: makeEl("div"), footer: makeEl("div"), close() {} }),
    },
  };

  const tick = () => new Promise((r) => setTimeout(r, 15));
  const fireQueue = async () => (onQueueCb(), await tick());

  activate(ctx);
  await tick();
  await fireQueue();
  assert.equal(badges.at(-1), "on");

  sidebarClick();
  await tick();
  assert.ok(dirSelect, "Direction select is rendered in the panel");
  assert.deepEqual(
    dirSelect._kids.map((o) => o.textContent),
    ["Keep it steady", "Build up", "Wind down"],
  );
  assert.equal(dirSelect.value, "steady");
  assert.equal(dirSelect.disabled, false);
  assert.equal(nudgeInfo.textContent, "No live nudge active.");

  // Start "Build up" from track 1 (hardness 40, BPM 100); user pick 999 stays.
  dirSelect.value = "up";
  dirSelect.onchange({ target: dirSelect });
  await tick();
  assert.equal(badges.at(-1), "on · ↗");
  assert.equal(nudgeInfo.textContent, "Building up");
  assert.deepEqual(q.trackIds, [1, 999]);
  assert.deepEqual(savedKeys, [], "direction is never saved to settings");

  await fireQueue();
  assert.deepEqual(enqueued.at(-1).ids, [143, 146, 149, 152, 155, 158, 161, 164, 167, 170]);
  for (const id of enqueued.at(-1).ids) {
    assert.ok(enqueued.at(-1).notes[id].startsWith("building up"), enqueued.at(-1).notes[id]);
  }
  assert.equal(nudgeInfo.textContent, "Building up");
  await fireQueue();

  // Removing 4 upcoming auto-added songs moves n back from 10 to 6, so the next batch resumes at n = 7 (61).
  q.trackIds.splice(8, 4);
  await fireQueue();
  assert.deepEqual(enqueued.at(-1).ids.slice(0, 6), [161, 164, 167, 170, 173, 176]);
  assert.equal(nudgeInfo.textContent, "Building up, as far as it goes");
  await fireQueue();

  // Skipping a song still counts as played: n stays at 16 (capped at 76), does not move back.
  onNowPlayingCb(lib.find((x) => x.id === 143));
  onNowPlayingCb(lib.find((x) => x.id === 146));
  q.current = 10; // [1, 999, 143..167] played/playing; 7 songs remain ahead.
  await fireQueue();
  const afterSkipHardness = enqueued.at(-1).ids.map((id) => id - 100);
  const avgAfterSkip = afterSkipHardness.reduce((a, b) => a + b, 0) / afterSkipHardness.length;
  assert.ok(Math.abs(avgAfterSkip - 76) <= 6, `expected capped hardness ~76, got ${afterSkipHardness}`);
  assert.equal(nudgeInfo.textContent, "Building up, as far as it goes");
  await fireQueue();

  // Nudge on top: "+15 Harder" replaces upcoming songs (rolling n back to 9 played) and adds +15 on top.
  buttons.get("Harder")();
  await tick();
  assert.equal(badges.at(-1), "on · ↗", "direction arrow wins over nudge sign");
  assert.equal(nudgeInfo.textContent, "Building up · Harder (+15)");
  await fireQueue();
  assert.deepEqual(enqueued.at(-1).ids.slice(0, 3), [185, 188, 191]);
  assert.equal(nudgeInfo.textContent, "Building up, as far as it goes · Harder (+15)");
  await fireQueue();

  // Changing direction to "Wind down" starts from what is playing now (track 2: 80, 140 BPM) and keeps user pick 999.
  q.trackIds[10] = 2;
  q.trackIds.splice(11, 0, 999);
  dirSelect.value = "down";
  dirSelect.onchange({ target: dirSelect });
  await tick();
  assert.equal(badges.at(-1), "on · ↘", "wind down arrow wins over +15 nudge sign");
  assert.equal(nudgeInfo.textContent, "Winding down · Harder (+15)");
  assert.equal(q.trackIds.length, 12);
  assert.equal(q.trackIds[11], 999, "user-queued song stays on direction change");
  await fireQueue();
  assert.deepEqual(enqueued.at(-1).ids.slice(0, 3), [192, 189, 186]);
  await fireQueue();

  // Reset sets direction back to steady and clears nudges.
  buttons.get("Reset")();
  await tick();
  assert.equal(dirSelect.value, "steady");
  assert.equal(badges.at(-1), "on");
  assert.equal(nudgeInfo.textContent, "No live nudge active.");
  await fireQueue();
  await fireQueue();

  // "More like this" sets direction back to steady.
  dirSelect.value = "up";
  dirSelect.onchange({ target: dirSelect });
  await tick();
  assert.equal(badges.at(-1), "on · ↗");
  await fireQueue();
  await fireQueue();
  buttons.get("More like this")();
  await tick();
  assert.equal(dirSelect.value, "steady");
  assert.equal(badges.at(-1), "on");
  assert.equal(nudgeInfo.textContent, "No live nudge active.");
  await fireQueue();

  // Turning the plugin off resets direction to steady and disables the select.
  dirSelect.value = "down";
  dirSelect.onchange({ target: dirSelect });
  await tick();
  assert.equal(badges.at(-1), "on · ↘");
  await fireQueue();
  await fireQueue();
  onCheckbox.checked = false;
  onCheckbox.onchange({ target: onCheckbox });
  await tick();
  assert.equal(dirSelect.value, "steady");
  assert.equal(dirSelect.disabled, true);
  assert.equal(badges.at(-1), "");
  assert.equal(nudgeInfo.textContent, "No live nudge active.");

  // Turning back on keeps direction steady and re-enables the select.
  onCheckbox.checked = true;
  onCheckbox.onchange({ target: onCheckbox });
  await tick();
  assert.equal(dirSelect.value, "steady");
  assert.equal(dirSelect.disabled, false);
  assert.equal(badges.at(-1), "on");
});

test("Direction appears only in the panel (not Settings), starts disabled when off, and resets after a restart", async (t) => {
  const manifest = { id: "endless", name: "Endless queue", version: "1.0.0", main: "main.js" };
  const lib = songs(25, (id) => ({ grit: 40 + id, punch: 40 + id, density: 40 + id, bpm: 100 + id }));
  const q = { trackIds: [1], current: 0, shuffle: false, repeat: "off" };
  const saved = {};
  const wait = () => new Promise((r) => setTimeout(r, 100));

  const boot = async (initialSettings) => {
    const { port1: host, port2 } = new MessageChannel();
    const ops = [];
    const answers = {
      "library.tracks": () => lib,
      "player.queue": () => ({ ...q, trackIds: [...q.trackIds] }),
      "player.enqueue": (ids) => void q.trackIds.push(...ids),
      "player.remove": (indices) => {
        for (const i of [...indices].sort((a, b) => b - a)) {
          if (q.current !== null && i > q.current) q.trackIds.splice(i, 1);
        }
      },
      "settings.set": (key, value) => void (saved[key] = value),
    };
    host.onmessage = ({ data }) => {
      if (data.ops) ops.push(...data.ops);
      if (data.call) host.postMessage({ reply: data.id, ok: true, value: answers[data.call](...data.args) });
    };
    await createRuntime(port2, { manifest, settings: initialSettings, main: "main.js" }, async () => ({ activate, deactivate })).start();
    return { host, port2, ops };
  };

  const r1 = await boot({ on: "0" });
  t.after(() => (deactivate(), r1.host.close(), r1.port2.close()));

  // Settings section must NOT include Direction.
  r1.host.postMessage({ event: "section", index: 0, key: "s1" });
  await wait();
  const settingsWords = r1.ops.flatMap((op) => (op[0] === "add" || op[0] === "set" ? op[2] : [])).filter((k) => typeof k === "string");
  assert.ok(!settingsWords.includes("Direction"));
  assert.ok(!settingsWords.includes("Build up"));
  assert.ok(!settingsWords.includes("Wind down"));

  // Sidebar panel MUST include Direction with matching label/select styles, disabled while off.
  const opsBeforePanel = r1.ops.length;
  const sidebarOp = r1.ops.find(([kind]) => kind === "sidebar");
  r1.host.postMessage({ event: "sidebar", id: sidebarOp[1] });
  await wait();
  const panelOps = r1.ops.slice(opsBeforePanel);
  const panelWords = panelOps.flatMap((op) => (op[0] === "add" || op[0] === "set" ? op[2] : [])).filter((k) => typeof k === "string");
  for (const w of ["Direction", "Keep it steady", "Build up", "Wind down"]) assert.ok(panelWords.includes(w), w);

  const dirSpanOp = panelOps.find(([kind, , kids]) => kind === "add" && Array.isArray(kids) && kids.length === 1 && kids[0] === "Direction");
  const dirRowOp = panelOps.find(([kind, , kids]) => kind === "add" && Array.isArray(kids) && kids[0] === dirSpanOp[1]);
  const dirSelectId = dirRowOp[2][1];
  assert.ok(panelOps.some(([kind, id, name, val]) => kind === "attr" && id === dirSpanOp[1] && name === "style" && val.includes("width: 9.6em")));
  assert.ok(panelOps.some(([kind, id, name, val]) => kind === "attr" && id === dirSelectId && name === "style" && val.includes("flex: 0 1 auto")));
  assert.ok(panelOps.some(([kind, id, name, val]) => kind === "prop" && id === dirSelectId && name === "disabled" && val === true));

  // Turn on, pick "Build up", confirm enabled + badge + never saved.
  const onLabelOp = panelOps.find(([kind, , kids]) => kind === "add" && Array.isArray(kids) && kids[1] === "Keep adding songs when the queue runs low");
  const opsBeforeOn = r1.ops.length;
  r1.host.postMessage({ event: "dom", id: onLabelOp[2][0], type: "change", checked: true });
  await wait();
  assert.ok(r1.ops.slice(opsBeforeOn).some(([kind, id, name, val]) => kind === "prop" && id === dirSelectId && name === "disabled" && val === false));

  const opsBeforeDir = r1.ops.length;
  r1.host.postMessage({ event: "dom", id: dirSelectId, type: "change", value: "up" });
  await wait();
  assert.ok(r1.ops.slice(opsBeforeDir).some(([kind, id, text]) => kind === "badge" && id === sidebarOp[1] && text === "on · ↗"));
  assert.deepEqual(Object.keys(saved), ["on"]);

  // Restart: fresh activate() starts steady again.
  deactivate();
  r1.host.close();
  r1.port2.close();
  const r2 = await boot({ ...saved });
  t.after(() => (r2.host.close(), r2.port2.close()));
  await wait();
  const sidebarOp2 = r2.ops.find(([kind]) => kind === "sidebar");
  const badges2 = r2.ops.filter(([kind, id]) => kind === "badge" && id === sidebarOp2[1]).map((op) => op[2]);
  assert.equal(badges2.at(-1), "on");
});

test("Build up anchors from hardnessTarget when target mode is on, and unmeasured songs do not make the climb jump", async (t) => {
  const realRandom = Math.random;
  Math.random = () => 0.5;
  t.after(() => {
    Math.random = realRandom;
    deactivate();
  });

  const now = Date.now() / 1000;
  // Seed 1 has hardness 80, but hardnessMode is "target" with hardnessTarget = 20.
  const lib = [
    song(1, { grit: 80, punch: 80, density: 80, bpm: 120, artist: "Seed" }),
    song(500, { grit: null, punch: null, density: null, bpm: null, artist: "Unmeasured", loved: true, rating: 10 }),
    ...Array.from({ length: 101 }, (_, h) => song(100 + h, { grit: h, punch: h, density: h, bpm: null, artist: `Band ${h}`, lastPlayed: h === 23 ? now : null })),
  ];
  const q = { trackIds: [1], current: 0, shuffle: false, repeat: "off" };
  const enqueued = [];
  let onQueueCb;
  let sidebarClick;
  let dirSelect = null;
  const values = { on: "1", hardnessMode: "target", hardnessTarget: "20" };

  const makeEl = (tag, attrs = {}, kids = []) => {
    const el = {
      tagName: tag,
      isConnected: true,
      value: String(attrs.value ?? ""),
      checked: !!attrs.checked,
      disabled: false,
      textContent: kids.filter((k) => typeof k === "string").join(""),
      onchange: attrs.onchange,
      _kids: kids,
      addEventListener() {},
      setAttribute() {},
      replaceChildren() {},
    };
    if (tag === "select" && kids.some((k) => k?.textContent === "Keep it steady")) dirSelect = el;
    return el;
  };

  const ctx = {
    settings: { get: (k) => values[k], set: async (k, v) => void (values[k] = v) },
    library: { tracks: async () => lib, onChange() {} },
    player: {
      queue: async () => ({ ...q, trackIds: [...q.trackIds] }),
      enqueue: async (ids) => {
        enqueued.push([...ids]);
        q.trackIds.push(...ids);
      },
      remove: async (indices) => {
        for (const i of [...indices].sort((a, b) => b - a)) {
          if (q.current !== null && i > q.current) q.trackIds.splice(i, 1);
        }
      },
      onQueue: (fn) => (onQueueCb = fn),
      onNowPlaying() {},
      onListened() {},
    },
    ui: {
      addSidebarItem: ({ onClick }) => ((sidebarClick = onClick), { setBadge() {}, remove() {} }),
      addTrackMenuItem: () => ({ remove() {} }),
      addSettingsSection() {},
      toast() {},
      h: (tag, attrs = {}, ...kids) => makeEl(tag, attrs, kids),
      button: () => ({ disabled: false }),
      modal: () => ({ body: makeEl("div"), footer: makeEl("div"), close() {} }),
    },
  };

  const tick = () => new Promise((r) => setTimeout(r, 15));
  const fireQueue = async () => (onQueueCb(), await tick());

  activate(ctx);
  await tick();
  await fireQueue();
  sidebarClick();
  await tick();

  dirSelect.value = "up";
  dirSelect.onchange({ target: dirSelect });
  await tick();
  await fireQueue();
  // Base anchored from hardnessTarget (20): steps 1..10 target 23, 26, 29, 32, 35, 38, 41, 44, 47, 50.
  // Track 123 was recently played, so step 1 picks nearby (122 or 124), and steps 2..10 pick exact 126..150.
  const batch1 = enqueued.at(-1);
  assert.deepEqual(batch1.slice(1), [126, 129, 132, 135, 138, 141, 144, 147, 150]);
  await fireQueue();

  // Even after advancing onto an unmeasured track in the queue, batch 2 continues smoothly at n = 11 (20 + 33 = 53) and n = 12 (56).
  q.trackIds.splice(1, 0, 500);
  q.current = 2; // track 500 played, batch1[0] playing, 9 songs ahead (< 10).
  await fireQueue();
  assert.deepEqual(enqueued.at(-1).slice(0, 2), [153, 156]);
});
