import assert from "node:assert/strict";
import { test } from "node:test";

import { count } from "../dist/words.js";
import { count as fromSource } from "../src/words.ts";

test("counts each word, compiled and from the TypeScript source", () => {
  const expected = new Map([["a", 2], ["box", 2], ["in", 1]]);
  assert.deepEqual(count("a box in a box"), expected);
  assert.deepEqual(fromSource("a box in a box"), expected);
});
