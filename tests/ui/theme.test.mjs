import { test } from "node:test";
import assert from "node:assert/strict";
import { customColors, toneOf } from "../../src/ui/themelib.ts";

const DARK = { bg: "#1b1c1f", panel: "#232428" };
const LIGHT = { bg: "#f3f3f5", panel: "#ffffff" };

const lum = (hex) => {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};
const contrast = (a, b) => {
  const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
};

test("no custom colors change nothing", () => {
  assert.deepEqual(customColors("", "", DARK), { vars: {}, mixed: false });
});

test("text reads on both colors, whichever of them are custom", () => {
  const picks = ["", "#ffffff", "#000000", "#f5a623", "#1c7ed6", "#a9a9a9", "#2b2c31"];
  for (const theme of [DARK, LIGHT]) {
    for (const bg of picks) {
      for (const panel of picks) {
        if (!bg && !panel) continue;
        const { vars, mixed } = customColors(bg, panel, theme);
        const onPanel = mixed ? vars["--panel-text"] : vars["--text"];
        const label = `bg ${bg || theme.bg}, panel ${panel || theme.panel}`;
        assert.ok(contrast(vars["--text"], bg || theme.bg) >= 2.8, label);
        assert.ok(contrast(onPanel, panel || theme.panel) >= 2.8, label);
        assert.equal(mixed, toneOf(bg || theme.bg) !== toneOf(panel || theme.panel), label);
      }
    }
  }
});

test("only a mix of light and dark splits the text", () => {
  assert.equal(customColors("#ffffff", "", DARK).mixed, true);
  assert.equal(customColors("", "#ffffff", DARK).mixed, true);
  assert.equal(customColors("#ffffff", "#eeeeee", DARK).mixed, false);
  assert.equal(customColors("#000000", "", DARK).vars["--panel-text"], undefined);
});
