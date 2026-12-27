import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { PassThrough } from "node:stream";
import { test, type TestContext } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { Consents } from "../src/consent.ts";
import { KILLED } from "../src/daemon.ts";
import { serve } from "../src/jobs.ts";
import type { Provider } from "../src/provider.ts";
import { Providers } from "../src/providers.ts";
import { daemon, fail, reply, type Handler } from "./fake.ts";

type Event = { type: string; result?: string; text?: string; phase?: string };

/** A worker with everything around it. `answers` stands for the model, once per request. */
async function worker(t: TestContext, next: Provider["next"], handlers: Record<string, Handler> = {}, once = false, host?: string, yes = false) {
  const fake = await daemon(t, handlers), input = new PassThrough(), stop = new AbortController();
  const events: Event[] = [], logs: object[][] = [], profiles: (boolean | undefined)[] = [];
  const dir = mkdtempSync(join(tmpdir(), "stoop-consent-")), consents = new Consents(join(dir, "consent.json"));
  t.after(() => rmSync(dir, { recursive: true }));
  let opened = 0, closed = 0;
  const code = serve({
    input, signal: stop.signal, consents, yes, send: (event) => events.push(event as Event),
    prepare: (turbo) => {
      const log: object[] = [];
      logs.push(log);
      profiles.push(turbo);
      return { choice: "test", provider: { next, host }, write: (entry) => log.push(entry) };
    },
    open: async () => {
      const daemon = await fake.connect();
      opened++;
      return { daemon, close: () => (closed++, daemon.close()) };
    },
  }, once);
  const until = async (reached: () => boolean) => {
    for (let i = 0; i < 400 && !reached(); i++) await sleep(5);
    assert.ok(reached(), `${JSON.stringify(events)}`);
  };
  const ends = () => events.filter(({ type }) => type === "end");
  return {
    fake, input, stop, consents, events, logs, profiles, code, until, ends, count: () => [opened, closed],
    say: (word: string) => input.write(`${word}\n`), give: (job: object) => input.write(`${JSON.stringify(job)}\n`),
  };
}

const text = (turns: Parameters<Provider["next"]>[0]["turns"]) => (turns[0] as { text: string }).text;
const click = ["click", { target: "Knopf", x: 10, y: 20, critical: false }] as [string, object];

test("erledigt mehrere Aufgaben nacheinander, jede mit eigener Verbindung, eigenem Protokoll und leerem Gedächtnis", async (t) => {
  const seen: number[] = [];
  const w = await worker(t, async ({ turns }) => (seen.push(turns.length), turns.length === 1 ? reply(text(turns), click) : reply(`fertig ${text(turns).at(-1)}`)));
  w.give({ task: "Aufgabe 1", turbo: true });
  await w.until(() => w.ends().length === 1);
  w.give({ task: "Aufgabe 2", turbo: false, access: "full", previous: { task: "Aufgabe 1", outcome: "ok" } });
  w.give({ task: "Aufgabe 3" });
  await w.until(() => w.ends().length === 3);
  assert.deepEqual(w.ends().map(({ result, text }) => [result, text]), [["done", "fertig 1"], ["done", "fertig 2"], ["done", "fertig 3"]]);
  assert.deepEqual([seen, w.profiles], [[1, 3, 1, 3, 1, 3], [true, false, undefined]]);
  assert.deepEqual(w.logs.map((log) => [log.length, (log[0] as { task: string }).task]), [[4, "Aufgabe 1"], [4, "Aufgabe 2"], [4, "Aufgabe 3"]]);
  w.input.end();
  assert.equal(await w.code, 0);
  assert.deepEqual(w.count(), [3, 3]);
});

