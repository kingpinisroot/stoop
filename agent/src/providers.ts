// The providers that STOOP_PROVIDER chooses from, and the profiles of STOOP_PROFILE.
import { homedir } from "node:os";
import { join } from "node:path";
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

export function choose(): { choice: string; provider: Provider } {
  const profile = process.env.STOOP_PROFILE;
  if (profile && !Object.hasOwn(PROFILES, profile)) throw new Error(`Unknown profile ${profile}. Available: ${Object.keys(PROFILES).join(", ")}`);
  const choice = profile ? PROFILES[profile] : process.env.STOOP_PROVIDER || "deepseek";
  if (!Object.hasOwn(PROVIDERS, choice)) throw new Error(`Unknown provider ${choice}. Available: ${Object.keys(PROVIDERS).join(", ")}`);
  return { choice, provider: PROVIDERS[choice]() };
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
