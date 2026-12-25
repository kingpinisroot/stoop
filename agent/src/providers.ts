// The providers that STOOP_PROVIDER chooses from, and the profiles of STOOP_PROFILE.
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { parseEnv } from "node:util";
import { DeepSeek } from "./deepseek.ts";
import { Gemini } from "./gemini.ts";
import { Pace } from "./pace.ts";
import type { Provider } from "./provider.ts";

/** This is where the keys are when stoop is installed. */
export const SECRETS = join(process.env.XDG_CONFIG_HOME || join(homedir(), ".config"), "stoop/.env");
/** Logs and what stoop remembers between two runs. */
export const STATE = join(process.env.XDG_STATE_HOME || join(homedir(), ".local/state"), "stoop");

/** Requests per minute that Google accepts with a free key. */
const FREE_RPM = 15;

const PROVIDERS: Record<string, () => Provider> = {
  deepseek: () => new DeepSeek(secret("DEEPSEEK_API_KEY")),
  gemini: () => new Gemini(secret("GEMINI_API_KEY"), { pace: new Pace(join(STATE, "gemini-requests.json"), rpm()) }),
};

/** A profile names what it is about, not which model happens to do that best right now. */
const PROFILES: Record<string, string> = { turbo: "gemini" };

type Choice = { choice: string; provider: Provider };

export function choose(profile = process.env.STOOP_PROFILE): Choice {
  if (profile && !Object.hasOwn(PROFILES, profile)) throw new Error(`Unknown profile ${profile}. Available: ${Object.keys(PROFILES).join(", ")}`);
  const choice = profile ? PROFILES[profile] : process.env.STOOP_PROVIDER || "deepseek";
  if (!Object.hasOwn(PROVIDERS, choice)) throw new Error(`Unknown provider ${choice}. Available: ${Object.keys(PROVIDERS).join(", ")}`);
  return { choice, provider: PROVIDERS[choice]() };
}

/** The providers of a program that does several tasks. They stay, and with them their open connections. */
export class Providers {
  #file: string;
  #text = "";
  /** What came from the file and was not in the environment before. */
  #loaded: NodeJS.Dict<string> = {};
  #open = new Map<string | undefined, Choice>();

  constructor(file = SECRETS) {
    this.#file = file;
  }

  /** Whoever changes a key or the provider in the file gets a new one with the next task. */
  get(profile?: string): Choice {
    this.#load();
    const choice = this.#open.get(profile) ?? choose(profile);
    this.#open.set(profile, choice);
    return choice;
  }

  close() {
    for (const { provider } of this.#open.values()) provider.close?.();
    this.#open.clear();
  }

  #load() {
    const text = existsSync(this.#file) ? readFileSync(this.#file, "utf8") : "";
    if (text === this.#text) return;
    this.close();
    for (const name of Object.keys(this.#loaded)) delete process.env[name];
    // What is already in the environment takes precedence.
    this.#loaded = Object.fromEntries(Object.entries(parseEnv(text)).filter(([name]) => !(name in process.env)));
    Object.assign(process.env, this.#loaded);
    this.#text = text;
  }
}

function secret(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is missing. Add it to ${SECRETS}.`);
  return value;
}

function rpm(): number {
  const limit = Number(process.env.STOOP_RPM?.trim() || FREE_RPM);
  if (!Number.isInteger(limit) || limit < 0) throw new Error("STOOP_RPM must be the number of requests per minute, or 0 for no limit.");
  return limit;
}
