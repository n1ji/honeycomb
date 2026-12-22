import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "rolldown";

const out = await build({
  input: fileURLToPath(new URL("../../src/ui/tracklistlib.ts", import.meta.url)),
  write: false,
  output: { format: "esm" },
});
const file = join(mkdtempSync(join(tmpdir(), "hc-tracklist-")), "tracklistlib.mjs");
writeFileSync(file, out.output[0].code);
const { columnMinWidth, columnsMinWidth, columnTrack } = await import(pathToFileURL(file).href);

const DEFAULT_COLS = [
  { key: "trackNo", width: "44px" },
  { key: "title", min: 80, grow: 2 },
  { key: "artist", min: 60, grow: 1.3 },
  { key: "album", min: 60, grow: 1.3 },
  { key: "year", width: "52px" },
  { key: "genre", min: 44, grow: 0.7 },
  { key: "duration", width: "56px" },
  { key: "loved", width: "32px" },
  { key: "rating", width: "90px" },
  { key: "playCount", width: "50px" },
];

test("sums fixed and stretchy column minimums", () => {
  assert.equal(columnsMinWidth(DEFAULT_COLS), 568);
  assert.equal(columnsMinWidth([]), 0);
});

test("counts resized fixed columns and keeps min for resized stretchy columns", () => {
  assert.equal(columnTrack({ key: "year", width: "52px" }, 80), "80px");
  assert.equal(columnMinWidth({ key: "year", width: "52px" }, 80), 80);
  assert.equal(columnTrack({ key: "title", min: 80, grow: 2 }, 300), "minmax(80px, 300px)");
  assert.equal(columnMinWidth({ key: "title", min: 80, grow: 2 }, 300), 80);

  // Year 52 -> 80 (+28), rating 90 -> 40 (-50), title/artist stretchy minimums stay unchanged.
  assert.equal(columnsMinWidth(DEFAULT_COLS, { year: 80, rating: 40, title: 300, artist: 40 }), 546);
});

test("reflects customized column sets", () => {
  const minimal = [
    { key: "title", min: 80, grow: 2 },
    { key: "duration", width: "56px" },
  ];
  assert.equal(columnsMinWidth(minimal), 136);

  const extra = [
    ...DEFAULT_COLS,
    { key: "bpm", width: "52px" },
    { key: "bitrate", width: "74px" },
    { key: "comment", min: 60, grow: 1 },
  ];
  assert.equal(columnsMinWidth(extra), 754);
});

test("ignores non-positive or non-finite saved widths", () => {
  const year = { key: "year", width: "52px" };
  const title = { key: "title", min: 80, grow: 2 };
  for (const bad of [0, -20, Number.NaN, Number.POSITIVE_INFINITY, undefined]) {
    assert.equal(columnTrack(year, bad), "52px");
    assert.equal(columnMinWidth(year, bad), 52);
    assert.equal(columnTrack(title, bad), "minmax(80px, 2fr)");
    assert.equal(columnMinWidth(title, bad), 80);
  }
});
