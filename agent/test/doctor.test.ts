import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { Consents } from "../src/consent.ts";
import { demo } from "../src/demo.ts";
import { doctor, providers } from "../src/doctor.ts";
import { Providers } from "../src/providers.ts";

const SECRET = "sk-streng-geheim-0123456789";

/** An environment with nothing in it but what the test sets. */
function setup(t: TestContext, env: Record<string, string> = {}) {
  const dir = mkdtempSync(join(tmpdir(), "stoop-doctor-")), old = { ...process.env };
  t.after(() => (rmSync(dir, { recursive: true }), process.env = old));
  process.env = { HOME: dir, PATH: join(dir, "bin"), XDG_RUNTIME_DIR: join(dir, "run"), XDG_DATA_HOME: join(dir, "data"), XDG_DATA_DIRS: join(dir, "share"), ...env };
  mkdirSync(join(dir, "bin"));
  mkdirSync(join(dir, "run"), { mode: 0o700 });
  const program = (name: string, text = "") => writeFileSync(join(dir, "bin", name), `#!/bin/sh\n${text}\n`, { mode: 0o755 });
  const consents = new Consents(join(dir, "consent.json")), all = new Providers(join(dir, ".env"));
  t.after(() => all.close());
  const look = async () => {
    const { text, code } = await doctor(all, consents, true), { ready, checks } = JSON.parse(text);
    return { code, ready, text, of: (name: string) => (checks as { name: string; result: string; detail: string }[]).find((check) => check.name === name)! };
  };
  return { dir, all, consents, program, look };
}

test("ein leerer Rechner: sagt, was fehlt, und dass es so nicht geht", async (t) => {
  const { look } = setup(t), found = await look();
  assert.deepEqual([found.code, found.ready], [1, false]);
  const results = (...names: string[]) => names.map((name) => found.of(name).result);
  assert.deepEqual(results("Desktop", "Portal ScreenCast", "Portal RemoteDesktop", "PipeWire", "Provider deepseek"), Array(5).fill("failed"));
  // Without these it works too, only with less comfort.
  assert.deepEqual(results("App ID", "Control center", "Read results", "Speech models"), Array(4).fill("warning"));
  assert.deepEqual(results("Node.js", "XDG_RUNTIME_DIR", "stoopd state", "Provider gemini"), Array(4).fill("ok"));
});

test("erkennt, was da ist", async (t) => {
  const { dir, program, look } = setup(t, { XDG_SESSION_TYPE: "wayland", XDG_CURRENT_DESKTOP: "ubuntu:GNOME", DEEPSEEK_API_KEY: SECRET });
  program("busctl", 'case "$*" in *RemoteDesktop*) echo "u 2";; *) echo "u 5";; esac');
  program("gnome-shell", 'echo "GNOME Shell 50.1"');
  for (const name of ["stoop-ui", "spd-say"]) program(name);
  mkdirSync(join(dir, "data/stoop/models"), { recursive: true });
  writeFileSync(join(dir, "data/stoop/models/parakeet.gguf"), "");
  mkdirSync(join(dir, "share/applications"), { recursive: true });
  writeFileSync(join(dir, "share/applications/io.github.kingpinisroot.stoopd.desktop"), "");
  const found = await look();
  assert.deepEqual(["Desktop", "Portal ScreenCast", "Portal RemoteDesktop", "Speech models"].map((name) => found.of(name).detail), ["GNOME Shell 50.1 on Wayland", "version 5", "version 2", "parakeet.gguf"]);
  for (const name of ["App ID", "Control center", "Read results", "Provider deepseek"]) assert.equal(found.of(name).result, "ok", name);
  assert.match(found.of("Provider deepseek").detail, /^active, key set, asks before .* api\.deepseek\.com$/);
});

test("verrät nie einen Schlüssel, auch keinen Teil davon", async (t) => {
  const { all, consents } = setup(t, { DEEPSEEK_API_KEY: SECRET, GEMINI_API_KEY: SECRET, STOOP_CUSTOM_KEY: SECRET, STOOP_CUSTOM_URL: `https://user:${SECRET}@llm.example.com/v1`, STOOP_CUSTOM_MODEL: "m", GROQ_API_KEY: SECRET });
  for (const json of [true, false]) {
    for (const { text } of [await doctor(all, consents, json), providers(all, consents, json)]) {
      for (let i = 0; i + 6 <= SECRET.length; i++) assert.ok(!text.includes(SECRET.slice(i, i + 6)), text);
    }
  }
});

test("nennt den aktiven Anbieter, seinen Server und die Zustimmung", (t) => {
  const { all, consents } = setup(t, { STOOP_PROVIDER: "gemini", GEMINI_API_KEY: SECRET, STOOP_CUSTOM_URL: "http://localhost:11434/v1", STOOP_CUSTOM_MODEL: "qwen" });
  consents.grant({ provider: "gemini", host: "generativelanguage.googleapis.com" });
  const found = JSON.parse(providers(all, consents, true).text).providers;
  assert.deepEqual(found.map(({ name, active, key, host, consent }: Record<string, unknown>) => [name, active, key, host, consent]), [
    ["deepseek", false, "not set", null, "not needed"], ["gemini", true, "set", "generativelanguage.googleapis.com", "given"], ["custom", false, "not set", "this computer", "not needed"],
  ]);
  assert.match(providers(all, consents, false).text, /\* gemini[\s\S]*you agreed[\s\S]*custom[\s\S]*this computer/);
});

test("die Vorführung zeigt Ablauf, Rückfragen und Schutz, ohne irgendetwas zu berühren", async (t) => {
  const lines: string[] = [], log = console.log;
  setup(t);
  console.log = (line: string) => lines.push(line);
  t.after(() => (console.log = log));
  assert.equal(await demo(0), 0);
  console.log = log;
  const text = lines.join("\n");
  for (const part of [/made up/, /simulated click: Allow/, /simulated click: Deny/, /Done: 69104/, /user declined/, /Stopped: Blocked by the hard guard: it would delete/]) assert.match(text, part);
});
