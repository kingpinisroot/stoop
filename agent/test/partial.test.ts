import assert from "node:assert/strict";
import { test } from "node:test";
import { Items } from "../src/partial.ts";

const ACTIONS = [{ action: "type", text: 'Er sagt: "]}" \\ {[', nested: [{ a: 1 }] }, { action: "key", keys: "Enter" }, {}];
const TEXT = JSON.stringify({ note: 'mit "actions": [{"falsch": 1}] im Text', other: [{ x: 1 }], actions: ACTIONS, after: [{ y: 2 }] });

test("findet jedes Element, sobald es fertig ist, egal wo das Stück endet", () => {
  for (const size of [1, 2, 3, 7, TEXT.length]) {
    const items = new Items("actions"), found: unknown[] = [];
    for (let at = 0; at < TEXT.length; at += size) {
      found.push(...items.push(TEXT.slice(at, at + size)));
      // Never more than what is really there up to this point.
      assert.ok(TEXT.slice(0, at + size).split('"action":').length - 1 >= found.filter((item: any) => item.action).length);
    }
    assert.deepEqual(found, ACTIONS, `Stücke zu ${size}`);
  }
});

test("liefert das erste Element, bevor das zweite begonnen hat", () => {
  const items = new Items("actions"), end = TEXT.indexOf(',{"action":"key"');
  assert.deepEqual(items.push(TEXT.slice(0, end - 1)), []);
  assert.deepEqual(items.push(TEXT.slice(end - 1, end)), [ACTIONS[0]]);
});

test("übergeht, was keine Liste von Objekten ist", () => {
  for (const text of ['{"actions": {"action": {"x": 1}}}', '{"actions": "click"}', '{"actions": [1, "a", null]}', '[{"actions": [{}]}]', "", '{"actions": [{"x": }, {"y": 1}]}']) {
    assert.deepEqual(new Items("actions").push(text), [], text);
  }
});
