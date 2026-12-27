// Client for stoopd: JSON-RPC 2.0 over the Unix socket, one line per message.
import { spawn } from "node:child_process";
import { closeSync, openSync } from "node:fs";
import { connect, type Socket } from "node:net";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

export const INVALID = -32602;
export const NO_SESSION = -32001;
export const KILLED = -32006;
export const BUSY = -32007;
export const CANCELLED = -32008;
export const BLOCKED = -32009;

export type Status = { state: "idle" | "busy" | "active" | "killed"; killed_by: string | null };
/** One of the shared screens: its area in the screenshot, and the one on the desktop in logical pixels. */
export type Monitor = { x: number; width: number; height: number; desktop: { x: number; y: number; width: number; height: number } | null };
/** The size of everything that is shared. A session without a picture may not know it. An old daemon does not name the
 * monitors. */
export type Session = { width: number | null; height: number | null; monitors?: Monitor[] };
export type Shot = {
  mime: string;
  data: string;
  /** The whole screen. All coordinates for the daemon are relative to it. */
  width: number;
  height: number;
  /** The picture, which may be smaller. */
  image_width: number;
  image_height: number;
  calm: boolean;
  capture_ms: number;
  encode_ms: number;
};

/** Refusal by the daemon. If the connection drops instead, it is a plain `Error`. */
export class RpcError extends Error {
  readonly code: number;
  constructor(code: number, message: string) {
    super(message);
    this.code = code;
  }
}

export class Daemon {
  #socket: Socket;
  #waiting = new Map<number, { resolve: (result: any) => void; reject: (error: Error) => void }>();
  #last = 0;

  constructor(socket: Socket) {
    this.#socket = socket;
    let rest = "";
    socket.setEncoding("utf8").on("data", (chunk: string) => {
      const lines = (rest + chunk).split("\n");
      rest = lines.pop()!;
      for (const line of lines) {
        const { id, result, error } = JSON.parse(line);
        const waiting = this.#waiting.get(id);
        this.#waiting.delete(id);
        if (error) waiting?.reject(new RpcError(error.code, error.message));
        else waiting?.resolve(result);
      }
    });
    socket.on("error", () => {}); // Always followed by `close`.
    socket.on("close", () => {
      for (const { reject } of this.#waiting.values()) reject(new Error("Lost the connection to stoopd"));
      this.#waiting.clear();
    });
  }

  static connect(path: string): Promise<Daemon> {
    return new Promise((resolve, reject) => {
      const socket = connect(path, () => resolve(new Daemon(socket)));
      socket.once("error", reject);
    });
  }

  call<T = unknown>(method: string, params: object = {}): Promise<T> {
    if (!this.#socket.writable) return Promise.reject(new Error("Lost the connection to stoopd"));
    const id = ++this.#last;
    this.#socket.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    return new Promise((resolve, reject) => this.#waiting.set(id, { resolve, reject }));
  }

  close() {
    if (!this.#socket.writable) return;
    this.#socket.end();
    // Drain any last reply, but never let a stalled RPC keep the agent alive.
    this.#socket.setTimeout(500, () => this.#socket.destroy());
  }
}

/** Where stoopd listens, only for the user of this desktop session. */
export function socket(): string {
  const { XDG_RUNTIME_DIR } = process.env;
  if (!XDG_RUNTIME_DIR) throw new Error("XDG_RUNTIME_DIR is not set, so there is no desktop session here.");
  return join(XDG_RUNTIME_DIR, "stoopd/daemon.sock");
}

/** When started from source, it uses its own build, otherwise the installed one. */
const is_source = import.meta.filename.endsWith(".ts");
export const BINARY = is_source ? join(import.meta.dirname, "../../target/release/stoopd") : "stoopd";
export const INSTALL = is_source ? "cargo build --release -p stoopd" : "cargo install stoopd";

/** Takes the running daemon. If none is running, it starts one that ends with the agent. */
export async function openDaemon(log: string, lifetime?: AbortSignal): Promise<{ daemon: Daemon; close: () => void }> {
  const path = socket();
  const running = await Daemon.connect(path).catch(() => null);
  if (running) return { daemon: running, close: () => running.close() };

  lifetime?.throwIfAborted();
  const out = openSync(log, "w", 0o600);
  // Not `detached`: this way Ctrl+C in the terminal reaches the daemon even when the agent hangs.
  const child = spawn(BINARY, { stdio: ["ignore", "ignore", out] });
  closeSync(out);
  // A long-lived server keeps its own daemon (and its kill-switch lock) across tasks.
  const stop = () => child.kill();
  lifetime?.addEventListener("abort", stop, { once: true });
  child.once("exit", () => lifetime?.removeEventListener("abort", stop));
  let missing = false;
  child.on("error", () => { missing = true; });
  for (let i = 0; i < 600 && child.exitCode === null && !child.signalCode && !missing && !lifetime?.aborted; i++) {
    const daemon = await Daemon.connect(path).catch(() => null);
    if (daemon) {
      const close = () => {
        daemon.close();
        if (!lifetime) stop();
      };
      return { daemon, close };
    }
    await sleep(5);
  }
  lifetime?.removeEventListener("abort", stop);
  stop();
  if (missing) throw new Error(`stoopd is missing. Run this first: ${INSTALL}`);
  throw new Error(`stoopd does not start, see ${log}`);
}
