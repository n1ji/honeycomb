import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "rolldown";

const out = await build({
  input: fileURLToPath(new URL("../../src/ui/coverslib.ts", import.meta.url)),
  write: false,
  output: { format: "esm" },
});
const file = join(mkdtempSync(join(tmpdir(), "hc-covers-")), "coverslib.mjs");
writeFileSync(file, out.output[0].code);
const {
  albumTitle,
  applySelection,
  artistName,
  coversEmptyText,
  emptySelection,
  groupAlbums,
  moveCursor,
  parseCoverSort,
  remapSelection,
  selectAll,
  sortAlbums,
} = await import(pathToFileURL(file).href);

let nextId = 0;
const song = (o = {}) => ({
  id: ++nextId,
  title: `Track ${nextId}`,
  artist: "Ann",
  albumArtist: "",
  album: "First",
  year: 2001,
  trackNo: 1,
  discNo: 1,
  duration: 180,
  dateAdded: 100,
  hasArt: false,
  ...o,
});

test("same album title by two artists stays two albums", () => {
  const a1 = song({ artist: "Alpha", album: "Greatest Hits", trackNo: 1, hasArt: true });
  const a2 = song({ artist: "Alpha", album: "Greatest Hits", trackNo: 2 });
  const b1 = song({ artist: "Beta", album: "Greatest Hits", trackNo: 1 });
  const albums = groupAlbums([a1, b1, a2]);
  assert.equal(albums.length, 2);
  const byArtist = new Map(albums.map((a) => [a.artist, a]));
  assert.deepEqual(byArtist.get("Alpha").ids, [a1.id, a2.id]);
  assert.equal(byArtist.get("Alpha").artId, a1.id);
  assert.deepEqual(byArtist.get("Beta").ids, [b1.id]);
  assert.equal(byArtist.get("Beta").artId, null);
  assert.notEqual(byArtist.get("Alpha").key, byArtist.get("Beta").key);
});

test("albumArtist groups guest tracks into one album", () => {
  const t1 = song({ artist: "Ann feat. Bo", albumArtist: "Ann", album: "Collab", trackNo: 1 });
  const t2 = song({ artist: "Ann feat. Cy", albumArtist: "Ann", album: "Collab", trackNo: 2 });
  const albums = groupAlbums([t1, t2]);
  assert.equal(albums.length, 1);
  assert.equal(albums[0].artist, "Ann");
  assert.deepEqual(albums[0].ids, [t1.id, t2.id]);
});

test("missing album groups per album artist as Unknown album", () => {
  const a1 = song({ artist: "Ann", album: "", trackNo: 1 });
  const a2 = song({ artist: "Ann", album: "", trackNo: 2 });
  const b1 = song({ artist: "Bo", album: "", trackNo: 1 });
  const c1 = song({ artist: "", albumArtist: "", album: "", trackNo: 1 });
  const albums = groupAlbums([a1, b1, a2, c1]);
  assert.equal(albums.length, 3);
  for (const a of albums) {
    assert.equal(a.title, "");
    assert.equal(albumTitle(a), "Unknown album");
  }
  const byArtist = new Map(albums.map((a) => [a.artist, a]));
  assert.deepEqual(byArtist.get("Ann").ids, [a1.id, a2.id]);
  assert.deepEqual(byArtist.get("Bo").ids, [b1.id]);
  assert.equal(artistName(byArtist.get("").artist), "Unknown artist");
});

test("missing year stays null and picks the first known year if present", () => {
  const n1 = song({ artist: "Ann", album: "Timeless", year: null, trackNo: 1 });
  const n2 = song({ artist: "Ann", album: "Timeless", year: 0, trackNo: 2 });
  const m1 = song({ artist: "Bo", album: "Mixed", year: null, trackNo: 1 });
  const m2 = song({ artist: "Bo", album: "Mixed", year: 1998, trackNo: 2 });
  const albums = groupAlbums([n1, n2, m1, m2]);
  const byTitle = new Map(albums.map((a) => [a.title, a]));
  assert.equal(byTitle.get("Timeless").year, null);
  assert.equal(byTitle.get("Mixed").year, 1998);
});

test("partial albums keep only visible tracks and order them by disc and track", () => {
  const d2t1 = song({ artist: "Ann", album: "Double", discNo: 2, trackNo: 1, title: "D2T1", dateAdded: 500, duration: 200, hasArt: true });
  const d1t5 = song({ artist: "Ann", album: "Double", discNo: 1, trackNo: 5, title: "D1T5", dateAdded: 100, duration: 150, hasArt: false });
  const d1t2 = song({ artist: "Ann", album: "Double", discNo: 1, trackNo: 2, title: "D1T2", dateAdded: 300, duration: 120, hasArt: true });
  const albums = groupAlbums([d2t1, d1t5, d1t2]);
  assert.equal(albums.length, 1);
  assert.deepEqual(albums[0].ids, [d1t2.id, d1t5.id, d2t1.id]);
  assert.equal(albums[0].artId, d1t2.id);
  assert.equal(albums[0].added, 500);
  assert.equal(albums[0].duration, 470);
});

