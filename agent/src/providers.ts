// The providers that STOOP_PROVIDER chooses from, and the profiles of STOOP_PROFILE.
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { parseEnv } from "node:util";
import { Custom } from "./custom.ts";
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
  custom: () => new Custom(process.env.STOOP_CUSTOM_URL, process.env.STOOP_CUSTOM_MODEL, process.env.STOOP_CUSTOM_KEY),
};

/** What the control center writes into the file. For a worker it counts more than the environment, otherwise a key
 * from there would silently win over the one you just saved. */
const MANAGED = ["DEEPSEEK_API_KEY", "GEMINI_API_KEY", "STOOP_PROVIDER", "STOOP_CUSTOM_URL", "STOOP_CUSTOM_MODEL", "STOOP_CUSTOM_KEY"];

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
  /** What the environment had under the names that now come from the file. */
  #before: NodeJS.Dict<string> = {};
  #is_managed: boolean;
  #open = new Map<string | undefined, Choice>();

  /** With `is_managed`, the names in `MANAGED` come from the file first and only then from the environment. */
  constructor(file = SECRETS, is_managed = false) {
    this.#file = file;
    this.#is_managed = is_managed;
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
    for (const [name, value] of Object.entries(this.#before)) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
    // Otherwise what is already in the environment takes precedence.
    const loaded = Object.entries(parseEnv(text)).filter(([name, value]) => !(name in process.env) || this.#is_managed && value && MANAGED.includes(name));
    this.#before = Object.fromEntries(loaded.map(([name]) => [name, process.env[name]]));
    Object.assign(process.env, Object.fromEntries(loaded));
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
