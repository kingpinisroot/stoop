// Hält ein Limit an Anfragen pro Minute ein, auch über mehrere Läufe hinweg.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

/** Etwas mehr als eine Minute, denn der Anbieter zählt erst, wenn die Anfrage dort ankommt. */
const WINDOW = 61_000;

export class Pace {
  #file: string;
  #limit: number;

  /** In der Datei stehen nur die Uhrzeiten der letzten Anfragen. Mit 0 gibt es kein Limit. */
  constructor(file: string, limit: number) {
    this.#file = file;
    this.#limit = limit;
  }

  /** Zählt eine Anfrage mit und liefert 0. Wäre sie zu viel, liefert es stattdessen die Sekunden, bis wieder eine geht. */
  take(now = Date.now()): number {
    if (!this.#limit) return 0;
    // Zeiten aus der Zukunft gibt es nach dem Umstellen der Uhr.
    const sent = this.#read().filter((at) => at <= now && at > now - WINDOW);
    if (sent.length >= this.#limit) return (sent.at(-this.#limit)! + WINDOW - now) / 1000;
    mkdirSync(dirname(this.#file), { recursive: true, mode: 0o700 });
    writeFileSync(this.#file, JSON.stringify([...sent, now]), { mode: 0o600 });
    return 0;
  }

  #read(): number[] {
    try {
      const sent = JSON.parse(readFileSync(this.#file, "utf8"));
      return Array.isArray(sent) ? sent.filter(Number.isFinite).sort((a, b) => a - b) : [];
    } catch {
      return []; // Es gibt sie noch nicht, oder ein anderer Lauf schreibt sie gerade.
    }
  }
}
