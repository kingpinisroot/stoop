import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { check, ConsentNeeded, Consents, recipient } from "../src/consent.ts";
import { Custom } from "../src/custom.ts";
import { DeepSeek } from "../src/deepseek.ts";
import { Gemini } from "../src/gemini.ts";
import { run } from "../src/loop.ts";
import { daemon, reply } from "./fake.ts";

function file(t: TestContext) {
  const dir = mkdtempSync(join(tmpdir(), "stoop-consent-"));
  t.after(() => rmSync(dir, { recursive: true }));
  return { dir, path: join(dir, "stoop/consent.json") };
}

test("merkt sich ein Ja je Anbieter und Server, nur für dich lesbar", (t) => {
  const { dir, path } = file(t), consents = new Consents(path), to = { provider: "deepseek", host: "api.deepseek.com" };
  assert.ok(!consents.has(to));
  consents.grant(to);
  consents.grant(to);
  consents.grant({ provider: "custom", host: "llm.example.com" });
  assert.equal(statSync(path).mode & 0o777, 0o600);
  assert.deepEqual(readdirSync(join(dir, "stoop")), ["consent.json"]);
  assert.equal(JSON.parse(readFileSync(path, "utf8")).allowed.length, 2);
  const again = new Consents(path);
  assert.deepEqual([to, { ...to, host: "x.deepseek.com" }, { ...to, provider: "custom" }].map((one) => again.has(one)), [true, false, false]);
});

test("eine kaputte Datei zählt als nicht zugestimmt", (t) => {
  const { dir } = file(t), path = join(dir, "consent.json"), to = { provider: "a", host: "b" };
  for (const text of ["", "{", "[]", "null", '{"allowed":true}', '{"allowed":[null,1,{"provider":"a"},{"provider":"a","host":["b"]}]}']) {
    writeFileSync(path, text);
    assert.equal(new Consents(path).has(to), false, text);
  }
});

test("nur ein Modell auf diesem Rechner braucht keine Zustimmung", () => {
  const custom = (url: string) => recipient("custom", new Custom(url, "m", undefined))?.host;
  assert.deepEqual(["http://localhost:11434/v1", "http://127.0.0.1:8080/v1", "http://127.1.2.3/v1", "http://[::1]:1234/v1"].map(custom), [undefined, undefined, undefined, undefined]);
  // Names that only look local, and other computers in the same network, are strangers.
  assert.deepEqual(["https://localhost.example.com/v1", "https://127.0.0.1.example.com/v1", "http://192.168.1.5:11434/v1", "http://0.0.0.0:1/v1"].map(custom), ["localhost.example.com", "127.0.0.1.example.com", "192.168.1.5:11434", "0.0.0.0:1"]);
  assert.deepEqual([new DeepSeek("k").host, new Gemini("k").host], ["api.deepseek.com", "generativelanguage.googleapis.com"]);
});

test("ohne Zustimmung geht nichts los: keine Verbindung, keine Sitzung, kein Bild", async (t) => {
  const { path } = file(t), consents = new Consents(path), fake = await daemon(t), seen: string[] = [];
  const provider = { host: "api.example.com", next: async () => (seen.push("next"), reply("fertig")), preconnect: () => void seen.push("preconnect") };
  const start = (agrees?: () => boolean) => run({
    task: "x", daemon: fake.daemon, provider, signal: new AbortController().signal, report: () => {}, phase: (phase) => seen.push(phase),
    consent: (to) => check(consents, recipient("test", to), "So geht es.", agrees),
  });
  for (const agrees of [undefined, () => false]) await assert.rejects(start(agrees), (error) => error instanceof ConsentNeeded && /Nothing was sent.*So geht es\./.test(error.message));
  assert.deepEqual([seen, fake.calls], [[], []]);
  assert.equal((await start(() => true)).done, true);
  // From now on it does not ask again.
  assert.equal((await start(() => assert.fail("fragt noch einmal"))).done, true);
});
