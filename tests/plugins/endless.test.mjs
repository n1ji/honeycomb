// Tests for the endless queue plugin. Run with: npm run test:plugins

import assert from "node:assert/strict";
import { test } from "node:test";
import { activate, deactivate } from "../../plugins/endless/main.js";
import { pick } from "../../plugins/endless/picker.js";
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
