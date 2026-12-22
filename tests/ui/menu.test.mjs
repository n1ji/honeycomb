import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "rolldown";

const out = await build({
  input: fileURLToPath(new URL("../../src/ui/menulib.ts", import.meta.url)),
  write: false,
  output: { format: "esm" },
});
const file = join(mkdtempSync(join(tmpdir(), "hc-menu-")), "menulib.mjs");
writeFileSync(file, out.output[0].code);
const { positionSubmenu, SUBMENU_MARGIN, SUBMENU_OFFSET_Y } = await import(pathToFileURL(file).href);

test("opens to the right aligned with its row when there is room", () => {
  const pos = positionSubmenu(
    { left: 100, right: 280, top: 120 },
    { width: 220, height: 180 },
    { width: 1000, height: 700 },
  );
  assert.deepEqual(pos, { left: 180, top: SUBMENU_OFFSET_Y, flipped: false, clampedX: false });
});

test("uses the measured width when deciding whether to flip left", () => {
  // 800 + 180 would fit, but the measured width (260) would cross the right margin.
  const wide = positionSubmenu(
    { left: 620, right: 800, top: 100 },
    { width: 260, height: 120 },
    { width: 1000, height: 700 },
  );
  assert.deepEqual(wide, { left: -260, top: SUBMENU_OFFSET_Y, flipped: true, clampedX: false });

  // Exact fit at viewport.width - margin stays right; 1px further flips left.
  const exact = positionSubmenu(
    { left: 500, right: 736, top: 100 },
    { width: 260, height: 100 },
    { width: 1000, height: 700 },
  );
  assert.equal(exact.flipped, false);
  assert.equal(exact.clampedX, false);

  const over = positionSubmenu(
    { left: 500, right: 737, top: 100 },
    { width: 260, height: 100 },
    { width: 1000, height: 700 },
  );
  assert.equal(over.flipped, true);
  assert.equal(over.clampedX, false);
  assert.equal(over.left, -260);
});

test("shifts up just enough to leave a 4px margin at the bottom", () => {
  const row = { left: 100, right: 280, top: 550 };
  const sub = { width: 200, height: 400 };
  const viewport = { width: 1000, height: 700 };
  const pos = positionSubmenu(row, sub, viewport);
  assert.equal(pos.top, -254);
  assert.equal(row.top + pos.top + sub.height, viewport.height - SUBMENU_MARGIN);

  // Exact fit at the bottom stays at the default offset; 1px lower moves up by 1px.
  assert.equal(positionSubmenu({ left: 100, right: 280, top: 301 }, sub, viewport).top, SUBMENU_OFFSET_Y);
  assert.equal(positionSubmenu({ left: 100, right: 280, top: 302 }, sub, viewport).top, SUBMENU_OFFSET_Y - 1);
});

test("never moves above the top margin", () => {
  const nearTop = positionSubmenu(
    { left: 100, right: 280, top: 6 },
    { width: 200, height: 150 },
    { width: 1000, height: 700 },
  );
  assert.equal(6 + nearTop.top, SUBMENU_MARGIN);

  const tallerThanWindow = positionSubmenu(
    { left: 100, right: 280, top: 300 },
    { width: 200, height: 600 },
    { width: 1000, height: 500 },
  );
  assert.equal(300 + tallerThanWindow.top, SUBMENU_MARGIN);
});

test("clamps horizontally inside narrow windows when neither side fits", () => {
  const preferLeft = positionSubmenu(
    { left: 260, right: 440, top: 100 },
    { width: 320, height: 180 },
    { width: 640, height: 500 },
  );
  assert.equal(preferLeft.flipped, true);
  assert.equal(preferLeft.clampedX, true);
  assert.equal(260 + preferLeft.left, SUBMENU_MARGIN);
  assert.ok(260 + preferLeft.left + 320 <= 640 - SUBMENU_MARGIN);

  const preferRight = positionSubmenu(
    { left: 120, right: 300, top: 100 },
    { width: 320, height: 180 },
    { width: 560, height: 500 },
  );
  assert.equal(preferRight.flipped, false);
  assert.equal(preferRight.clampedX, true);
  assert.equal(120 + preferRight.left + 320, 560 - SUBMENU_MARGIN);
});
