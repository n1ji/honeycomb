import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "rolldown";

const out = await build({
  input: {
    store: fileURLToPath(new URL("../../src/store.ts", import.meta.url)),
    listenlib: fileURLToPath(new URL("../../src/ui/listenlib.ts", import.meta.url)),
  },
  write: false,
  output: { format: "esm", entryFileNames: "[name].mjs", chunkFileNames: "[name]-[hash].mjs" },
});
const dir = mkdtempSync(join(tmpdir(), "hc-store-"));
for (const item of out.output) {
  if (item.type === "chunk") writeFileSync(join(dir, item.fileName), item.code);
}
const { store } = await import(pathToFileURL(join(dir, "store.mjs")).href);
const { library } = await import(pathToFileURL(join(dir, "listenlib.mjs")).href);

let nextId = 0;
const track = (o = {}) => ({
  id: ++nextId,
  path: `/music/track-${nextId}.flac`,
  title: `Track ${nextId}`,
  artist: "Ann",
  albumArtist: "",
  album: "First",
  genre: "Rock",
  composer: "",
  comment: "",
  year: 2020,
  trackNo: 1,
  discNo: 1,
  duration: 200,
  bitrate: 900,
  sampleRate: 44100,
  format: "FLAC",
  rating: 0,
  playCount: 0,
  lastPlayed: null,
  dateAdded: 100,
  mtime: 100,
  hasArt: false,
  loved: false,
  inbox: false,
  bitDepth: 16,
  bpm: null,
  grit: null,
  punch: null,
  density: null,
  ...o,
});

const withTauriInvoke = async (invoke, fn) => {
  const prev = globalThis.window;
  globalThis.window = { __TAURI_INTERNALS__: { invoke } };
  try {
    await fn();
  } finally {
    if (prev === undefined) delete globalThis.window;
    else globalThis.window = prev;
  }
};

test("sound-only updates bump tracksVersion but not libraryVersion or library() cache", () => {
  const t = track({ title: "Steady", album: "Echo" });
  let events = 0;
  store.on("tracks", () => events++);

  const tv0 = store.tracksVersion;
  const lv0 = store.libraryVersion;

  store.updateTracks([t]);
  assert.equal(store.tracksVersion, tv0 + 1);
  assert.equal(store.libraryVersion, lv0 + 1);
  assert.equal(events, 1);

  const libBefore = library();
  assert.equal(libBefore.songs.includes(t.id), true);

  store.updateTracks([{ ...t, bpm: 124, grit: 35, punch: 60, density: 70 }], true);
  assert.equal(store.tracksVersion, tv0 + 2);
  assert.equal(store.libraryVersion, lv0 + 1);
  assert.equal(events, 2);
  assert.equal(store.tracks.get(t.id).bpm, 124);
  assert.strictEqual(library(), libBefore);

  store.updateTracks([{ ...store.tracks.get(t.id), loved: true }]);
  assert.equal(store.tracksVersion, tv0 + 3);
  assert.equal(store.libraryVersion, lv0 + 2);
  assert.equal(events, 3);
  assert.notStrictEqual(library(), libBefore);
});

test("loadTracks and removeTracks bump both counters while loadRemote bumps neither", async () => {
  const a = track({ title: "One" });
  const b = track({ title: "Two" });
  const fields = Object.keys(a);
  const rows = [a, b].map((t) => fields.map((f) => t[f]));

  let events = 0;
  store.on("tracks", () => events++);

  await withTauriInvoke(
    async (cmd) => {
      if (cmd === "get_tracks") return { fields, rows };
      if (cmd === "remote_states") return { ids: [a.id], states: ["pinned"] };
      if (cmd === "servers") return [];
      if (cmd === "get_folders") return [];
      throw new Error(`unexpected command ${cmd}`);
    },
    async () => {
      const tv0 = store.tracksVersion;
      const lv0 = store.libraryVersion;

      await store.loadTracks();
      assert.equal(store.tracksVersion, tv0 + 1);
      assert.equal(store.libraryVersion, lv0 + 1);
      assert.equal(events, 1);

      await store.loadRemote();
      assert.equal(store.tracksVersion, tv0 + 1);
      assert.equal(store.libraryVersion, lv0 + 1);
      assert.equal(events, 2);
      assert.equal(store.remote.get(a.id), "pinned");

      await store.removeTracks([b.id]);
      assert.equal(store.tracksVersion, tv0 + 2);
      assert.equal(store.libraryVersion, lv0 + 2);
      assert.equal(events, 3);
      assert.equal(store.tracks.has(b.id), false);
    },
  );
});
