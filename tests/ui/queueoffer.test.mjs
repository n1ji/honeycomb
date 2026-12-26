import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "rolldown";

const out = await build({
  input: fileURLToPath(new URL("../../src/ui/queueofferlib.ts", import.meta.url)),
  write: false,
  output: { format: "esm" },
});
const file = join(mkdtempSync(join(tmpdir(), "hc-queueoffer-")), "queueofferlib.mjs");
writeFileSync(file, out.output[0].code);
const {
  FOCUS_REFETCH_MS,
  canOfferRemoteQueue,
  formatOfferTime,
  formatQueueOfferMeta,
  queueRemaining,
  shouldRefetchOnFocus,
} = await import(pathToFileURL(file).href);

test("formats queue offer count and position", () => {
  assert.equal(formatQueueOfferMeta(12, 151), "12 more songs · 2:31 in");
  assert.equal(formatQueueOfferMeta(1, 45), "1 more song · 0:45 in");
  assert.equal(formatQueueOfferMeta(12, 0), "12 more songs");
  assert.equal(formatQueueOfferMeta(12, 0.4), "12 more songs");
  assert.equal(formatQueueOfferMeta(0, 151), "2:31 in");
  assert.equal(formatQueueOfferMeta(0, 0), "");
  assert.equal(formatOfferTime(3725), "1:02:05");
  assert.equal(formatOfferTime(-5), "0:00");
});

test("counts remaining songs after the current index", () => {
  assert.equal(queueRemaining(13, 0), 12);
  assert.equal(queueRemaining(13, 5), 7);
  assert.equal(queueRemaining(13, 12), 0);
  assert.equal(queueRemaining(0, 0), 0);
  assert.equal(queueRemaining(3, 5), 0);
});

test("focus refetch requires being away for at least 5 minutes", () => {
  assert.equal(FOCUS_REFETCH_MS, 5 * 60 * 1000);
  assert.equal(shouldRefetchOnFocus(null, 1_000_000), false);
  assert.equal(shouldRefetchOnFocus(1_000, 1_000 + FOCUS_REFETCH_MS - 1), false);
  assert.equal(shouldRefetchOnFocus(1_000, 1_000 + FOCUS_REFETCH_MS), true);
  assert.equal(shouldRefetchOnFocus(1_000, 1_000 + FOCUS_REFETCH_MS + 60_000), true);
});

test("only offers a remote queue once turned on, when servers exist and the local queue is empty", () => {
  assert.equal(canOfferRemoteQueue({ queueSync: undefined, serverCount: 1, queueLen: 0, playingTrackId: null }), false);
  assert.equal(canOfferRemoteQueue({ queueSync: "on", serverCount: 2, queueLen: 0, playingTrackId: null }), true);
  assert.equal(canOfferRemoteQueue({ queueSync: "off", serverCount: 1, queueLen: 0, playingTrackId: null }), false);
  assert.equal(canOfferRemoteQueue({ queueSync: "on", serverCount: 0, queueLen: 0, playingTrackId: null }), false);
  assert.equal(canOfferRemoteQueue({ queueSync: "on", serverCount: 1, queueLen: 3, playingTrackId: null }), false);
  assert.equal(canOfferRemoteQueue({ queueSync: "on", serverCount: 1, queueLen: 0, playingTrackId: 42 }), false);
});
