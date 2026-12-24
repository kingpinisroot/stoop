// Hält ein Limit an Anfragen pro Minute ein, auch über mehrere Läufe hinweg.
import { mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

/** Etwas mehr als eine Minute, denn der Anbieter zählt erst, wenn die Anfrage dort ankommt. */
const WINDOW = 61_000;
/** Länger hält niemand die Sperre. Dann ist das Programm dahinter mittendrin beendet worden. */
const STALE = 2000;

export class Pace {
  #file: string;
  #limit: number;

  /** In der Datei steht je Anfrage der letzten Minute eine Zeile mit der Uhrzeit. Mit 0 gibt es kein Limit. */
  constructor(file: string, limit: number) {
    this.#file = file;
    this.#limit = limit;
  }

  /** Zählt eine Anfrage mit und liefert 0. Wäre sie zu viel, liefert es stattdessen die Sekunden, bis wieder eine geht. */
  take(at?: number): number {
    if (!this.#limit) return 0;
    mkdirSync(dirname(this.#file), { recursive: true, mode: 0o700 });
    // Immer nur ein Programm liest und schreibt. Sonst nähmen sich zwei im selben Augenblick denselben Platz.
    const lock = `${this.#file}.lock`;
    acquire(lock);
    try {
      const now = at ?? Date.now(), recent = this.#recent(now);
      if (recent.length >= this.#limit) return (recent.at(-this.#limit)! + WINDOW - now) / 1000;
      writeFileSync(this.#file, [...recent, now].map((time) => `${time}\n`).join(""), { mode: 0o600 });
      return 0;
    } finally {
      rmSync(lock, { recursive: true, force: true });
    }
  }

  #recent(now: number): number[] {
    try {
      // Zeiten aus der Zukunft gibt es nach dem Umstellen der Uhr.
      return readFileSync(this.#file, "utf8").split("\n").map(Number).filter((time) => time <= now && time > now - WINDOW);
    } catch {
      return []; // Es gibt sie noch nicht.
    }
  }
}

/** Einen Ordner kann nur einer anlegen, alle anderen warten kurz. */
function acquire(lock: string) {
  for (;;) {
    try {
      return mkdirSync(lock);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
    }
    const age = Date.now() - (statSync(lock, { throwIfNoEntry: false })?.mtimeMs ?? Date.now());
    // Auch ein Zeitstempel aus der Zukunft gehört zu niemandem mehr. Räumen zwei zugleich auf, geht schlimmstenfalls eine
    // Anfrage zu viel hinaus. Die lehnt der Anbieter ab, und der Agent wartet.
    if (Math.abs(age) > STALE) rmSync(lock, { recursive: true, force: true });
    else Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5);
  }
}
