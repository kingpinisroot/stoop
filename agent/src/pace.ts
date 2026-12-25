// Enforces a limit on requests per minute, also across several runs.
import { mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

/** A little more than a minute, because the provider only counts when the request arrives there. */
const WINDOW = 61_000;
/** Nobody holds the lock longer than this. If it is older, the program behind it was killed midway. */
const STALE = 2000;

export class Pace {
  #file: string;
  #limit: number;

  /** The file holds one line with the time for each request of the last minute. With 0 there is no limit. */
  constructor(file: string, limit: number) {
    this.#file = file;
    this.#limit = limit;
  }

  /** Counts a request and returns 0. If it would be too many, it returns the seconds until another one is
   * allowed instead. */
  take(at?: number): number {
    if (!this.#limit) return 0;
    mkdirSync(dirname(this.#file), { recursive: true, mode: 0o700 });
    // Always only one program reads and writes. Otherwise two would take the same slot at the same moment.
    const lock = `${this.#file}.lock`;
    acquire(lock);
    try {
      const now = at ?? Date.now(), recent = this.#recent(now), seconds = this.#until(recent, now);
      if (seconds) return seconds;
      writeFileSync(this.#file, [...recent, now].map((time) => `${time}\n`).join(""), { mode: 0o600 });
      return 0;
    } finally {
      rmSync(lock, { recursive: true, force: true });
    }
  }

  /** What `take` would return, without counting a request. Another program may still take the slot first. */
  wait(at = Date.now()): number {
    return this.#limit ? this.#until(this.#recent(at), at) : 0;
  }

  #until(recent: number[], now: number): number {
    return recent.length < this.#limit ? 0 : (recent.at(-this.#limit)! + WINDOW - now) / 1000;
  }

  #recent(now: number): number[] {
    try {
      // Times from the future happen when the clock is changed.
      return readFileSync(this.#file, "utf8").split("\n").map(Number).filter((time) => time <= now && time > now - WINDOW);
    } catch {
      return []; // It does not exist yet.
    }
  }
}

/** Only one process can create a directory, all others wait a moment. */
function acquire(lock: string) {
  for (;;) {
    try {
      return mkdirSync(lock);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
    }
    const age = Date.now() - (statSync(lock, { throwIfNoEntry: false })?.mtimeMs ?? Date.now());
    // A timestamp from the future belongs to nobody either. If two clean up at once, at worst one request
    // too many goes out. The provider declines it, and the agent waits.
    if (Math.abs(age) > STALE) rmSync(lock, { recursive: true, force: true });
    else Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5);
  }
}