test("meldet das Ergebnis vor dem Schließen und beginnt die nächste Aufgabe erst danach", async (t) => {
  let release = () => {};
  const w = await worker(t, async () => reply("fertig"), { "session.stop": () => new Promise((done) => (release = () => done({}))) });
  w.give({ task: "a" });
  await w.until(() => w.ends().length === 1 && w.fake.calls.at(-1)!.method === "session.stop");
  w.give({ task: "b" });
  await sleep(40);
  assert.deepEqual([w.count(), w.logs.length], [[1, 0], 1]);
  release();
  await w.until(() => w.ends().length === 2);
  assert.deepEqual(w.count(), [2, 1]);
  // The end of the input waits for the last session too, otherwise a daemon of its own would end in the middle.
  w.input.end();
  assert.equal(await Promise.race([w.code, sleep(40, "offen")]), "offen");
  release();
  assert.equal(await w.code, 0);
});

test("ein Abbruch trifft die laufende Aufgabe, die nächste beginnt frisch", async (t) => {
  let asked = 0;
  const hang: Provider["next"] = (_, signal) => new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason)));
  const w = await worker(t, (...args) => (++asked === 1 ? hang(...args) : Promise.resolve(reply("fertig"))));
  w.say("cancel"); // Nothing runs, so it means nothing.
  w.give({ task: "a" });
  await w.until(() => asked === 1);
  w.say("pause");
  w.say("cancel");
  await w.until(() => w.ends().length === 1);
  w.say("cancel"); // Crossed the event `end` on its way.
  w.give({ task: "b" });
  await w.until(() => w.ends().length === 2);
  assert.deepEqual(w.ends().map(({ result }) => result), ["cancelled", "done"]);
  assert.ok(!w.events.some(({ phase }) => phase === "paused"));
  // What is still waiting for its turn never reaches the desktop.
  const starts = () => w.fake.calls.filter(({ method }) => method === "session.start").length;
  asked = 0;
  w.give({ task: "c" });
  w.give({ task: "d" });
  await w.until(() => asked === 1);
  w.input.end();
  await w.code;
  assert.deepEqual([w.ends().slice(2).map(({ result }) => result), starts()], [["cancelled", "cancelled"], 3]);
});

test("ein Fehler, ein Not-Aus oder eine unlesbare Aufgabe hält die nächste nicht auf", async (t) => {
  let starts = 0;
  const w = await worker(t, () => (starts === 1 ? Promise.reject(new Error("weg")) : Promise.resolve(reply("fertig"))), { "session.start": () => (++starts === 2 ? fail(KILLED, "locked") : {}) });
  for (const line of ['{"task":"a"}', '{"task":"b"}', "{", '{"task":" "}']) {
    const before = w.ends().length;
    w.say(line);
    await w.until(() => w.ends().length > before);
  }
  w.give({ task: "c" });
  await w.until(() => w.ends().length === 5);
  assert.deepEqual(w.ends().map(({ result }) => result), ["error", "killed", "error", "error", "done"]);
  assert.deepEqual([w.ends()[0].text, w.ends()[1].text, w.ends()[3].text], ["weg", "locked", "The task is empty."]);
});

test("mit once zählt nur die erste Aufgabe", async (t) => {
  const w = await worker(t, async () => reply("fertig"), {}, true);
  w.give({ task: "a" });
  w.give({ task: "b" });
  assert.equal(await w.code, 0);
  assert.deepEqual([w.ends().length, w.count()], [1, [1, 1]]);
  for (const [line, why] of [["", /No task on stdin/], ["{", /JSON/], ['{"task":""}', /empty/]] as const) {
    const bad = await worker(t, async () => reply(""), {}, true);
    bad.input.end(line && `${line}\n`);
    await assert.rejects(bad.code, why);
    assert.deepEqual(bad.events, []);
  }
});

