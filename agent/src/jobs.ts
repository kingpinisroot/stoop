// Tasks for other programs such as the control center: one line of JSON each, answered with one event per line.
import { createInterface } from "node:readline";
import type { Readable } from "node:stream";
import { check, ConsentNeeded, type Consents, type Recipient, recipient } from "./consent.ts";
import { CANCELLED, KILLED, RpcError, type openDaemon } from "./daemon.ts";
import { at_once } from "./instant.ts";
import { Pause, run, type Options } from "./loop.ts";
import { Marker } from "./marker.ts";
import type { Provider } from "./provider.ts";
import type { Access } from "./tools.ts";

export type Setup = {
  input: Readable;
  send: (event: object) => void;
  /** The provider and a log file of its own for each task. A command that runs at once gets no provider, so it also works
   * without any key. */
  prepare: (turbo?: boolean, is_instant?: boolean) => { choice: string; provider?: Provider; write: (entry: object) => void };
  /** A new connection for each task: a cancel locks out every connection opened before it. */
  open: () => ReturnType<typeof openDaemon>;
  consents: Consents;
  /** Whoever started this agreed that every provider may get screenshots (`--yes`). */
  yes?: boolean;
  /** Ends like the end of the input. */
  signal: AbortSignal;
};

type Job = {
  task: string;
  access: Access;
  previous?: Options["previous"];
  turbo?: boolean;
  /** The user just agreed that this one may get screenshots. */
  consent?: Recipient;
  /** The window that sent this has the focus and steps aside first, see `settle_ms` in `run`. */
  settle_ms?: number;
  /** Whoever sent this shows where the agent clicks. For every "target" it gets, it answers "unmarked <id>". */
  marker?: boolean;
};
type Control = { stop: AbortController; pause: Pause; marker?: Marker };

/**
 * Runs every task that arrives, one after another, or with `once` only the first. "cancel" and the end of the
 * input abort what is running, "pause" and "resume" hold it between two inputs. Returns the exit code.
 */
export function serve({ input, signal, ...setup }: Setup, once = false): Promise<number> {
  return new Promise((resolve, reject) => {
    /** What was accepted and is not finished yet. A task counts as finished when its session is closed. */
    const open = new Set<Control>();
    let work = Promise.resolve(once ? 1 : 0), started = false;
    const cancel = () => open.forEach(({ stop }) => stop.abort(new Error("cancelled")));
    const lines = createInterface({ input });
    lines.on("line", (line) => {
      const word = line.trim();
      if (word === "cancel") cancel();
      else if (word === "pause") open.forEach(({ pause }) => pause.begin());
      else if (word === "resume") open.forEach(({ pause }) => pause.end());
      else if (word.startsWith("unmarked ")) open.forEach(({ marker }) => marker?.unmarked(Number(word.slice(9))));
      else if (word && !(once && started)) {
        started = true;
        let job: Job;
        try {
          job = parse(word);
        } catch (error) {
          if (once) return reject(error);
          return setup.send({ type: "end", result: "error", text: (error as Error).message });
        }
        const control = { stop: new AbortController(), pause: new Pause(), marker: job.marker ? new Marker(setup.send) : undefined };
        open.add(control);
        work = work.then(() => perform(job, control, setup)).finally(() => {
          open.delete(control);
          if (once) lines.close();
        });
      }
    }).on("close", () => {
      cancel();
      if (once && !started) reject(new Error("No task on stdin."));
      else work.then(resolve, reject);
    });
    signal.addEventListener("abort", () => lines.close());
  });
}

function parse(line: string): Job {
  const { task, access, previous, turbo, consent, settle_ms, marker } = JSON.parse(line);
  if (typeof task !== "string" || !task.trim()) throw new Error("The task is empty.");
  // Anything other than a clear "full" means: ask.
  return {
    task: task.trim(), access: access === "full" ? "full" : "safe", previous: previous ?? undefined,
    turbo: typeof turbo === "boolean" ? turbo : undefined, consent: consent ?? undefined,
    settle_ms: Math.min(Math.max(Number(settle_ms) || 0, 0), 2000), marker: marker === true,
  };
}

const UNASKED = "Agree in the control center, run stoop once in a terminal, or add --yes.";

/** Reports every step. Stopping is up to the caller through the daemon, nothing is locked here. */
async function perform({ task, access, previous, turbo, consent, settle_ms }: Job, { stop, pause, marker }: Control, { send, prepare, open, consents, yes }: Omit<Setup, "input" | "signal">): Promise<number> {
  const end = (result: string, text: string) => (send({ type: "end", result, text }), result === "done" ? 0 : 1);
  let close = () => {}, closed: Promise<unknown> | undefined;
  try {
    stop.signal.throwIfAborted();
    const { choice, provider, write } = prepare(turbo, !!at_once(task));
    const opened = await open();
    close = opened.close;
    write({ at: new Date().toISOString(), task, access, previous, provider: choice });
    try {
      const outcome = await run({
        task, access, previous, provider, daemon: opened.daemon, signal: stop.signal, pause, settle_ms, marker,
        // An answer only counts for the one it was about. The provider may have changed since the question.
        consent: (provider) => check(consents, recipient(choice, provider), UNASKED, (to) => yes || to.provider === consent?.provider && to.host === consent.host),
        phase: (phase) => send({ type: "phase", phase }),
        report: (step) => (write(step), send({ type: "step", ...step })),
        closing: (promise) => (closed = promise),
      });
      write(outcome);
      return end(outcome.done ? "done" : "stopped", outcome.text);
    } catch (error) {
      write({ error: (error as Error).message });
      throw error;
    }
  } catch (error) {
    // The task ends here instead of waiting for an answer, so nothing can hang. With a yes it comes again.
    if (error instanceof ConsentNeeded) send({ type: "consent", ...error.recipient });
    const code = error instanceof RpcError ? error.code : 0;
    if (code === KILLED) return end("killed", (error as Error).message);
    if (code === CANCELLED || stop.signal.aborted) return end("cancelled", "Cancelled.");
    return end("error", (error as Error).message);
  } finally {
    // The result is out already. If this process started the daemon, it only ends once the session is closed.
    await closed;
    close();
  }
}
