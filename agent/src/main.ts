#!/usr/bin/env node
// Usage: stoop "Open the settings and turn off Bluetooth"
//        stoop --turbo "…"   with the fastest model
//
// `stoop --json` is for other programs. It reads one line of JSON from stdin:
// {"task": "…", "access": "safe" | "full", "previous": {"task": "…", "outcome": "…"}, "turbo": true | false}
// It then writes one event per line to stdout. The line "cancel" or the end of stdin stops the run,
// "pause" and "resume" hold it between two inputs.
//
// `stoop --worker` is for the control center. It does the same for any number of tasks until the end of stdin.
// The next one can come right after the event `end`.
import { appendFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline/promises";
import { KILLED, RpcError, openDaemon, type Status } from "./daemon.ts";
import { serve } from "./jobs.ts";
import { run, type StepLog } from "./loop.ts";
import { Providers, SECRETS, STATE } from "./providers.ts";

const providers = new Providers(SECRETS, process.argv[2] === "--worker");
const open = () => openDaemon(join(STATE, "stoopd.log"));

async function main(): Promise<number> {
  const stop = new AbortController(), mode = process.argv[2];
  if (mode === "--json" || mode === "--worker") return json(mode === "--json");
  const turbo = mode === "--turbo";
  const task = process.argv.slice(turbo ? 3 : 2).join(" ").trim();
  // `--help` lands here too, instead of becoming a task on the desktop.
  if (!task || task.startsWith("-")) throw new Error('Usage: stoop [--turbo] "Open the calculator"');
  const { choice, provider, log, write } = prepare(turbo || undefined);
  const { daemon, close } = await open();
  const emergency = (cause: string) => {
    stop.abort(new Error(cause));
    // If Ctrl+C also reached the daemon, it is done already and the connection is gone.
    daemon.call("safety.kill").catch(() => {});
  };
  for (const cause of ["SIGINT", "SIGTERM", "SIGHUP"] as const) process.on(cause, () => emergency(cause));

  try {
    const { state, killed_by } = await daemon.call<Status>("daemon.hello");
    if (state === "killed") await unlock(killed_by);
    // If agent text lands in this terminal, the shell should not run it afterwards.
    process.stdin.on("data", () => {});

    write({ at: new Date().toISOString(), task, provider: choice });
    const outcome = await run({ task, daemon, provider, signal: stop.signal, report: (step) => (write(step), print(step)) });
    write(outcome);
    console.log(`\n${outcome.done ? "Done" : "Stopped"}: ${outcome.text}\nLog: ${log}`);
    return outcome.done ? 0 : 1;
  } catch (error) {
    if (!stop.signal.aborted && !(error instanceof RpcError && error.code === KILLED)) throw error;
    const cause = stop.signal.aborted ? stop.signal.reason.message : (error as Error).message;
    write({ killed: cause });
    console.log(`\nKill switch: all input has stopped (${cause}).`);
    return 130;
  } finally {
    close();
    process.stdin.destroy();
  }

  /** After a kill switch, it goes on only if a human says so. */
  async function unlock(cause: string | null) {
    if (!process.stdin.isTTY) throw new Error(`The kill switch was used (${cause}) and the daemon is locked. Run stoop in a terminal to unlock it.`);
    const terminal = createInterface({ input: process.stdin, output: process.stdout });
    const answer = await terminal.question(`The kill switch was used (${cause}) and the daemon is locked. Unlock it? [y/N] `, { signal: stop.signal });
    terminal.close();
    if (!/^y/i.test(answer)) throw new Error("Still locked.");
    await daemon.call("daemon.reset");
  }
}

/** Model and protocol, the same in all modes. */
function prepare(turbo?: boolean) {
  const { choice, provider } = providers.get(turbo === undefined ? undefined : turbo ? "turbo" : "");
  mkdirSync(STATE, { recursive: true, mode: 0o700 });
  const log = join(STATE, `agent-${new Date().toISOString().replace(/[:.]/g, "-")}.jsonl`);
  const write = (entry: object) => appendFileSync(log, `${JSON.stringify(entry)}\n`, { mode: 0o600 });
  return { choice, provider, log, write };
}

async function json(once: boolean): Promise<number> {
  const stop = new AbortController();
  for (const cause of ["SIGINT", "SIGTERM", "SIGHUP"] as const) process.on(cause, () => stop.abort());
  const send = (event: object) => console.log(JSON.stringify(event));
  try {
    return await serve({ input: process.stdin, send, prepare, open, signal: stop.signal }, once);
  } finally {
    process.stdin.destroy();
  }
}

function print({ step, text, actions, tokens, ...ms }: StepLog) {
  console.log(`\n${step}. ${text.trim()}`);
  for (const { label, result } of actions) console.log(`   ${result === "Done." ? "→" : "✗"} ${label}${result === "Done." ? "" : `: ${result}`}`);
  const asked = ms.confirm_ms ? `, approval ${ms.confirm_ms}` : "";
  console.log(`   ms: screenshot ${ms.capture_ms} + ${ms.encode_ms}, model ${ms.model_ms} (first token ${ms.ttft_ms}), input ${ms.input_ms}${asked}, total ${ms.total_ms}. `
    + `Tokens: ${tokens.input} (${tokens.cached} cached) + ${tokens.output}`);
}

process.exitCode = await main().catch((error: Error) => {
  console.error(error.message);
  return 1;
}).finally(() => providers.close());
