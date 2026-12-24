// Was der Agent von einem Modell-Anbieter braucht. API-Formate kennt nur die jeweilige Umsetzung.

export type Tool = { name: string; description: string; parameters: object };
export type Image = { mime: string; data: string };

/** `args` ist `undefined`, wenn das Modell kein gültiges JSON geschickt hat. */
export type Call = { id: string; name: string; args: unknown };

export type Turn =
  | { role: "user"; text: string; image?: Image }
  /** `raw` ist die Antwort im Format des Anbieters. Sie geht unverändert zurück, samt Signaturen und Ähnlichem. */
  | { role: "assistant"; raw: unknown }
  | { role: "tool"; id: string; text: string; image?: Image };

export type Request = { system: string; tools: Tool[]; turns: Turn[] };

export type Reply = {
  text: string;
  calls: Call[];
  raw: unknown;
  /** Bis zum ersten Zeichen und bis zum Ende der Antwort, mit allen Wiederholungen. */
  ttft_ms: number;
  total_ms: number;
  tokens: { input: number; cached: number; output: number };
};

/** Der Anbieter nimmt gerade nichts an und nennt eine Wartezeit. Der Ablauf wartet und schickt dann ein frisches Bild. */
export class Busy extends Error {
  readonly seconds: number;

  constructor(message: string, seconds: number) {
    super(message);
    this.seconds = seconds;
  }
}

/** Bekommt die Argumente eines Aufrufs in Stücken, während die Antwort noch ankommt. */
export type Listen = (id: string, name: string, piece: string) => void;

export interface Provider {
  /** In so viele Teile zerlegt das Modell Breite und Höhe des Bildes. Ohne Angabe nennt es Pixel. */
  readonly grid?: number;
  /** So viel Bild verträgt das Modell gut. Der Daemon verkleinert, was darüber liegt. */
  readonly picture?: { max_pixels: number; quality: number };
  /** Hat `listen` schon etwas bekommen, versucht es ein Anbieter nach einem Fehler nicht selbst noch einmal. */
  next(request: Request, signal: AbortSignal, listen?: Listen): Promise<Reply>;
}
