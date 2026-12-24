import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "rolldown";

const out = await build({ input: fileURLToPath(new URL("../../src/util.ts", import.meta.url)), write: false, output: { format: "esm" } });
const file = join(mkdtempSync(join(tmpdir(), "hc-util-")), "util.mjs");
writeFileSync(file, out.output[0].code);
const { fmtTotal, initial } = await import(pathToFileURL(file).href);

test("totals never show 60 minutes", () => {
  assert.equal(fmtTotal(3599), "1 h 0 min");
  assert.equal(fmtTotal(7199), "2 h 0 min");
  assert.equal(fmtTotal(59 * 60), "59 min");
  assert.equal(fmtTotal(90 * 60), "1 h 30 min");
  assert.equal(fmtTotal(2 * 86400), "2.0 days");
});

test("a tile shows the first letter, or a whole emoji", () => {
  assert.equal(initial("  harbor lights"), "H");
  assert.equal(initial("🎸 guitar songs"), "🎸");
  assert.equal(initial("👨‍👩‍👧 family trip"), "👨‍👩‍👧");
  assert.equal(initial("🇯🇵 city pop"), "🇯🇵");
  assert.equal(initial("夜の図書館"), "夜");
  assert.equal(initial("   "), "♫");
});
