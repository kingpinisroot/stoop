import assert from "node:assert/strict";
import { mkdtempSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { Pace } from "../src/pace.ts";

function file(t: TestContext) {
  const dir = mkdtempSync(join(tmpdir(), "stoop-pace-"));
  t.after(() => rmSync(dir, { recursive: true }));
  return join(dir, "neu/requests.json");
}

test("lässt so viele Anfragen durch wie erlaubt und nennt dann die Wartezeit", (t) => {
  const path = file(t), pace = new Pace(path, 3), start = 1_000_000;
  assert.deepEqual([0, 10_000, 20_000].map((ms) => pace.take(start + ms)), [0, 0, 0]);
  assert.equal(pace.take(start + 21_000), 40);
  // Eine abgelehnte zählt nicht mit. Sobald die älteste aus dem Fenster fällt, geht genau eine.
  assert.equal(pace.take(start + 61_000), 0);
  assert.equal(pace.take(start + 61_001), 9.999);
  assert.equal(statSync(path).mode & 0o777, 0o600);
});

test("zählt über mehrere Läufe hinweg", (t) => {
  const path = file(t);
  assert.equal(new Pace(path, 1).take(5_000_000), 0);
  assert.equal(new Pace(path, 1).take(5_001_000), 60);
  // Wer das Limit senkt, wartet, bis wieder eine frei ist.
  assert.equal(new Pace(path, 2).take(5_002_000), 0);
  assert.equal(new Pace(path, 1).take(5_003_000), 60);
});

test("kaputte Dateien, eine verstellte Uhr und kein Limit halten nichts auf", (t) => {
  const path = file(t);
  assert.equal(new Pace(path, 1).take(9_000_000), 0);
  assert.equal(new Pace(path, 1).take(1_000_000), 0);
  for (const content of ["{", "null", '["x", null]']) {
    writeFileSync(path, content);
    assert.equal(new Pace(path, 1).take(), 0);
  }
  for (let i = 0; i < 50; i++) assert.equal(new Pace(path, 0).take(), 0);
});
