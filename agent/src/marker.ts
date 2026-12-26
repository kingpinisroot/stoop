// Shows where the agent clicks, by way of the control center: the floating orb draws a ring there for a moment.
// The model must never see it, so before every picture this waits until the orb says that it is gone. The daemon then
// checks that it has also left the stream.
import type { Session } from "./daemon.ts";

type Point = [number, number];
export type Target = {
  type: "target";
  id: number;
  /** Fractions of the width and height of the monitor */
  at: Point;
  /** The end of a drag */
  to?: Point;
  /** The monitor in logical pixels */
  desktop: { x: number; y: number; width: number; height: number };
  /** Not visible anymore after this time (Date.now()). If the orb is too late for that, it shows nothing. */
  until: number;
};

/** A click shows for 160 ms, a drag for 400 ms (ui/src/marker.rs). If nothing was heard this long, the orb is gone. */
const PATIENCE = 800;

/** Goes on across tasks, so a late answer never counts for a newer marker. */
let last = Date.now();

export class Marker {
  #send: (target: Target) => void;
  #open = 0;
  /** Where there was one since the last picture, in its pixels */
  #marks: Point[] = [];
  #timer?: NodeJS.Timeout;
  #waiting: (() => void)[] = [];
  #is_off = false;

  constructor(send: (target: Target) => void) {
    this.#send = send;
  }

  /** Before an input. What is not a click or a drag on a known monitor has no marker. */
  show(method: string, params: object | undefined, monitors: Session["monitors"]) {
    const { action, x, y, to_x, to_y } = (params ?? {}) as Record<string, unknown>;
    if (this.#is_off || method !== "input.pointer" || action !== "click" && action !== "drag" || !monitors) return;
    const find = (x: unknown, y: unknown) => monitors.find((area) => Number(x) >= area.x && Number(x) < area.x + area.width && Number(y) >= 0 && Number(y) < area.height);
    const monitor = find(x, y);
    if (!monitor?.desktop) return;
    const part = (x: unknown, y: unknown): Point => [(Number(x) - monitor.x + 0.5) / monitor.width, (Number(y) + 0.5) / monitor.height];
    // On another monitor, the way there would have to be drawn on both.
    const to = action === "drag" && find(to_x, to_y) === monitor ? part(to_x, to_y) : undefined;
    this.#open = ++last;
    this.#marks.push([Number(x), Number(y)]);
    clearTimeout(this.#timer);
    // It would be gone by then even without an answer. But if the orb does not answer, it gets no more of them.
    this.#timer = setTimeout(() => {
      this.#is_off = true;
      this.#clear();
    }, PATIENCE).unref();
    this.#send({ type: "target", id: this.#open, at: part(x, y), ...(to ? { to } : {}), desktop: monitor.desktop, until: Date.now() + PATIENCE - 100 });
  }

  /** The orb says that this one and all before it are gone. */
  unmarked(id: number) {
    if (this.#open && id >= this.#open) this.#clear();
  }

  /** Waits until none is visible on the screen. */
  async gone(signal?: AbortSignal) {
    if (!this.#open) return;
    await new Promise<void>((resolve) => {
      this.#waiting.push(resolve);
      signal?.addEventListener("abort", () => resolve(), { once: true });
    });
    signal?.throwIfAborted();
  }

  /** The same before a picture. Returns what the daemon has to know for it. */
  async clean(signal?: AbortSignal): Promise<{ marks?: Point[] }> {
    await this.gone(signal);
    const marks = this.#marks.splice(0);
    return marks.length ? { marks } : {};
  }

  #clear() {
    clearTimeout(this.#timer);
    this.#open = 0;
    this.#waiting.splice(0).forEach((resolve) => resolve());
  }
}
