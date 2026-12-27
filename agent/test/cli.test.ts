import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test, type TestContext } from "node:test";
import { HELP, parse, Usage, version } from "../src/cli.ts";
import { KILLED } from "../src/daemon.ts";

const ROOT = join(import.meta.dirname, "../..");
const refused = (argv: string[], why: RegExp) => assert.throws(() => parse(argv), (error) => error instanceof Usage && why.test(error.message), argv.join(" "));

test("trennt Optionen, Befehle und Aufgabe", () => {
  const run = (...argv: string[]) => { const { name, task } = parse(argv); return [name, task]; };
  assert.deepEqual(run("Öffne", "den", "Rechner"), ["run", "Öffne den Rechner"]);
  // One word of its own is a command, in quotes it is a task.
  assert.deepEqual([run("kill"), run("kill the terminal")], [["kill", ""], ["run", "kill the terminal"]]);
  assert.deepEqual([run("--demo"), run("demo")], [["demo", ""], ["demo", ""]]);
  assert.deepEqual([run("--", "--demo"), run("--", "status"), run("--turbo", "--", "-x", "--help")], [["run", "--demo"], ["run", "status"], ["run", "-x --help"]]);
  assert.deepEqual([run("-V"), run("--version"), run("-h"), run("Aufgabe", "--help")].map(([name]) => name), ["version", "version", "help", "help"]);
  assert.deepEqual([run("Stelle", "auf", "-5", "Grad"), run("- Punkt eins")], [["run", "Stelle auf -5 Grad"], ["run", "- Punkt eins"]]);
});

test("liest die Optionen einer Aufgabe, an jeder Stelle und mit Gleichheitszeichen", () => {
  assert.deepEqual(parse(["--provider", "gemini", "x", "--access=full", "--yes"]), { name: "run", json: false, task: "x", turbo: false, provider: "gemini", access: "full", window: false, yes: true });
  assert.deepEqual([parse(["--monitor", "2", "x"]).monitor, parse(["x", "--monitor=all"]).monitor, parse(["x"]).monitor, parse(["--window", "x"]).window], [2, "all", undefined, true]);
  assert.deepEqual([parse(["x"]).access, parse(["x"]).yes, parse(["--turbo", "x"]).turbo], ["safe", false, true]);
});

test("weist zurück, was nicht eindeutig ist", () => {
  refused([], /Tell stoop what to do/);
  refused(["--", " "], /Tell stoop what to do/);
  refused(["--tubro", "x"], /Unknown option --tubro.*--help/s);
  refused(["--provider"], /needs one of: deepseek, gemini, custom/);
  refused(["--provider", "openai", "x"], /needs one of/);
  refused(["--access=root", "x"], /safe, full/);
  refused(["--yes=1", "x"], /Unknown option/);
  for (const wrong of ["0", "-1", "1.5", "both", ""]) refused([`--monitor=${wrong}`, "x"], /number from 1, or all/);
  refused(["x", "--monitor"], /number from 1, or all/);
  refused(["--monitor", "1", "--window", "x"], /either/);
  refused(["--window=Files", "x"], /Unknown option/);
  refused(["--turbo", "--provider", "deepseek", "x"], /either/);
  refused(["x", "--json"], /first and alone/);
  refused(["status", "bar"], /in quotes: stoop "status bar"/);
  refused(["status", "--turbo"], /does not know --turbo/);
  refused(["unlock", "--yes"], /does not know --yes/);
  assert.equal(parse(["kill", "--yes", "--json"]).name, "kill");
  assert.deepEqual(["doctor", "status", "providers"].map((name) => parse([name, "--json"]).json), [true, true, true]);
});

/** The real program with nothing but a folder of its own. */
function program(t: TestContext) {
  const dir = mkdtempSync(join(tmpdir(), "stoop-cli-"));
  t.after(() => rmSync(dir, { recursive: true }));
  const env = { PATH: process.env.PATH, HOME: dir, XDG_RUNTIME_DIR: dir, XDG_CONFIG_HOME: dir, XDG_STATE_HOME: dir, XDG_DATA_HOME: dir };
  const feed = (input: string, more: NodeJS.ProcessEnv, ...argv: string[]) => new Promise<{ code: number; out: string; err: string }>((resolve) => {
    const child = execFile(process.execPath, [join(ROOT, "agent/src/main.ts"), ...argv], { env: { ...env, ...more }, timeout: 20_000 }, (error, out, err) => resolve({ code: error ? Number(error.code ?? 1) : 0, out, err }));
    // For --json the end of the input would mean "cancel".
    if (input) child.stdin!.write(input);
    else child.stdin!.end();
  });
  return { dir, env, feed, start: (...argv: string[]) => feed("", {}, ...argv) };
}

