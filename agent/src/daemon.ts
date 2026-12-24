// Client für stoopd: JSON-RPC 2.0 über den Unix-Socket, eine Zeile je Nachricht.
import { spawn } from "node:child_process";
import { closeSync, openSync } from "node:fs";
import { connect, type Socket } from "node:net";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

export const INVALID = -32602;
export const NO_SESSION = -32001;
export const KILLED = -32006;
export const CANCELLED = -32008;
export const BLOCKED = -32009;

export type Status = { state: "idle" | "busy" | "active" | "killed"; killed_by: string | null };
export type Shot = {
  mime: string;
  data: string;
  /** Der ganze Bildschirm. Darin zählen alle Koordinaten für den Daemon. */
  width: number;
  height: number;
  /** Das Bild, das kleiner sein kann. */
  image_width: number;
  image_height: number;
  calm: boolean;
  capture_ms: number;
  encode_ms: number;
};

/** Absage des Daemons. Bricht dagegen die Verbindung ab, ist es ein gewöhnlicher `Error`. */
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
    socket.on("error", () => {}); // Danach folgt immer `close`.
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
    this.#socket.end();
  }
}

/** Nimmt den laufenden Daemon. Läuft keiner, startet sie einen, der mit dem Agenten endet. */
export async function openDaemon(log: string): Promise<{ daemon: Daemon; close: () => void }> {
  const path = `${process.env.XDG_RUNTIME_DIR}/stoopd/daemon.sock`;
  const running = await Daemon.connect(path).catch(() => null);
  if (running) return { daemon: running, close: () => running.close() };

  // Aus dem Quellcode gestartet gilt der eigene Build, sonst der installierte.
  const source = import.meta.filename.endsWith(".ts");
  const binary = source ? join(import.meta.dirname, "../../target/release/stoopd") : "stoopd";
  const out = openSync(log, "w", 0o600);
  // Nicht `detached`: So erreicht Ctrl+C im Terminal den Daemon auch dann, wenn der Agent hängt.
  const child = spawn(binary, { stdio: ["ignore", "ignore", out] });
  closeSync(out);
  let missing = false;
  child.on("error", () => { missing = true; });
  for (let i = 0; i < 100 && child.exitCode === null && !missing; i++) {
    const daemon = await Daemon.connect(path).catch(() => null);
    if (daemon) return { daemon, close: () => (daemon.close(), child.kill()) };
    await sleep(30);
  }
  child.kill();
  if (missing) throw new Error(`stoopd is missing. Run this first: ${source ? "cargo build --release -p stoopd" : "cargo install stoopd"}`);
  throw new Error(`stoopd does not start, see ${log}`);
}
