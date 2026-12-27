// What the agent needs from a model provider. Only each implementation knows the API formats.

export type Tool = { name: string; description: string; parameters: object };
export type Image = { mime: string; data: string };

/** `args` is `undefined` when the model did not send valid JSON. */
export type Call = { id: string; name: string; args: unknown };

export type Turn =
  | { role: "user"; text: string; image?: Image }
  /** `raw` is the answer in the provider's format. It goes back unchanged, including signatures and the like. */
  | { role: "assistant"; raw: unknown }
  | { role: "tool"; id: string; text: string; image?: Image };

export type Request = { system: string; tools: Tool[]; turns: Turn[] };

export type Reply = {
  text: string;
  calls: Call[];
  raw: unknown;
  /** Up to the first character and up to the end of the answer, with all retries. */
  ttft_ms: number;
  total_ms: number;
  tokens: { input: number; cached: number; output: number };
};

/** The provider is not accepting anything right now and says how long to wait. The flow waits and then sends
 * a fresh picture. */
export class Busy extends Error {
  readonly seconds: number;

  constructor(message: string, seconds: number) {
    super(message);
    this.seconds = seconds;
  }
}

/** Gets the arguments of a call in pieces while the answer is still arriving. */
export type Listen = (id: string, name: string, piece: string) => void;

export interface Provider {
  /** The server that gets the screenshots. Missing if it runs on this computer. */
  readonly host?: string;
  /** The name of the model */
  readonly model?: string;
  /** The model splits width and height of the picture into this many parts. Without it, it names pixels. */
  readonly grid?: number;
  /** The model handles pictures up to this size well. The daemon shrinks anything larger. */
  readonly picture?: { max_pixels: number; quality: number };
  /** Connects ahead of time, without a request. Never fails, because `next` connects by itself if needed. */
  preconnect?(): void;
  /** The seconds until it accepts another request, 0 if it does now. Only an estimate, because another
   * program may be faster: `next` still throws `Busy` then. */
  wait?(): number;
  /** Closes idle connections. Without this the program would wait for them at the end. */
  close?(): void;
  /** Once `listen` has received something, a provider does not try again by itself after an error. */
  next(request: Request, signal: AbortSignal, listen?: Listen): Promise<Reply>;
}
