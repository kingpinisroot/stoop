// What a human sees in the terminal, and how they are asked something there.
import { createInterface } from "node:readline/promises";
import type { StepLog } from "./loop.ts";

export function print(log: StepLog) {
  print_actions(log);
  const { tokens, ...ms } = log;
  const asked = ms.confirm_ms ? `, approval ${ms.confirm_ms}` : "";
  console.log(`   ms: screenshot ${ms.capture_ms} + ${ms.encode_ms}, model ${ms.model_ms} (first token ${ms.ttft_ms}), input ${ms.input_ms}${asked}, total ${ms.total_ms}. `
    + `Tokens: ${tokens.input} (${tokens.cached} cached) + ${tokens.output}`);
}

export function print_actions({ step, text, actions }: StepLog) {
  console.log(`\n${step}. ${text.trim()}`);
  for (const { label, result } of actions) console.log(`   ${result === "Done." ? "→" : "✗"} ${label}${result === "Done." ? "" : `: ${result}`}`);
}

/** Whether a human can read a question here and answer it. */
export const is_interactive = () => Boolean(process.stdin.isTTY && process.stdout.isTTY);

/** Only a clear yes counts. Ctrl+C stops the program as usual, Ctrl+D means no. */
export async function ask(question: string, signal?: AbortSignal): Promise<boolean> {
  const terminal = createInterface({ input: process.stdin, output: process.stdout });
  terminal.on("SIGINT", () => process.kill(process.pid, "SIGINT"));
  const ended = new Promise<string>((resolve) => terminal.once("close", () => resolve("")));
  try {
    return /^(y|yes|j|ja)$/i.test((await Promise.race([terminal.question(`${question} [y/N] `, { signal }), ended])).trim());
  } finally {
    terminal.close();
  }
}
