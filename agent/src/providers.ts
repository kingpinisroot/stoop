// Die Anbieter, unter denen STOOP_PROVIDER wählt.
import { homedir } from "node:os";
import { join } from "node:path";
import { DeepSeek } from "./deepseek.ts";
import { Gemini } from "./gemini.ts";
import type { Provider } from "./provider.ts";

/** Hier liegen die Schlüssel, wenn stoop installiert ist. */
export const SECRETS = join(process.env.XDG_CONFIG_HOME || join(homedir(), ".config"), "stoop/.env");

const PROVIDERS: Record<string, () => Provider> = {
  deepseek: () => new DeepSeek(secret("DEEPSEEK_API_KEY")),
  gemini: () => new Gemini(secret("GEMINI_API_KEY")),
};

export function choose(): { choice: string; provider: Provider } {
  const choice = process.env.STOOP_PROVIDER || "deepseek";
  if (!Object.hasOwn(PROVIDERS, choice)) throw new Error(`Unknown provider ${choice}. Available: ${Object.keys(PROVIDERS).join(", ")}`);
  return { choice, provider: PROVIDERS[choice]() };
}

function secret(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is missing. Add it to ${SECRETS}.`);
  return value;
}
