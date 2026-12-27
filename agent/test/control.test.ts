import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test, type TestContext } from "node:test";
import { kill, status, unlock } from "../src/control.ts";

type Answer = (method: string) => object | undefined;

/** A daemon that answers with `answer`, or stays silent when it returns nothing. */
async function daemon(t: TestContext, answer: Answer) {
  const dir = mkdtempSync(join(tmpdir(), "stoop-control-")), path = join(dir, "s"), calls: string[] = [];
  const server = createServer((socket) => {
    t.after(() => socket.destroy());
    createInterface({ input: socket }).on("line", (line) => {
      const { id, method } = JSON.parse(line), result = answer(method);
      calls.push(method);
      if (result) socket.write(`${JSON.stringify({ jsonrpc: "2.0", id, result })}\n`);
    });
  }).listen(path);
  await once(server, "listening");
  t.after(() => (server.close(), rmSync(dir, { recursive: true })));
  return { dir, path, calls };
}

test("nennt den Zustand des Daemons, für Menschen und für Programme", async (t) => {
  for (const [state, killed_by, text, code] of [["idle", null, /^ready$/, 0], ["busy", null, /^busy$/, 0], ["active", null, /^busy$/, 0], ["killed", "Super+Escape", /^killed \(Super\+Escape\).*stoop unlock/, 1]] as const) {
    const { path } = await daemon(t, () => ({ state, killed_by, version: "1.2.3" }));
    const said = await status(false, path);
    assert.match(said.text, text);
    assert.equal(said.code, code);
    assert.equal(JSON.parse((await status(true, path)).text).version, "1.2.3");
  }
  assert.deepEqual(JSON.parse((await status(true, "/nirgendwo")).text), { state: "not running", killed_by: null, version: null });
});

test("hebt die Sperre nur auf, wenn ein Mensch zustimmt", async (t) => {
  const locked = await daemon(t, () => ({ state: "killed", killed_by: "Ctrl+C" }));
  assert.equal((await unlock(undefined, locked.path)).code, 1);
  assert.equal((await unlock(async () => false, locked.path)).text, "Still locked.");
  assert.ok(!locked.calls.includes("daemon.reset"));
  let question = "";
  assert.equal((await unlock(async (text) => (question = text, true), locked.path)).code, 0);
  assert.match(question, /Ctrl\+C/);
  assert.equal(locked.calls.at(-1), "daemon.reset");
  const free = await daemon(t, () => ({ state: "idle", killed_by: null }));
  assert.equal((await unlock(() => assert.fail("fragt ohne Grund"), free.path)).code, 0);
});

test("der Not-Aus geht über den Socket, und über das Signal, wenn der Daemon hängt", async (t) => {
  const well = await daemon(t, () => ({}));
  assert.match((await kill(well.path, "/nirgendwo")).text, /locked/);
  assert.deepEqual(well.calls, ["safety.kill"]);

  const hung = await daemon(t, () => undefined);
  // A made-up /proc: the process of this test stands for a stoopd that hangs.
  const child = spawn("sh", ["-c", "trap 'exit 42' USR1; echo ok; while :; do sleep 0.02; done"], { stdio: ["ignore", "pipe", "ignore"] });
  await once(child.stdout, "data");
  const process_of = (pid: number, name: string, runtime: string) => {
    mkdirSync(join(hung.dir, `${pid}`));
    writeFileSync(join(hung.dir, `${pid}/comm`), `${name}\n`);
    writeFileSync(join(hung.dir, `${pid}/environ`), `A=1\0XDG_RUNTIME_DIR=${runtime}\0`);
  };
  const { XDG_RUNTIME_DIR = "" } = process.env;
  process_of(child.pid!, "stoopd", XDG_RUNTIME_DIR);
  // Neither another program nor the daemon of another session: if they got the signal, this test would end here.
  process_of(process.pid, "stoopd", "/run/user/other");
  process_of(process.ppid, "node", XDG_RUNTIME_DIR);
  assert.match((await kill(hung.path, hung.dir)).text, new RegExp(`SIGUSR1 \\(process ${child.pid}\\)`));
  assert.deepEqual(await once(child, "exit"), [42, null]);
  assert.match((await kill("/nirgendwo", well.dir)).text, /not running/);
});
