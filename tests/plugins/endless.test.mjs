// Tests for the endless queue plugin. Run with: npm run test:plugins

import assert from "node:assert/strict";
import { test } from "node:test";
import { activate, deactivate } from "../../plugins/endless/main.js";
import { FORGOTTEN_ALBUM_BONUS, hardnessOf, normalizeWeights, pick, PRESETS } from "../../plugins/endless/picker.js";
import { createRuntime } from "../../src/plugin-runtime.js";

const song = (id, more = {}) => ({ id, artist: `Artist ${id}`, albumArtist: null, genre: "Metal", year: 2000, rating: 0, playCount: 0, lastPlayed: null, loved: false, ...more });
const options = { queue: [1], count: 5, familiar: 50, genre: "", lovedOnly: false, skipped: new Set(), now: 1e9, random: () => 0.5 };
const songs = (n, more = () => ({})) => Array.from({ length: n }, (_, i) => song(i + 1, more(i + 1)));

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
  const t0 = performance.now();
  const ids = pick(lib, {
    ...options,
    count: 10,
    hardnessMode: "target",
    hardnessTarget: 75,
    weights: PRESETS.guitars,
    random: () => 0.5,
  });
  const ms = performance.now() - t0;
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
  const t0 = performance.now();
  const ids = pick(lib, {
    ...options,
    count: 10,
    hardnessMode: "target",
    hardnessTarget: 75,
    weights: PRESETS.guitars,
    forgottenAlbums: true,
    random: () => 0.5,
  });
  const ms = performance.now() - t0;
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
