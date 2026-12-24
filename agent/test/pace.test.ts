import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { promisify } from "node:util";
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

test("zwei Programme im selben Augenblick bekommen zusammen nicht mehr als erlaubt", async (t) => {
  const path = file(t), code = `
    import { Pace } from ${JSON.stringify(new URL("../src/pace.ts", import.meta.url).href)};
    const pace = new Pace(${JSON.stringify(path)}, 15);
    while (Date.now() < Number(process.argv[1]));
    let granted = 0;
    for (let i = 0; i < 40; i++) granted += Number(pace.take() === 0);
    console.log(granted);`;
  const begin = String(Date.now() + 700);
  const programs = await Promise.all([1, 2].map(() => promisify(execFile)(process.execPath, ["--input-type=module", "-e", code, begin])));
  const granted = programs.map(({ stdout }) => Number(stdout));
  assert.ok(granted[0] + granted[1] <= 15 && granted[0] + granted[1] >= 13, granted.join(" + "));
});

test("räumt die Datei auf, ohne die letzte Minute zu vergessen", (t) => {
  const path = file(t), now = 90_000_000;
  new Pace(path, 1).take(now);
  writeFileSync(path, `${Array.from({ length: 2000 }, (_, i) => `${i} alt`).join("\n")}\n${now} neu\n`);
  assert.equal(new Pace(path, 1).take(now + 1000), 60);
  assert.equal(readFileSync(path, "utf8"), `${now} neu\n`);
});