test("fragt vor dem ersten Bild, wer es bekommen darf, und merkt sich nur ein Ja für genau diesen Anbieter", async (t) => {
  let asked = 0;
  const w = await worker(t, async () => (asked++, reply("fertig")), {}, false, "api.example.com");
  const told = () => w.events.filter(({ type }) => type === "consent" || type === "end");
  w.give({ task: "a" });
  await w.until(() => w.ends().length === 1);
  assert.deepEqual(told()[0], { type: "consent", provider: "test", host: "api.example.com" });
  assert.match(w.ends()[0].text!, /Nothing was sent.*api\.example\.com/);
  // A yes for somebody else is none, and neither is a mere "true".
  for (const consent of [{ provider: "test", host: "evil.example.com" }, { provider: "anderer", host: "api.example.com" }, true, "ja", {}]) {
    const before = w.ends().length;
    w.give({ task: "a", consent });
    await w.until(() => w.ends().length > before);
  }
  assert.deepEqual([asked, w.fake.calls, w.events.some(({ type }) => type === "phase")], [0, [], false]);
  w.give({ task: "a", consent: { provider: "test", host: "api.example.com" } });
  w.give({ task: "b" });
  await w.until(() => w.ends().length === 8);
  assert.deepEqual([w.ends().slice(6).map(({ result }) => result), asked], [["done", "done"], 2]);
  assert.ok(w.consents.has({ provider: "test", host: "api.example.com" }));
});

test("ohne Rückfrage geht es mit --yes und mit einem Modell auf diesem Rechner", async (t) => {
  for (const [host, yes] of [["api.example.com", true], [undefined, false]] as const) {
    const w = await worker(t, async () => reply("fertig"), {}, true, host, yes);
    w.give({ task: "a" });
    assert.deepEqual([await w.code, w.events.filter(({ type }) => type === "consent")], [0, []]);
  }
});

test("ein Sofortbefehl kommt ohne Anbieter aus, alles andere meldet weiter den fehlenden Schlüssel", async (t) => {
  const fake = await daemon(t, { "session.start": () => ({ width: 1600, height: 900 }), "safety.confirm": () => ({ allowed: false, changed: false }) }), input = new PassThrough();
  const events: Event[] = [], logs: object[][] = [], asked: [boolean | undefined, boolean | undefined][] = [];
  const code = serve({
    input, signal: new AbortController().signal, send: (event) => events.push(event as Event),
    consents: { has: () => assert.fail("fragt nach Zustimmung"), grant: () => assert.fail("merkt sich eine Zustimmung") } as unknown as Consents,
    prepare: (turbo, is_instant) => {
      asked.push([turbo, is_instant]);
      if (!is_instant) throw new Error("DEEPSEEK_API_KEY is missing.");
      const log: object[] = [];
      logs.push(log);
      return { choice: "instant", write: (entry) => log.push(entry) };
    },
    open: async () => {
      const daemon = await fake.connect();
      return { daemon, close: () => daemon.close() };
    },
  });
  for (const job of [{ task: "scroll down" }, { task: "Öffne den Rechner", turbo: true }, { task: "press delete" }, { task: "press delete", access: "full" }]) input.write(`${JSON.stringify(job)}\n`);
  const ends = () => events.filter(({ type }) => type === "end");
  for (let i = 0; i < 400 && ends().length < 4; i++) await sleep(5);
  input.end();
  await code;
  assert.deepEqual(ends().map(({ result, text }) => [result, text]), [
    ["done", "Scrolled down."], ["error", "DEEPSEEK_API_KEY is missing."], ["stopped", "Not done, because you declined."], ["done", "Pressed Delete."],
  ]);
  assert.deepEqual(asked, [[undefined, true], [true, false], [undefined, true], [undefined, true]]);
  assert.deepEqual(fake.inputs(), ["input.pointer", "input.key"]);
  assert.deepEqual(logs.map((log) => [log.length, (log[0] as { provider: string }).provider]), [[3, "instant"], [3, "instant"], [3, "instant"]]);
});

