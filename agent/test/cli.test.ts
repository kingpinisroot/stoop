import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { HELP, parse, Usage, version } from "../src/cli.ts";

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
  const start = (...argv: string[]) => new Promise<{ code: number; out: string; err: string }>((resolve) => {
    const child = execFile(process.execPath, [join(ROOT, "agent/src/main.ts"), ...argv], { env, timeout: 20_000 }, (error, out, err) => resolve({ code: error ? Number(error.code ?? 1) : 0, out, err }));
    child.stdin!.end();
  });
  return { dir, start };
}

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
