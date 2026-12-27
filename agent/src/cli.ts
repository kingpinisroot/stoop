// The command line of `stoop`: what is an option, what is a command and what is the task.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { Access } from "./tools.ts";

export const PROVIDERS = ["deepseek", "gemini", "custom"];
const COMMANDS = ["demo", "doctor", "status", "providers", "unlock", "kill", "mcp"] as const;

export type Command = {
  name: "help" | "version" | "run" | (typeof COMMANDS)[number];
  /** Machine-readable output, for the commands that only report something */
  json: boolean;
  task: string;
  turbo: boolean;
  provider?: string;
  access: Access;
  /** Counted from 1, from left to right */
  monitor?: number | "all";
  window: boolean;
  /** Agrees that screenshots go to the provider. It never answers an approval prompt. */
  yes: boolean;
};

export const HELP = `stoop: a computer-use agent for GNOME Wayland

Usage: stoop [options] "Open the calculator"
       stoop <command>

Commands:
  demo                  watch a dry run: no key, no network, no mouse, no screenshot
  doctor [--json]       check this computer: GNOME, portal, PipeWire, stoopd, keys
  status [--json]       is stoopd ready, busy, killed or not running?
  providers [--json]    model providers, which one is active, what is missing
  mcp [--yes]           local MCP server on stdio. --yes permits provider screenshots only
  kill                  kill switch: stop all input at once and lock stoopd
  unlock                lift that lock again, asks in the terminal

Options for a task:
  --turbo               the fastest model (Gemini 3.5 Flash-Lite)
  --provider <name>     deepseek, gemini or custom, for this task only
  --access <mode>       safe (default) asks before anything critical,
                        full only before deleting, paying and risky commands
  --monitor <n|all>     share monitor 1, 2 ... from left to right, or all of them.
                        Without it, the one you pick in GNOME's dialog
  --window              share one window only. If GNOME gives anything else,
                        nothing starts. Keys still go to the focused window
  --yes                 agree that screenshots go to the model provider
                        (asked once per provider). Never answers an approval prompt
  --                    everything after it is the task

  -h, --help            show this help
  -V, --version         show the version

Examples:
  stoop doctor
  stoop --demo
  stoop "Turn on dark mode"
  stoop --provider gemini --access full "Sort my downloads by date"

Safety: every step sends a screenshot to the model provider, so close what it
should not see. Ctrl+C, "stoop kill" or the GNOME sharing icon stop everything.
Catastrophic commands are blocked by stoopd, whatever you allow.

Your keys belong in ~/.config/stoop/.env. More: https://github.com/kingpinisroot/stoop`;

/** Something on the command line that makes no sense. */
export class Usage extends Error {
  constructor(message: string) {
    super(`${message}\nRun "stoop --help" for all options.`);
  }
}

export function parse(argv: string[]): Command {
  const found: Command = { name: "run", json: false, task: "", turbo: false, access: "safe", window: false, yes: false };
  const words: string[] = [], given = new Set<string>();
  let command: string | undefined, is_literal = false;
  for (let i = 0; i < argv.length; i++) {
    const word = argv[i];
    if (is_literal || !is_option(word)) {
      words.push(word);
      continue;
    }
    if (word === "--") {
      is_literal = true;
      continue;
    }
    const [name, ...rest] = word.split("="), attached = rest.length ? rest.join("=") : undefined;
    const value = (allowed: string[]) => {
      const text = attached ?? argv[++i];
      if (text === undefined || !allowed.includes(text)) throw new Usage(`${name} needs one of: ${allowed.join(", ")}.`);
      return text;
    };
    given.add(name);
    if (name === "--provider") found.provider = value(PROVIDERS);
    else if (name === "--access") found.access = value(["safe", "full"]) as Access;
    else if (name === "--monitor") {
      const text = attached ?? argv[++i] ?? "";
      if (!/^([1-9]\d?|all)$/.test(text)) throw new Usage("--monitor needs a number from 1, or all.");
      found.monitor = text === "all" ? text : Number(text);
    } else if (attached !== undefined) throw new Usage(`Unknown option ${word}.`);
    else if (name === "--help" || name === "-h") return { ...found, name: "help" };
    else if (name === "--version" || name === "-V") return { ...found, name: "version" };
    else if (name === "--demo") command = "demo";
    else if (name === "--json") found.json = true;
    else if (name === "--turbo") found.turbo = true;
    else if (name === "--window") found.window = true;
    else if (name === "--yes") found.yes = true;
    else throw new Usage(`Unknown option ${word}. If it belongs to the task, write -- in front of the task.`);
  }
  // Only a word of its own is a command. "kill the terminal" in quotes is a task.
  if (!is_literal && !command && (COMMANDS as readonly string[]).includes(words[0])) command = words.shift();
  if (command) {
    if (words.length) throw new Usage(`"stoop ${command}" takes no task. If you meant one, put it in quotes: stoop "${[command, ...words].join(" ")}"`);
    // In an emergency nobody should have to fight with options.
    if (command === "kill") return { ...found, name: command };
    const reports = ["doctor", "status", "providers"].includes(command);
    const extra = [...given].find((name) => name !== "--demo" && !(name === "--json" && reports) && !(name === "--yes" && command === "mcp"));
    if (extra) throw new Usage(`"stoop ${command}" does not know ${extra}.`);
    return { ...found, name: command as Command["name"] };
  }
  found.task = words.join(" ").trim();
  if (!found.task) throw new Usage("Tell stoop what to do, for example: stoop \"Open the calculator\"");
  if (found.json) throw new Usage("--json must come first and alone. Then the task arrives on stdin, see the README.");
  if (found.turbo && found.provider) throw new Usage("--turbo is Gemini already. Use either --turbo or --provider.");
  if (found.window && found.monitor !== undefined) throw new Usage("Use either --window or --monitor.");
  return found;
}

/** A minus sign in front of a number belongs to the task. */
const is_option = (word: string) => /^-[^\d\s]/.test(word) && !/\s/.test(word.split("=")[0]);

/** From package.json, which is one folder higher in the source than in what is installed. */
export function version(): string {
  const root = join(import.meta.dirname, import.meta.filename.endsWith(".ts") ? "../.." : "..");
  return JSON.parse(readFileSync(join(root, "package.json"), "utf8")).version;
}