test("each sort order compares with collator and puts empty names and unknown years last", () => {
  const tracks = [
    song({ artist: "Zed", album: "Beta", year: 2010, dateAdded: 10 }),
    song({ artist: "alpha", album: "Second", year: 2020, dateAdded: 30 }),
    song({ artist: "Alpha", album: "First", year: 2015, dateAdded: 20 }),
    song({ artist: "Alpha", album: "Earlier", year: 2015, dateAdded: 15 }),
    song({ artist: "Alpha", album: "Undated", year: null, dateAdded: 40 }),
    song({ artist: "Éclair", album: "Arc", year: 2024, dateAdded: 50 }),
    song({ artist: "Beta", album: "", year: 2005, dateAdded: 60 }),
    song({ artist: "", album: "Orphan", year: 1999, dateAdded: 5 }),
  ];
  const grouped = groupAlbums(tracks);
  const label = (a) => `${a.artist || "(no artist)"} / ${a.title || "(no album)"}`;

  // Artist: artist -> year asc (unknown last) -> title; empty artist last.
  assert.deepEqual(sortAlbums(grouped, "artist").map(label), [
    "Alpha / Earlier",
    "Alpha / First",
    "alpha / Second",
    "Alpha / Undated",
    "Beta / (no album)",
    "Éclair / Arc",
    "Zed / Beta",
    "(no artist) / Orphan",
  ]);

  // Album: title (collator, empty last) -> artist -> year.
  assert.deepEqual(sortAlbums(grouped, "album").map(label), [
    "Éclair / Arc",
    "Zed / Beta",
    "Alpha / Earlier",
    "Alpha / First",
    "(no artist) / Orphan",
    "alpha / Second",
    "Alpha / Undated",
    "Beta / (no album)",
  ]);

  // Year: newest first, unknown years last.
  assert.deepEqual(sortAlbums(grouped, "year").map(label), [
    "Éclair / Arc",
    "alpha / Second",
    "Alpha / Earlier",
    "Alpha / First",
    "Zed / Beta",
    "Beta / (no album)",
    "(no artist) / Orphan",
    "Alpha / Undated",
  ]);

  // Recently added: newest dateAdded first.
  assert.deepEqual(sortAlbums(grouped, "added").map(label), [
    "Beta / (no album)",
    "Éclair / Arc",
    "Alpha / Undated",
    "alpha / Second",
    "Alpha / First",
    "Alpha / Earlier",
    "Zed / Beta",
    "(no artist) / Orphan",
  ]);

  assert.equal(parseCoverSort(undefined), "artist");
  assert.equal(parseCoverSort("bogus"), "artist");
  assert.equal(parseCoverSort("year"), "year");
});

test("keyboard navigation handles edges, wrapping tiles and a half-full last row", () => {
  assert.equal(moveCursor(-1, "ArrowRight", 0, 4, 2), -1);
  assert.equal(moveCursor(-1, "ArrowDown", 6, 4, 2), 0);
  assert.equal(moveCursor(-1, "End", 6, 4, 2), 5);

  // 6 tiles in 4 columns:
  // [0] [1] [2] [3]
  // [4] [5]
  assert.equal(moveCursor(0, "ArrowLeft", 6, 4, 2), 0);
  assert.equal(moveCursor(0, "ArrowUp", 6, 4, 2), 0);
  assert.equal(moveCursor(2, "ArrowUp", 6, 4, 2), 2);
  assert.equal(moveCursor(3, "ArrowRight", 6, 4, 2), 4);
  assert.equal(moveCursor(4, "ArrowLeft", 6, 4, 2), 3);
  assert.equal(moveCursor(5, "ArrowRight", 6, 4, 2), 5);

  // Moving down into a half-full last row clamps to the last tile.
  assert.equal(moveCursor(0, "ArrowDown", 6, 4, 2), 4);
  assert.equal(moveCursor(1, "ArrowDown", 6, 4, 2), 5);
  assert.equal(moveCursor(2, "ArrowDown", 6, 4, 2), 5);
  assert.equal(moveCursor(3, "ArrowDown", 6, 4, 2), 5);

  // Already on the last row: Down and PageDown stay put instead of jumping sideways.
  assert.equal(moveCursor(4, "ArrowDown", 6, 4, 2), 4);
  assert.equal(moveCursor(4, "PageDown", 6, 4, 2), 4);
  assert.equal(moveCursor(5, "ArrowDown", 6, 4, 2), 5);
  assert.equal(moveCursor(5, "ArrowUp", 6, 4, 2), 1);

  // Multi-row PageDown / PageUp / Home / End on 14 tiles (4x3 + 2).
  assert.equal(moveCursor(3, "PageDown", 14, 4, 2), 11);
  assert.equal(moveCursor(11, "PageDown", 14, 4, 2), 13);
  assert.equal(moveCursor(12, "PageDown", 14, 4, 2), 12);
  assert.equal(moveCursor(13, "PageUp", 14, 4, 2), 5);
  assert.equal(moveCursor(6, "PageUp", 14, 4, 2), 2);
  assert.equal(moveCursor(2, "PageUp", 14, 4, 2), 2);
  assert.equal(moveCursor(7, "Home", 14, 4, 2), 0);
  assert.equal(moveCursor(7, "End", 14, 4, 2), 13);

  // Narrow single-column grid.
  assert.equal(moveCursor(1, "ArrowDown", 3, 1, 2), 2);
  assert.equal(moveCursor(2, "ArrowDown", 3, 1, 2), 2);
});