/** A made-up daemon where the program looks for it, so that the real one never starts. */
async function stoopd(t: TestContext, dir: string, answers: Record<string, object> = {}) {
  const calls: string[] = [];
  mkdirSync(join(dir, "stoopd"));
  const server = createServer((socket) => {
    createInterface({ input: socket }).on("line", (line) => {
      const { id, method } = JSON.parse(line);
      calls.push(method);
      const answer = answers[method] ?? (method === "daemon.hello" ? { state: "idle", killed_by: null } : method === "session.start" ? { width: 1600, height: 900 } : {});
      socket.write(`${JSON.stringify({ jsonrpc: "2.0", id, ...("code" in answer ? { error: answer } : { result: answer }) })}\n`);
    });
  });
  await new Promise<void>((resolve) => server.listen(join(dir, "stoopd/daemon.sock"), resolve));
  t.after(() => server.close());
  return calls;
}

const entries = (dir: string) => readdirSync(join(dir, "stoop")).filter((name) => name.startsWith("agent-")).sort()
  .map((name) => readFileSync(join(dir, "stoop", name), "utf8").trim().split("\n").map((line) => JSON.parse(line)));

test("als Programm: Hilfe, Version und Vorführung brauchen nichts und schreiben nichts", async (t) => {
  const { dir, start } = program(t);
  const [help, short, about, demo, wrong, nothing] = await Promise.all([start("--help"), start("-h"), start("--version"), start("--demo"), start("--nope"), start()]);
  assert.deepEqual([help, short], [{ code: 0, out: `${HELP}\n`, err: "" }, help]);
  assert.deepEqual(about, { code: 0, out: `stoop ${JSON.parse(readFileSync(join(ROOT, "package.json"), "utf8")).version}\n`, err: "" });
  assert.equal(about.out, `stoop ${version()}\n`);
  assert.deepEqual([demo.code, demo.err], [0, ""]);
  assert.deepEqual([wrong.code, wrong.out, nothing.code], [1, "", 1]);
  assert.deepEqual(readdirSync(dir), []);
});

test("als Programm: Zustand, Anbieter und Not-Aus ohne Daemon", async (t) => {
  const { dir, start } = program(t);
  const [status, json, unlock, providers, doctor] = await Promise.all([start("status"), start("status", "--json"), start("unlock"), start("providers", "--json"), start("doctor", "--json")]);
  assert.match(status.out, /^not running/);
  assert.deepEqual([status.code, json.code, JSON.parse(json.out)], [1, 1, { state: "not running", killed_by: null, version: null }]);
  assert.deepEqual([unlock.code, unlock.out], [0, "stoopd is not running, so there is no lock.\n"]);
  assert.deepEqual(JSON.parse(providers.out).providers.map((found: { name: string; active: boolean }) => [found.name, found.active]), [["deepseek", true], ["gemini", false], ["custom", false]]);
  const { ready, checks } = JSON.parse(doctor.out);
  assert.deepEqual([ready, doctor.code], [false, 1]);
  assert.deepEqual(checks.find(({ name }: { name: string }) => name === "Node.js").result, "ok");
  assert.ok(!existsSync(join(dir, "stoop")));
});

test("eine Aufgabe ohne Terminal und ohne --yes schickt nichts los", async (t) => {
  const { start } = program(t);
  // Without a key it ends even earlier, before a daemon starts.
  const { code, err } = await start("--provider", "gemini", "x");
  assert.equal(code, 1);
  assert.match(err, /GEMINI_API_KEY is missing/);
});

test("Sofortbefehle laufen ohne jeden Schlüssel: direkt, mit --json und mit --worker", async (t) => {
  const { dir, env, start, feed } = program(t), calls = await stoopd(t, dir);
  const ran = ["session.start", "input.pointer", "session.stop"];
  const plain = await start("scroll down");
  assert.deepEqual([plain.code, plain.err, calls.splice(0)], [0, "", ["daemon.hello", ...ran]]);
  assert.match(plain.out, /This needs no model\..*Scroll down 5x.*\nDone: Scrolled down\.\nLog: /s);
  assert.equal((await start("--provider", "gemini", "--access", "full", "scroll down")).code, 0);
  assert.deepEqual(calls.splice(0), ["daemon.hello", ...ran]);

  const events = (out: string) => out.trim().split("\n").map((line) => JSON.parse(line)).filter(({ type }) => type !== "step" && type !== "phase");
  const json = await feed('{"task":"Scroll runter","turbo":true}\n', {}, "--json");
  assert.deepEqual([json.code, json.err, events(json.out), calls.splice(0)], [0, "", [{ type: "end", result: "done", text: "Nach unten gescrollt." }], ran]);

  const worker = await new Promise<{ out: string; err: string }>((resolve) => {
    const child = execFile(process.execPath, [join(ROOT, "agent/src/main.ts"), "--worker"], { env, timeout: 20_000 }, (_, out, err) => resolve({ out, err }));
    const tasks = ["neuer Tab", "Öffne den Rechner", "scroll up"], next = () => (tasks.length ? child.stdin!.write(`${JSON.stringify({ task: tasks.shift() })}\n`) : child.stdin!.end());
    createInterface({ input: child.stdout! }).on("line", (line) => { if (JSON.parse(line).type === "end") next(); });
    next();
  });
  assert.equal(worker.err, "");
  const [tab, open, up] = events(worker.out);
  assert.deepEqual([tab, up], [{ type: "end", result: "done", text: "Neuer Tab." }, { type: "end", result: "done", text: "Scrolled up." }]);
  assert.deepEqual([open.result, /^DEEPSEEK_API_KEY is missing\. Add it to .*\.env\.$/.test(open.text)], ["error", true]);
  assert.deepEqual(calls, ["session.start", "input.key", "session.stop", ...ran]);

  const logs = entries(dir);
  assert.deepEqual(logs.map((log) => [log[0].provider, log.length, log.at(-1).done]), Array(5).fill(["instant", 3, true]));
  assert.ok(!existsSync(join(dir, "stoop/consent.json")));
});

