import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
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
  // A declined request does not count. As soon as the oldest falls out of the window, exactly one goes through.
  assert.equal(pace.take(start + 61_000), 0);
  assert.equal(pace.take(start + 61_001), 9.999);
  assert.equal(statSync(path).mode & 0o777, 0o600);
});

test("nennt die Wartezeit, ohne einen Platz zu belegen", (t) => {
  const path = file(t), pace = new Pace(path, 2), start = 1_000_000;
  assert.equal(pace.wait(start), 0);
  assert.ok(!existsSync(path));
  assert.deepEqual([pace.take(start), pace.wait(start + 1000), pace.wait(start + 1000), pace.take(start + 1000)], [0, 0, 0, 0]);
  const before = readFileSync(path, "utf8");
  assert.deepEqual([pace.wait(start + 21_000), pace.wait(start + 60_999), pace.wait(start + 61_000)], [40, 0.001, 0]);
  assert.equal(readFileSync(path, "utf8"), before);
  assert.equal(new Pace(path, 0).wait(start + 2000), 0);
  // It never waits for the lock of another program.
  mkdirSync(`${path}.lock`);
  assert.equal(pace.wait(start + 21_000), 40);
});

test("zählt über mehrere Läufe hinweg", (t) => {
  const path = file(t);
  assert.equal(new Pace(path, 1).take(5_000_000), 0);
  assert.equal(new Pace(path, 1).take(5_001_000), 60);
  // Whoever lowers the limit waits until one is free again.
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

test("die Sperre eines beendeten Programms hält nur kurz auf", (t) => {
  const path = file(t), pace = new Pace(path, 1);
  mkdirSync(`${path}.lock`, { recursive: true });
  utimesSync(`${path}.lock`, new Date(), new Date(Date.now() - 1900));
  const start = performance.now();
  assert.equal(pace.take(), 0);
  assert.ok(performance.now() - start < 1000 && !existsSync(`${path}.lock`));
});

test("drei Programme im selben Augenblick bekommen zusammen genau so viele wie erlaubt", async (t) => {
  const path = file(t), code = `
    import { Pace } from ${JSON.stringify(new URL("../src/pace.ts", import.meta.url).href)};
    const pace = new Pace(${JSON.stringify(path)}, 15);
    while (Date.now() < Number(process.argv[1]));
    let granted = 0;
    for (let i = 0; i < 40; i++) granted += Number(pace.take() === 0);
    console.log(granted);`;
  mkdirSync(dirname(path));
  writeFileSync(path, Array.from({ length: 2000 }, (_, i) => `${i}\n`).join(""));
  const begin = String(Date.now() + 700);
  const programs = await Promise.all([1, 2, 3].map(() => promisify(execFile)(process.execPath, ["--input-type=module", "-e", code, begin])));
  const granted = programs.map(({ stdout }) => Number(stdout));
  assert.equal(granted.reduce((sum, count) => sum + count), 15, granted.join(" + "));
  assert.equal(readFileSync(path, "utf8").trim().split("\n").length, 15);
  assert.ok(!existsSync(`${path}.lock`));
});
