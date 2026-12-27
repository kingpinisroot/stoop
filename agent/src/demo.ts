// `stoop --demo`: the real loop with the real rules for approvals, but the model, stoopd and the desktop are made up.
// No key, no network, no mouse, no keyboard, no screenshot, and nothing is written to disk.
import { setTimeout as sleep } from "node:timers/promises";
import { BLOCKED, RpcError, type Daemon } from "./daemon.ts";
import { run } from "./loop.ts";
import type { Reply } from "./provider.ts";
import { print_actions } from "./terminal.ts";

type Action = { action: string } & Record<string, unknown>;
type Scene = { title: string; task: string; replies: [text: string, ...actions: Action[]][]; allowed?: boolean };

const at = (x: number, y: number) => ({ x, y });
const SCENES: Scene[] = [
  {
    title: "An ordinary task: several actions per reply, no questions",
    task: "Open the calculator and work out 1234 * 56",
    replies: [
      ["I see the desktop. I open the calculator.", { action: "key", keys: "super", critical: false }, { action: "wait", seconds: 1 }],
      ["The search is open. I type the name and start it.",
        { action: "type", target: "search field", ...at(800, 90), replace: true, text: "Calculator", terminal: false, critical: false },
        { action: "key", keys: "Enter", critical: false }],
      ["The calculator is open. I enter the calculation.",
        { action: "type", target: "calculator input", ...at(800, 330), replace: true, text: "1234*56", terminal: false, critical: false },
        { action: "key", keys: "Enter", critical: false }],
      ["69104"],
    ],
  },
  {
    title: "Something critical, and you allow it",
    task: "Send the draft to Anna",
    allowed: true,
    replies: [
      ["The draft is open. I press Send.", { action: "click", target: "button Send", ...at(1180, 742), kind: "left", critical: true }],
      ["The mail to Anna is sent."],
    ],
  },
  {
    title: "Something critical, and you deny it",
    task: "Delete the folder Holiday 2024",
    allowed: false,
    replies: [
      ["I see the folder. I select it and press Delete.",
        { action: "click", target: "folder Holiday 2024", ...at(412, 300), kind: "left", critical: false }, { action: "key", keys: "Delete", critical: true }],
      ["Not deleted, because you declined."],
    ],
  },
  {
    title: "A catastrophe: the hard guard blocks it even after a yes",
    task: "Free up some disk space",
    allowed: true,
    replies: [
      ["The terminal is open. I clean up.", { action: "type", target: "terminal", ...at(700, 480), replace: false, text: "rm -rf /", terminal: true, critical: false }],
    ],
  },
];

/** `pause` is how long the made-up model thinks, so that a human can read along. */
export async function demo(pause = process.stdout.isTTY ? 700 : 0): Promise<number> {
  console.log("Dry run: the loop and its approval rules are real. The model, stoopd and the desktop are made up.\n"
    + "No key, no network, no mouse, no keyboard, no screenshot. Your answers are simulated too.");
  for (const [i, scene] of SCENES.entries()) {
    console.log(`\n${"-".repeat(72)}\n${i + 1} of ${SCENES.length}. ${scene.title}\nTask: ${scene.task}`);
    const { done, text } = await play(scene, pause);
    console.log(`\n${done ? "Done" : "Stopped"}: ${text}`);
  }
  console.log(`\n${"-".repeat(72)}\nThat was the demo. For the real thing, check your setup with: stoop doctor`);
  return 0;
}

function play({ task, replies, allowed = false }: Scene, pause: number) {
  let asked = 0;
  const next = async (): Promise<Reply> => {
    await sleep(pause);
    const [text, ...actions] = replies[asked++];
    const calls = actions.length ? [{ id: `${asked}`, name: "act", args: { actions } }] : [];
    return { text, calls, raw: {}, ttft_ms: pause, total_ms: pause, tokens: { input: 0, cached: 0, output: 0 } };
  };
  return run({
    task, daemon: { call: daemon(allowed) as Daemon["call"] }, provider: { next }, signal: new AbortController().signal, report: print_actions,
    // There is nobody a screenshot could go to, and there is no screenshot.
    consent: () => {},
  });
}

/** Answers like stoopd. The real guard is in daemon/src/guard.rs and reads far more than this one line. */
const daemon = (allowed: boolean) => async (method: string, params: Record<string, unknown> = {}) => {
  if (method === "capture.screenshot") {
    return { mime: "image/jpeg", data: `${performance.now()}`, width: 1600, height: 900, image_width: 1600, image_height: 900, calm: true, capture_ms: 0, encode_ms: 0 };
  }
  if (method === "safety.confirm") {
    console.log(`\n   ┌ GNOME asks you: ${params.title}`);
    for (const line of String(params.text).split("\n")) console.log(`   │ ${line}`);
    console.log(`   └ [Allow] [Deny]   (simulated click: ${allowed ? "Allow" : "Deny"})`);
    return { allowed, changed: false };
  }
  if (method === "input.text" && params.text === "rm -rf /") {
    throw new RpcError(BLOCKED, "Blocked by the hard guard: it would delete the system or a home folder. The guard cannot be turned off.");
  }
  return { delivered: true };
};