test("behält die Anbieter, bis sich die Schlüssel ändern", (t) => {
  const dir = mkdtempSync(join(tmpdir(), "stoop-env-")), file = join(dir, ".env"), old = { ...process.env };
  t.after(() => (rmSync(dir, { recursive: true }), process.env = old));
  for (const name of ["DEEPSEEK_API_KEY", "STOOP_PROVIDER", "STOOP_PROFILE"]) delete process.env[name];
  process.env.GEMINI_API_KEY = "aus der Umgebung";
  const providers = new Providers(file);
  assert.throws(() => providers.get(""), /DEEPSEEK_API_KEY is missing/);
  writeFileSync(file, "DEEPSEEK_API_KEY=eins\nGEMINI_API_KEY=aus der Datei\n");
  const plain = providers.get(""), turbo = providers.get("turbo");
  assert.deepEqual([plain.choice, turbo.choice, process.env.GEMINI_API_KEY], ["deepseek", "gemini", "aus der Umgebung"]);
  assert.ok(providers.get("") === plain && providers.get("turbo") === turbo);
  let closed = 0;
  plain.provider.close = turbo.provider.close = () => void closed++;
  writeFileSync(file, "STOOP_PROVIDER=gemini\n");
  assert.deepEqual([providers.get("").choice, closed, process.env.DEEPSEEK_API_KEY], ["gemini", 2, undefined]);
});

test("als Programm: --worker bleibt bis zum Ende der Eingabe, --json erledigt eine Aufgabe", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "stoop-main-"));
  mkdirSync(join(dir, "stoopd"));
  let connections = 0;
  // A locked daemon ends every task before the first request to a model.
  const server = createServer((socket) => {
    connections++;
    createInterface({ input: socket }).on("line", (line) => socket.write(`${JSON.stringify({ jsonrpc: "2.0", id: JSON.parse(line).id, error: { code: KILLED, message: "locked" } })}\n`));
  }).listen(join(dir, "stoopd/daemon.sock"));
  await once(server, "listening");
  t.after(() => (server.close(), rmSync(dir, { recursive: true })));
  const { DEEPSEEK_API_KEY, STOOP_PROFILE, STOOP_PROVIDER, ...env } = process.env;
  const begin = (mode: string) => {
    // With a proxy nothing connects ahead of time, so the test needs no network.
    const child = spawn(process.execPath, [join(import.meta.dirname, "../src/main.ts"), mode], {
      env: { ...env, XDG_RUNTIME_DIR: dir, XDG_CONFIG_HOME: dir, XDG_STATE_HOME: dir, NODE_USE_ENV_PROXY: "1" }, stdio: "pipe",
    });
    let errors = "";
    child.stderr.on("data", (data) => (errors += data));
    const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
    const next = async () => JSON.parse((await lines.next()).value!);
    return { child, exit: once(child, "exit"), errors: () => errors, next, ask: () => (child.stdin.write('{"task":"a"}\n'), next()) };
  };
  const worker = begin("--worker");
  assert.match((await worker.ask()).text, /DEEPSEEK_API_KEY is missing/);
  mkdirSync(join(dir, "stoop"), { recursive: true });
  writeFileSync(join(dir, "stoop/.env"), "DEEPSEEK_API_KEY=x\n");
  // Without a yes nothing is sent, not even a request for a session.
  const refused = begin("--worker");
  assert.deepEqual(await refused.ask(), { type: "consent", provider: "deepseek", host: "api.deepseek.com" });
  refused.child.stdin.end();
  await refused.exit;
  new Consents(join(dir, "stoop/consent.json")).grant({ provider: "deepseek", host: "api.deepseek.com" });
  const before = connections;
  for (const count of [1, 2]) {
    assert.deepEqual(await worker.ask(), { type: "phase", phase: "looking" });
    assert.deepEqual(await worker.next(), { type: "end", result: "killed", text: "locked" });
    assert.equal(connections, before + count);
  }
  worker.child.stdin.end();
  assert.deepEqual([(await worker.exit)[0], worker.errors()], [1, ""]);

  const single = begin("--json");
  await single.ask();
  assert.equal((await single.next()).result, "killed");
  assert.equal((await single.exit)[0], 1);
  const none = begin("--json");
  none.child.stdin.end();
  assert.deepEqual([(await none.exit)[0], none.errors()], [1, "No task on stdin.\n"]);
});
