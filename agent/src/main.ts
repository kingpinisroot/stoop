#!/usr/bin/env node
// Usage: stoop "Open the settings and turn off Bluetooth", see cli.ts for everything else.
//
// `stoop --json` is for other programs. It reads one line of JSON from stdin:
// {"task": "…", "access": "safe" | "full", "previous": {"task": "…", "outcome": "…"}, "turbo": true | false}
// It then writes one event per line to stdout. The line "cancel" or the end of stdin stops the run,
// "pause" and "resume" hold it between two inputs.
//
// `stoop --worker` is for the control center. It does the same for any number of tasks until the end of stdin.
// The next one can come right after the event `end`.
//
// If nobody agreed yet that the provider gets screenshots, both send the event `consent` with `provider` and `host`
// before `end`. The same task with "consent": {"provider": "…", "host": "…"} says yes, and so does `--json --yes`.
import { appendFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { HELP, parse, version, type Command } from "./cli.ts";
import { check, Consents, recipient } from "./consent.ts";
import { kill, status, unlock, type Said } from "./control.ts";
import { KILLED, RpcError, openDaemon, type Status } from "./daemon.ts";
import { demo } from "./demo.ts";
import { doctor, providers as list } from "./doctor.ts";
import { at_once } from "./instant.ts";
import { serve } from "./jobs.ts";
import { run } from "./loop.ts";
import { mcp } from "./mcp.ts";
import { CONSENTS, Providers, SECRETS, STATE } from "./providers.ts";
import { ask, is_interactive, print } from "./terminal.ts";

const mode = process.argv[2];
const providers = new Providers(SECRETS, mode === "--worker"), consents = new Consents(CONSENTS);
const open = () => openDaemon(join(STATE, "stoopd.log"));

async function main(): Promise<number> {
  if (mode === "--json" || mode === "--worker") return json(mode === "--json");
  const command = parse(process.argv.slice(2));
  const human = is_interactive() ? (question: string) => ask(question) : undefined;
  switch (command.name) {
    case "help": return say({ text: HELP, code: 0 });
    case "version": return say({ text: `stoop ${version()}`, code: 0 });
    case "mcp": return mcp(providers, consents, command.yes);
    case "demo": return demo();
    case "status": return say(await status(command.json));
    case "kill": return say(await kill());
    case "unlock": return say(await unlock(human));
    case "providers": return say(list(providers, consents, command.json));
    case "doctor": return say(await doctor(providers, consents, command.json));
    case "run": return perform(command);
  }
}

function say({ text, code }: Said): number {
  console.log(text);
  return code;
}

async function perform({ task, turbo, provider: wanted, access, monitor, window, yes }: Command): Promise<number> {
  const stop = new AbortController(), instant = is_interactive() ? "scroll" : "all";
  const { choice, provider, log, write } = prepare(turbo || undefined, !!at_once(task, instant), wanted);
  const { daemon, close } = await open();
  const emergency = (cause: string) => {
    stop.abort(new Error(cause));
    // If Ctrl+C also reached the daemon, it is done already and the connection is gone.
    daemon.call("safety.kill").catch(() => {});
  };
  for (const cause of ["SIGINT", "SIGTERM", "SIGHUP"] as const) process.on(cause, () => emergency(cause));

  try {
    const { state, killed_by } = await daemon.call<Status>("daemon.hello");
    if (state === "killed") await release(killed_by);
    // If agent text lands in this terminal, the shell should not run it afterwards.
    process.stdin.on("data", () => {});

    write({ at: new Date().toISOString(), task, provider: choice, access });
    const outcome = await run({
      task, access, monitor, window, daemon, provider, signal: stop.signal, report: (step) => (write(step), print(step)),
      instant,
      consent: (provider) => check(consents, recipient(choice, provider), "Run stoop in a terminal to answer, or add --yes.", async ({ host }) => {
        if (yes || !is_interactive()) return yes;
        console.log(`Every step sends a screenshot of your screen to the model provider: ${choice} at ${host}. Close what it should not see.`);
        const agreed = await ask(`Allow that for ${host} from now on?`, stop.signal);
        process.stdin.resume(); // The question paused it.
        return agreed;
      }),
    });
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
  async function release(cause: string | null) {
    if (!is_interactive()) throw new Error(`The kill switch was used (${cause}) and the daemon is locked. Run "stoop unlock" in a terminal.`);
    if (!await ask(`The kill switch was used (${cause}) and the daemon is locked. Unlock it?`, stop.signal)) throw new Error("Still locked.");
    await daemon.call("daemon.reset");
  }
}

/** Model and protocol, the same in all modes. A command that runs at once needs no model, so then nobody asks for a key. */
function prepare(turbo?: boolean, is_instant = false, wanted?: string) {
  const { choice, provider } = is_instant ? { choice: "instant", provider: undefined } : providers.get(turbo === undefined ? undefined : turbo ? "turbo" : "", wanted);
  mkdirSync(STATE, { recursive: true, mode: 0o700 });
  const log = join(STATE, `agent-${new Date().toISOString().replace(/[:.]/g, "-")}.jsonl`);
  const write = (entry: object) => appendFileSync(log, `${JSON.stringify(entry)}\n`, { mode: 0o600 });
  return { choice, provider, log, write };
}

async function json(once: boolean): Promise<number> {
  const stop = new AbortController(), yes = once && process.argv.includes("--yes");
  for (const cause of ["SIGINT", "SIGTERM", "SIGHUP"] as const) process.on(cause, () => stop.abort());
  const send = (event: object) => console.log(JSON.stringify(event));
  try {
    return await serve({ input: process.stdin, send, prepare, open, consents, yes, signal: stop.signal }, once);
  } finally {
    process.stdin.destroy();
  }
}

process.exitCode = await main().catch((error: Error) => {
  console.error(error.message);
  return 1;
}).finally(() => providers.close());