test("ein Sofortbefehl fragt den Anbieter auch dann nicht, wenn einer eingerichtet ist", async (t) => {
  const { dir, feed } = program(t), calls = await stoopd(t, dir);
  let connections = 0;
  const server = createServer((socket) => (connections++, socket.destroy())).listen(0, "127.0.0.1");
  await new Promise((resolve) => server.once("listening", resolve));
  t.after(() => server.close());
  const env = { STOOP_PROVIDER: "custom", STOOP_CUSTOM_URL: `http://127.0.0.1:${(server.address() as { port: number }).port}/v1`, STOOP_CUSTOM_MODEL: "x" };
  assert.equal((await feed("", env, "scroll down")).code, 0);
  assert.equal(connections, 0);
  // The same setup does connect as soon as the model is needed.
  assert.notEqual((await feed("", env, "Öffne den Rechner")).code, 0);
  assert.ok(connections > 0 && calls.includes("capture.screenshot"));
});

test("ohne Schlüssel bleiben Rückfrage, Schutz und Not-Aus in Kraft", async (t) => {
  const declined = program(t), blocked = program(t), killed = program(t);
  const asked = await stoopd(t, declined.dir, { "safety.confirm": { allowed: false, changed: false } });
  const no = await declined.start("press delete");
  assert.deepEqual([no.code, asked], [1, ["daemon.hello", "session.start", "safety.confirm", "session.stop"]]);
  assert.match(no.out, /Stopped: Not done, because you declined\./);
  await stoopd(t, blocked.dir, { "input.key": { code: -32009, message: "Blocked by the hard guard." } });
  assert.match((await blocked.start("paste")).out, /Stopped: Blocked by the hard guard\./);
  const locked = await stoopd(t, killed.dir, { "daemon.hello": { state: "killed", killed_by: "stoop kill" }, "session.start": { code: KILLED, message: "locked" } });
  const { code, err } = await killed.start("scroll down");
  assert.deepEqual([code, locked], [1, ["daemon.hello"]]);
  assert.match(err, /kill switch was used \(stoop kill\).*stoop unlock/);
  assert.deepEqual(JSON.parse((await killed.feed('{"task":"scroll down"}\n', {}, "--json")).out.trim().split("\n").at(-1)!), { type: "end", result: "killed", text: "locked" });
});

test("alles andere meldet ohne Schlüssel dasselbe wie bisher, bevor etwas geschieht", async (t) => {
  const { dir, start, feed } = program(t), calls = await stoopd(t, dir), env = join(dir, "stoop/.env");
  assert.deepEqual(await start("Öffne den Rechner"), { code: 1, out: "", err: `DEEPSEEK_API_KEY is missing. Add it to ${env}.\n` });
  assert.deepEqual(await start("--turbo", "scroll down to the comments"), { code: 1, out: "", err: `GEMINI_API_KEY is missing. Add it to ${env}.\n` });
  assert.match((await start("--provider", "openai", "scroll down")).err, /--provider needs one of: deepseek, gemini, custom/);
  assert.match((await feed("", { STOOP_PROVIDER: "openai" }, "Öffne den Rechner")).err, /Unknown provider openai\. Available/);
  const json = await feed('{"task":"Öffne den Rechner"}\n', {}, "--json");
  assert.deepEqual([json.code, JSON.parse(json.out)], [1, { type: "end", result: "error", text: `DEEPSEEK_API_KEY is missing. Add it to ${env}.` }]);
  assert.deepEqual([calls, existsSync(join(dir, "stoop"))], [[], false]);
});

test("mcp accepts only screenshot consent, never task options or approvals", () => {
  assert.match(HELP, /mcp \[--yes\].*screenshots only/);
  assert.equal(parse(["mcp"]).name, "mcp");
  assert.equal(parse(["mcp"]).yes, false);
  assert.equal(parse(["mcp", "--yes"]).yes, true);
  assert.equal(parse(["--", "mcp"]).task, "mcp");
  refused(["mcp", "task"], /takes no task/);
  for (const option of ["--json", "--window", "--access=full", "--monitor=1", "--provider=custom", "--turbo"]) {
    refused(["mcp", option], /does not know/);
  }
  refused(["mcp", "--yes=true"], /Unknown option/);
});
