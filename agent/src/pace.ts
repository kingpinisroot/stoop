// Hält ein Limit an Anfragen pro Minute ein, auch über mehrere Läufe hinweg.
import { appendFileSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

/** Etwas mehr als eine Minute, denn der Anbieter zählt erst, wenn die Anfrage dort ankommt. */
const WINDOW = 61_000;
/** Ab so vielen Zeilen wird die Datei aufgeräumt. */
const LINES = 1000;

export class Pace {
  #file: string;
  #limit: number;
  #count = 0;

  /** In der Datei steht je Anfrage eine Zeile mit der Uhrzeit. Mit 0 gibt es kein Limit. */
  constructor(file: string, limit: number) {
    this.#file = file;
    this.#limit = limit;
  }

  /** Zählt eine Anfrage mit und liefert 0. Wäre sie zu viel, liefert es stattdessen die Sekunden, bis wieder eine geht. */
  take(now = Date.now()): number {
    if (!this.#limit) return 0;
    const wait = (lines: string[]) => (Number.parseInt(lines.at(-this.#limit)!) + WINDOW - now) / 1000;
    const before = this.#recent(now);
    if (before.length >= this.#limit) return wait(before);
    // Erst anhängen, dann nachsehen, auf welchem Platz die eigene Zeile steht. So nehmen sich auch zwei Programme, die im
    // selben Augenblick fragen, nicht denselben Platz.
    const own = `${now} ${process.pid}-${++this.#count}`;
    mkdirSync(dirname(this.#file), { recursive: true, mode: 0o700 });
    appendFileSync(this.#file, `${own}\n`, { mode: 0o600 });
    const after = this.#recent(now);
    return after.indexOf(own) < this.#limit ? 0 : wait(after);
  }

  /** Die Zeilen der letzten Minute in der Reihenfolge, in der sie dazukamen. */
  #recent(now: number): string[] {
    let lines: string[];
    try {
      lines = readFileSync(this.#file, "utf8").split("\n");
    } catch {
      return []; // Es gibt sie noch nicht.
    }
    // Zeiten aus der Zukunft gibt es nach dem Umstellen der Uhr. Eine Sekunde davon ist ein Programm, das schneller war.
    const recent = lines.filter((line) => {
      const at = Number.parseInt(line);
      return at <= now + 1000 && at > now - WINDOW;
    });
    if (lines.length > LINES) {
      const next = `${this.#file}.${process.pid}`;
      writeFileSync(next, recent.map((line) => `${line}\n`).join(""), { mode: 0o600 });
      renameSync(next, this.#file);
    }
    return recent;
  }
}
