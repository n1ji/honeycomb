import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "rolldown";

const out = await build({
  input: fileURLToPath(new URL("../../src/queuenotes.ts", import.meta.url)),
  write: false,
  output: { format: "esm" },
});
const file = join(mkdtempSync(join(tmpdir(), "hc-queuenotes-")), "queuenotes.mjs");
writeFileSync(file, out.output[0].code);
const { MAX_NOTE_LENGTH, QueueNoteStore, cleanNoteText, cleanQueueNotes, queueNoteTooltip } = await import(pathToFileURL(file).href);

test("cleanQueueNotes rejects non-plain objects and wrong value types", () => {
  class Box {
    constructor() {
      this[1] = "not plain";
    }
  }
  for (const bad of [null, undefined, "text", 123, true, ["a", "b"], new Map([[1, "a"]]), new Date(), new Box()]) {
    assert.equal(cleanQueueNotes(bad, [0, 1, 2]).size, 0, String(bad));
  }

  const nullProto = Object.assign(Object.create(null), { 1: "similar sound" });
  assert.deepEqual([...cleanQueueNotes(nullProto, [1])], [[1, "similar sound"]]);

  const mixed = { 1: "ok", 2: 42, 3: true, 4: null, 5: undefined, 6: { toString: () => "trick" }, 7: ["arr"] };
  assert.deepEqual([...cleanQueueNotes(mixed, [1, 2, 3, 4, 5, 6, 7])], [[1, "ok"]]);
});

test("cleanQueueNotes ignores foreign ids and non-canonical keys", () => {
  const raw = {
    1: "in list",
    99: "foreign id",
    "": "empty key",
    " 1 ": "padded key",
    "01": "leading zero",
    "1.0": "float key",
  };
  assert.deepEqual([...cleanQueueNotes(raw, [0, 1, 2])], [[1, "in list"]]);
  assert.equal(cleanQueueNotes({ 1: "in list" }, []).size, 0);
});

test("cleanQueueNotes strips control characters and line breaks, trims, cuts to 60 chars, and drops empties", () => {
  assert.equal(MAX_NOTE_LENGTH, 60);
  const long = "a".repeat(80);
  const cleaned = cleanQueueNotes(
    {
      1: "  similar sound\nsecond line\r\n\tthird\x00\x1b\x7f\u0085\u2028\u2029  ",
      2: long,
      3: "   \n\r\t\x00  ",
      4: "",
      5: `${"x".repeat(59)}   tail`,
      6: `${"y".repeat(59)}😀tail`,
    },
    [1, 2, 3, 4, 5, 6],
  );
  assert.equal(cleaned.get(1), "similar soundsecond linethird");
  assert.equal(cleaned.get(2), "a".repeat(60));
  assert.equal(cleaned.has(3), false);
  assert.equal(cleaned.has(4), false);
  assert.equal(cleaned.get(5), "x".repeat(59));
  assert.equal(cleaned.get(6), "y".repeat(59));
  assert.equal(cleanNoteText("<b>plain text</b>"), "<b>plain text</b>");
});

test("queueNoteTooltip names the plugin when known and falls back otherwise", () => {
  assert.equal(
    queueNoteTooltip({ text: "similar sound", source: "Endless queue" }),
    "Why Endless queue picked this, compared with the songs before it at the time",
  );
  assert.equal(
    queueNoteTooltip({ text: "similar sound" }),
    "Why this song was picked, compared with the songs before it at the time",
  );
});

test("QueueNoteStore drops notes once songs leave the queue and clears manual additions", () => {
  const notes = new QueueNoteStore();
  assert.equal(notes.set(new Map([[10, "similar sound"], [20, "+4 BPM"]]), "Endless queue"), true);
  assert.deepEqual(notes.get(10), { text: "similar sound", source: "Endless queue" });

  // Freshly added notes survive one intermediate in-flight queue update (e.g. remove before enqueue).
  notes.reconcile([1]);
  assert.equal(notes.get(10)?.text, "similar sound");

  // Once the tracks land in the queue, removing one drops its note immediately.
  notes.reconcile([1, 10, 20]);
  assert.equal(notes.size, 2);
  notes.reconcile([1, 20]);
  assert.equal(notes.get(10), undefined);
  assert.equal(notes.get(20)?.text, "+4 BPM");

  // Manual enqueue clears only that track's note; manual play clears all notes.
  assert.equal(notes.set(new Map([[30, "same genre"]]), "Endless queue"), true);
  notes.reconcile([1, 20, 30]);
  assert.equal(notes.clear([20]), true);
  assert.equal(notes.get(20), undefined);
  assert.equal(notes.get(30)?.text, "same genre");
  assert.equal(notes.clear(), true);
  assert.equal(notes.size, 0);
});
