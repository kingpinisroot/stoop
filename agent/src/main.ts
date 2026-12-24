#!/usr/bin/env node
// Usage: stoop "Open the settings and turn off Bluetooth"
import { appendFileSync, existsSync, mkdirSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline/promises";
import { KILLED, RpcError, openDaemon, type Status } from "./daemon.ts";
import { DeepSeek } from "./deepseek.ts";
import { run, type StepLog } from "./loop.ts";
import type { Provider } from "./provider.ts";

const HOME = homedir();
const SECRETS = join(process.env.XDG_CONFIG_HOME || join(HOME, ".config"), "stoop/.env");
const LOGS = join(process.env.XDG_STATE_HOME || join(HOME, ".local/state"), "stoop");

const PROVIDERS: Record<string, () => Provider> = {
  deepseek: () => new DeepSeek(secret("DEEPSEEK_API_KEY")),
};

function secret(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is missing. Add it to ${SECRETS}.`);
  return value;
}

async function main(): Promise<number> {
  const task = process.argv.slice(2).join(" ").trim();
  // Auch `--help` landet hier, statt als Aufgabe auf dem Desktop.
  if (!task || task.startsWith("-")) throw new Error('Usage: stoop "Open the calculator"');
  // Was schon in der Umgebung steht, hat Vorrang.
  if (existsSync(SECRETS)) process.loadEnvFile(SECRETS);
  const choice = process.env.STOOP_PROVIDER ?? "deepseek";
  if (!PROVIDERS[choice]) throw new Error(`Unknown provider ${choice}. Available: ${Object.keys(PROVIDERS).join(", ")}`);
  const provider = PROVIDERS[choice]();

  mkdirSync(LOGS, { recursive: true, mode: 0o700 });
  const log = join(LOGS, `agent-${new Date().toISOString().replace(/[:.]/g, "-")}.jsonl`);
  const write = (entry: object) => appendFileSync(log, `${JSON.stringify(entry)}\n`, { mode: 0o600 });

  const { daemon, close } = await openDaemon(join(LOGS, "stoopd.log"));
  const stop = new AbortController();
  const emergency = (cause: string) => {
    stop.abort(new Error(cause));
    // Kam Ctrl+C auch beim Daemon an, ist er schon fertig und die Verbindung weg.
    daemon.call("safety.kill").catch(() => {});
  };
  for (const cause of ["SIGINT", "SIGTERM", "SIGHUP"] as const) process.on(cause, () => emergency(cause));

  try {
    const { state, killed_by } = await daemon.call<Status>("daemon.hello");
    if (state === "killed") await unlock(killed_by);
    // Landet Text des Agenten in diesem Terminal, soll ihn danach nicht die Shell ausführen.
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

  /** Nach einem Not-Aus geht es nur weiter, wenn ein Mensch das sagt. */
  async function unlock(cause: string | null) {
    if (!process.stdin.isTTY) throw new Error(`The kill switch was used (${cause}) and the daemon is locked. Run stoop in a terminal to unlock it.`);
    const terminal = createInterface({ input: process.stdin, output: process.stdout });
    const answer = await terminal.question(`The kill switch was used (${cause}) and the daemon is locked. Unlock it? [y/N] `, { signal: stop.signal });
    terminal.close();
    if (!/^y/i.test(answer)) throw new Error("Still locked.");
    await daemon.call("daemon.reset");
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
});
