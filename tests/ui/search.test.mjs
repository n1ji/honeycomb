import { test } from "node:test";
import assert from "node:assert/strict";
import { bestFirst, matcher } from "../../src/search.ts";

test("every word has to be in the text, as often as it was typed", () => {
  assert.ok(matcher("my my my")("my my my juelz my my my"));
  assert.ok(!matcher("my my my")("my crib american rap"));
  assert.ok(!matcher("na na")("banana"[0] + "na"));
  assert.ok(matcher("juelz crib")("my crib juelz"), "any order");
  assert.ok(matcher("  love  ")("lovely day"), "parts of words and extra spaces");
  assert.ok(!matcher("love night")("love"));
});

test("the closest names come first and the rest keep their order", () => {
  const names = ["Weather", "Other", "Her Eyes", "Her", "For her", "Zed", "HER"];
  assert.deepEqual(bestFirst(names, "her", (n) => n), ["Her", "HER", "Her Eyes", "Weather", "Other", "For her", "Zed"]);
});