test("range selection works forward, backward, reversing and with toggle", () => {
  let s = emptySelection();
  s = applySelection(s, 3, 8);
  assert.deepEqual([...s.selected], [3]);
  assert.equal(s.anchor, 3);
  assert.equal(s.cursor, 3);

  // Forward range from anchor 3 -> 6.
  s = applySelection(s, 6, 8, { range: true });
  assert.deepEqual([...s.selected].sort((a, b) => a - b), [3, 4, 5, 6]);
  assert.equal(s.anchor, 3);
  assert.equal(s.cursor, 6);

  // Reverse direction from the same anchor 3 -> 1.
  s = applySelection(s, 1, 8, { range: true });
  assert.deepEqual([...s.selected].sort((a, b) => a - b), [1, 2, 3]);
  assert.equal(s.anchor, 3);
  assert.equal(s.cursor, 1);

  // Toggle adds 6 and moves anchor/cursor to 6.
  s = applySelection(s, 6, 8, { toggle: true });
  assert.deepEqual([...s.selected].sort((a, b) => a - b), [1, 2, 3, 6]);
  assert.equal(s.anchor, 6);
  assert.equal(s.cursor, 6);

  // Toggle+range adds 4..6 without dropping 1..3.
  s = applySelection(s, 4, 8, { toggle: true, range: true });
  assert.deepEqual([...s.selected].sort((a, b) => a - b), [1, 2, 3, 4, 5, 6]);
  assert.equal(s.anchor, 6);
  assert.equal(s.cursor, 4);

  // Toggle off removes an item.
  s = applySelection(s, 2, 8, { toggle: true });
  assert.equal(s.selected.has(2), false);

  // Shift-click with no anchor selects the clicked tile and anchors there.
  const fresh = applySelection(emptySelection(), 4, 8, { range: true });
  assert.deepEqual([...fresh.selected], [4]);
  assert.equal(fresh.anchor, 4);
  assert.equal(fresh.cursor, 4);

  // Select all preserves valid cursor/anchor.
  const all = selectAll(4, { selected: new Set([2]), anchor: 2, cursor: 2 });
  assert.deepEqual([...all.selected], [0, 1, 2, 3]);
  assert.equal(all.cursor, 2);
  assert.equal(all.anchor, 2);
});

test("remapSelection preserves selection by album key across reloads", () => {
  const next = remapSelection(new Set(["b", "d", "gone"]), "b", "d", ["a", "b", "c", "d"]);
  assert.deepEqual([...next.selected].sort((a, b) => a - b), [1, 3]);
  assert.equal(next.anchor, 1);
  assert.equal(next.cursor, 3);
});

test("empty messages fit empty library, search and playlists", () => {
  assert.match(
    coversEmptyText({ viewKind: "library", totalTracks: 0, viewTrackCount: 0, search: "", hasFilters: false }),
    /library is empty/i,
  );
  assert.match(
    coversEmptyText({ viewKind: "library", totalTracks: 50, viewTrackCount: 50, search: "zzqx", hasFilters: false }),
    /zzqx/,
  );
  assert.match(
    coversEmptyText({ viewKind: "playlist", playlistKind: "manual", totalTracks: 50, viewTrackCount: 0, search: "", hasFilters: false }),
    /playlist is empty/i,
  );
  assert.match(
    coversEmptyText({ viewKind: "playlist", playlistKind: "smart", totalTracks: 50, viewTrackCount: 0, search: "", hasFilters: false }),
    /rules/i,
  );
  assert.match(
    coversEmptyText({ viewKind: "inbox", totalTracks: 50, viewTrackCount: 0, search: "", hasFilters: false }),
    /inbox is empty/i,
  );
});
