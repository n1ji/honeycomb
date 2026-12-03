// Test for the sound analysis plugin. Run with: npm run test:plugins

import assert from "node:assert/strict";
import { test } from "node:test";
import { activate, deactivate } from "../../plugins/analysis/main.js";

test("starts with the plugin, waits for library changes to settle, and stops with it", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const calls = [];
  let changed;
  await activate({
    analysis: { start: async () => void calls.push("start"), stop: async () => void calls.push("stop"), onProgress() {} },
    library: { onChange: (fn) => (changed = fn) },
    ui: { addSettingsSection() {} },
  });
  changed();
  t.mock.timers.tick(9000);
  changed();
  t.mock.timers.tick(9000);
  assert.deepEqual(calls, ["start"]);
  t.mock.timers.tick(1000);
  assert.deepEqual(calls, ["start", "start"]);
  changed();
  await deactivate();
  t.mock.timers.tick(20_000);
  assert.deepEqual(calls, ["start", "start", "stop"]);
});
