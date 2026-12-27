// `stoop status`, `stoop unlock` and `stoop kill`: talking to a stoopd that is already running. None of them starts one.
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { Daemon, socket, type Status } from "./daemon.ts";

/** What is said in the terminal, and the exit code. */
export type Said = { text: string; code: number };
export type Report = { state: "ready" | "busy" | "killed" | "not running"; killed_by: string | null; version: string | null };

/** The kill switch has to work even if the daemon hangs, so nothing waits longer than this for an answer. */
const PATIENCE = 1000;

export async function report(path = socket()): Promise<Report> {
  const daemon = await Daemon.connect(path).catch(() => null);
  if (!daemon) return { state: "not running", killed_by: null, version: null };
  try {
    const { state, killed_by, version } = await within(daemon.call<Status & { version?: string }>("daemon.hello"));
    return { state: state === "killed" ? "killed" : state === "idle" ? "ready" : "busy", killed_by, version: version ?? null };
  } finally {
    daemon.close();
  }
}

export async function status(json: boolean, path?: string): Promise<Said> {
  const found = await report(path), { state, killed_by } = found;
  const text = state === "killed" ? `killed (${killed_by}). Run "stoop unlock" to lift the lock.` : state === "not running" ? `${state}. It starts by itself with the next task.` : state;
  return { text: json ? JSON.stringify(found) : text, code: state === "ready" || state === "busy" ? 0 : 1 };
}

/** `agrees` asks a human. Without one, the lock stays. */
export async function unlock(agrees?: (question: string) => Promise<boolean>, path = socket()): Promise<Said> {
  const daemon = await Daemon.connect(path).catch(() => null);
  if (!daemon) return { text: "stoopd is not running, so there is no lock.", code: 0 };
  try {
    const { state, killed_by } = await within(daemon.call<Status>("daemon.hello"));
    if (state !== "killed") return { text: "stoopd is not locked.", code: 0 };
    if (!agrees) return { text: `stoopd is locked by the kill switch (${killed_by}). Run "stoop unlock" in a terminal, a human has to confirm it.`, code: 1 };
    if (!await agrees(`The kill switch was used (${killed_by}) and stoopd is locked. Unlock it?`)) return { text: "Still locked.", code: 1 };
    await within(daemon.call("daemon.reset"));
    return { text: "Unlocked. The next task may start.", code: 0 };
  } finally {
    daemon.close();
  }
}

/** A separate connection can interrupt even a pending approval on the task socket. */
export async function cancel(path = socket()) {
  const daemon = await Daemon.connect(path);
  try {
    await within(daemon.call("safety.cancel"));
  } finally {
    daemon.close();
  }
}

/** Asks the daemon to stop. If it does not answer, its signal does the same without the socket. */
export async function kill(path = socket(), processes = "/proc"): Promise<Said> {
  const daemon = await Daemon.connect(path).catch(() => null);
  if (daemon) {
    try {
      await within(daemon.call("safety.kill"));
      return { text: "Kill switch: all input has stopped and stoopd is locked. \"stoop unlock\" lifts the lock.", code: 0 };
    } catch {
      // It hangs or the connection broke. The signal is left.
    } finally {
      daemon.close();
    }
  }
  const pids = daemons(processes);
  for (const pid of pids) process.kill(pid, "SIGUSR1");
  if (pids.length) return { text: `Kill switch: stoopd did not answer, so it got the signal SIGUSR1 (process ${pids.join(", ")}).`, code: 0 };
  return { text: "stoopd is not running, so nothing can act on the desktop.", code: 0 };
}

/** Every stoopd of this user and this desktop session. */
function daemons(processes: string): number[] {
  return readdirSync(processes).filter((name) => /^\d+$/.test(name)).filter((pid) => {
    try {
      const folder = join(processes, pid);
      if (statSync(folder).uid !== process.getuid!() || readFileSync(join(folder, "comm"), "utf8").trim() !== "stoopd") return false;
      // Another desktop session of the same user has its own daemon, and its own kill switch.
      const runtime = readFileSync(join(folder, "environ"), "utf8").split("\0").find((entry) => entry.startsWith("XDG_RUNTIME_DIR="));
      return !runtime || runtime === `XDG_RUNTIME_DIR=${process.env.XDG_RUNTIME_DIR}`;
    } catch {
      return false; // It just ended.
    }
  }).map(Number);
}

async function within<T>(answer: Promise<T>): Promise<T> {
  const late = new AbortController();
  try {
    return await Promise.race([answer, sleep(PATIENCE, undefined, { signal: late.signal }).then(() => { throw new Error("stoopd does not answer"); })]);
  } finally {
    late.abort();
  }
}
