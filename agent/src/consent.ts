// Before the first screenshot goes to a model provider, you have to agree: once for each provider and server.
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import type { Provider } from "./provider.ts";

/** Who gets the screenshots. */
export type Recipient = { provider: string; host: string };

/** Nobody agreed yet, and nobody can be asked here. Nothing was sent. */
export class ConsentNeeded extends Error {
  readonly recipient: Recipient;
  constructor(recipient: Recipient, how: string) {
    super(`Nothing was sent: stoop would send screenshots of your screen to ${recipient.host} (${recipient.provider}), and nobody agreed to that yet. ${how}`);
    this.recipient = recipient;
  }
}

/** The file with everything you agreed to. It holds names of servers, never a key. */
export class Consents {
  #file: string;

  constructor(file: string) {
    this.#file = file;
  }

  has({ provider, host }: Recipient): boolean {
    return this.#read().some((entry) => entry.provider === provider && entry.host === host);
  }

  grant({ provider, host }: Recipient) {
    if (this.has({ provider, host })) return;
    const allowed = [...this.#read(), { provider, host, at: new Date().toISOString() }];
    const draft = `${this.#file}.${process.pid}.new`;
    mkdirSync(dirname(this.#file), { recursive: true, mode: 0o700 });
    rmSync(draft, { force: true });
    writeFileSync(draft, `${JSON.stringify({ allowed }, null, 2)}\n`, { mode: 0o600, flag: "wx" });
    renameSync(draft, this.#file);
  }

  /** What cannot be read counts as not agreed. */
  #read(): Recipient[] {
    try {
      const { allowed } = JSON.parse(readFileSync(this.#file, "utf8"));
      return Array.isArray(allowed) ? allowed.filter((entry) => typeof entry?.provider === "string" && typeof entry.host === "string") : [];
    } catch {
      return [];
    }
  }
}

/** Nothing to ask about if the model runs on this computer. */
export const recipient = (choice: string, { host }: Pick<Provider, "host">): Recipient | undefined => (host ? { provider: choice, host } : undefined);

/**
 * Lets a run go on only if its recipient may get screenshots. `agrees` asks whoever can answer. Without it, or
 * after a no, it throws and `how` says what to do.
 */
export async function check(consents: Consents, to: Recipient | undefined, how: string, agrees?: (to: Recipient) => boolean | Promise<boolean>) {
  if (!to || consents.has(to)) return;
  if (!await agrees?.(to)) throw new ConsentNeeded(to, how);
  consents.grant(to);
}
