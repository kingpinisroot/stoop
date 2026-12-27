// `stoop doctor` and `stoop providers`: what works on this computer and what is missing. Both only look, they never
// start a daemon, open a session or connect to a provider. A key is only ever "set" or "not set".
import { execFile } from "node:child_process";
import { accessSync, constants, existsSync, readdirSync, statSync } from "node:fs";
import { connect } from "node:net";
import { homedir } from "node:os";
import { delimiter, isAbsolute, join } from "node:path";
import { version } from "./cli.ts";
import type { Consents } from "./consent.ts";
import { report, type Said } from "./control.ts";
import { BINARY, INSTALL, socket } from "./daemon.ts";
import type { Described, Providers } from "./providers.ts";

type Result = "ok" | "warning" | "failed";
type Check = { name: string; result: Result; detail: string };

const NODE = 24;
const PORTAL = ["org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop"];

export async function doctor(providers: Providers, consents: Consents, json: boolean): Promise<Said> {
  const checks = await Promise.all([node(), desktop(), runtime(), portal("ScreenCast"), portal("RemoteDesktop"), pipewire(), daemon(), running(), launcher(), center(), speech(), hearing(), ...keys(providers, consents)]);
  const is_ready = checks.every(({ result }) => result !== "failed");
  if (json) return { text: JSON.stringify({ version: version(), ready: is_ready, checks }, null, 2), code: is_ready ? 0 : 1 };
  const width = Math.max(...checks.map(({ name }) => name.length));
  const lines = checks.map(({ name, result, detail }) => `${{ ok: "ok     ", warning: "warning", failed: "FAILED " }[result]}  ${name.padEnd(width)}  ${detail}`);
  const verdict = is_ready ? "stoop can start." : "stoop cannot start yet. Fix what is marked with FAILED.";
  return { text: [`stoop ${version()}`, "", ...lines, "", verdict].join("\n"), code: is_ready ? 0 : 1 };
}

export function providers(all: Providers, consents: Consents, json: boolean): Said {
  const found = all.describe(consents);
  if (json) return { text: JSON.stringify({ providers: found }, null, 2), code: 0 };
  const lines = found.flatMap(({ name, active, key, model, host, consent, problem }) => [
    `${active ? "*" : " "} ${name}`,
    `    key          ${key}`,
    ...(model ? [`    model        ${model}`] : []),
    ...(host ? [`    screenshots  go to ${host}${consent === "not needed" ? "" : consent === "given" ? ", you agreed" : ", you will be asked first"}`] : []),
    ...(problem ? [`    missing      ${problem}`] : []),
  ]);
  return { text: [...lines, "", "* is the one stoop uses in the terminal. For one task: stoop --provider <name> \"…\""].join("\n"), code: 0 };
}

const ok = (name: string, detail: string): Check => ({ name, result: "ok", detail });
const warning = (name: string, detail: string): Check => ({ name, result: "warning", detail });
const failed = (name: string, detail: string): Check => ({ name, result: "failed", detail });

function node(): Check {
  const { node } = process.versions;
  return Number(node.split(".")[0]) >= NODE ? ok("Node.js", node) : failed("Node.js", `${node}, but stoop needs ${NODE} or newer`);
}

async function desktop(): Promise<Check> {
  const { XDG_SESSION_TYPE: type, WAYLAND_DISPLAY, XDG_CURRENT_DESKTOP: name = "" } = process.env;
  const shell = (await output("gnome-shell", "--version")).trim();
  if (type !== "wayland" && !WAYLAND_DISPLAY) return failed("Desktop", `${type || "no desktop session"}. stoop needs GNOME on Wayland`);
  if (!name.split(":").includes("GNOME")) return warning("Desktop", `${name || "unknown"} on Wayland. stoop is only tested with GNOME`);
  return ok("Desktop", `${shell || "GNOME"} on Wayland`);
}

function runtime(): Check {
  const folder = process.env.XDG_RUNTIME_DIR;
  if (!folder) return failed("XDG_RUNTIME_DIR", "not set");
  const { mode, uid } = statSync(folder, { throwIfNoEntry: false }) ?? {};
  if (mode === undefined) return failed("XDG_RUNTIME_DIR", `${folder} does not exist`);
  return mode & 0o077 || uid !== process.getuid!() ? failed("XDG_RUNTIME_DIR", `${folder} is not private to you`) : ok("XDG_RUNTIME_DIR", folder);
}

async function portal(name: "ScreenCast" | "RemoteDesktop"): Promise<Check> {
  const found = await output("busctl", "--user", "--timeout=3", "get-property", ...PORTAL, `org.freedesktop.portal.${name}`, "version");
  const number = found.match(/^u (\d+)/)?.[1];
  return number ? ok(`Portal ${name}`, `version ${number}`) : failed(`Portal ${name}`, "does not answer. Is xdg-desktop-portal-gnome installed?");
}

async function pipewire(): Promise<Check> {
  const path = join(process.env.PIPEWIRE_RUNTIME_DIR || process.env.XDG_RUNTIME_DIR || "", process.env.PIPEWIRE_REMOTE || "pipewire-0");
  return await answers(path) ? ok("PipeWire", "running") : failed("PipeWire", `nobody answers at ${path}`);
}

function daemon(): Check {
  const path = find(BINARY);
  return path ? ok("stoopd", path) : failed("stoopd", `not found. Run: ${INSTALL}`);
}

async function running(): Promise<Check> {
  const name = "stoopd state";
  if (!process.env.XDG_RUNTIME_DIR) return failed(name, "XDG_RUNTIME_DIR is not set");
  const found = await report(socket()).catch((error: Error) => error);
  if (found instanceof Error) return failed(name, `${found.message}. Run: stoop kill`);
  const { state, killed_by, version: other } = found;
  if (state === "killed") return warning(name, `locked by the kill switch (${killed_by}). Run: stoop unlock`);
  if (state === "not running") return ok(name, "not running, it starts with the next task");
  return other === version() ? ok(name, state) : warning(name, `${state}, but version ${other ?? "unknown"} instead of ${version()}`);
}

/** Without this file, GNOME asks for permission every time. */
function launcher(): Check {
  const file = "applications/io.github.kingpinisroot.stoopd.desktop";
  const folders = [process.env.XDG_DATA_HOME || join(homedir(), ".local/share"), ...(process.env.XDG_DATA_DIRS || "/usr/local/share:/usr/share").split(delimiter)];
  const found = folders.map((folder) => join(folder, file)).find((path) => existsSync(path));
  return found ? ok("App ID", found) : warning("App ID", `no ${file}, so GNOME asks for permission every time. Run: stoop-ui install`);
}

function center(): Check {
  const path = find("stoop-ui");
  return path ? ok("Control center", path) : warning("Control center", "stoop-ui is not in the PATH. Only needed for voice and the floating orb");
}

function speech(): Check {
  const path = find("spd-say");
  return path ? ok("Read results", path) : warning("Read results", "spd-say is missing. Only needed to hear results: sudo apt install speech-dispatcher");
}

function hearing(): Check {
  const folder = process.env.STOOP_MODELS || join(process.env.XDG_DATA_HOME || join(homedir(), ".local/share"), "stoop/models");
  const models = existsSync(folder) ? readdirSync(folder).filter((name) => name.endsWith(".gguf")).sort() : [];
  return models.length ? ok("Speech models", models.join(", ")) : warning("Speech models", "none yet. Only needed for voice, the control center offers the download");
}

function keys(all: Providers, consents: Consents): Check[] {
  let found: Described[];
  try {
    found = all.describe(consents);
  } catch (error) {
    return [failed("Model provider", (error as Error).message)];
  }
  return found.map(({ name, active, key, host, consent, problem }) => {
    const label = `Provider ${name}`, used = active ? "active, " : "", detail = `${used}key ${key}`;
    if (problem) return active ? failed(label, `${detail}. ${problem}`) : ok(label, `not used, key ${key}`);
    return ok(label, `${detail}${consent === "not given" ? `, asks before the first screenshot goes to ${host}` : ""}`);
  });
}

function find(program: string): string | undefined {
  const paths = isAbsolute(program) ? [program] : (process.env.PATH ?? "").split(delimiter).filter(Boolean).map((folder) => join(folder, program));
  return paths.find((path) => {
    try {
      accessSync(path, constants.X_OK);
      return statSync(path).isFile();
    } catch {
      return false;
    }
  });
}

/** What a program prints, or nothing if it is missing, fails or takes too long. */
const output = (program: string, ...args: string[]) => new Promise<string>((resolve) => {
  const path = find(program);
  if (path) execFile(path, args, { timeout: 4000 }, (error, stdout) => resolve(error ? "" : stdout));
  else resolve("");
});

const answers = (path: string) => new Promise<boolean>((resolve) => {
  const client = connect(path, () => (client.destroy(), resolve(true)));
  client.setTimeout(1000, () => (client.destroy(), resolve(false))).on("error", () => resolve(false));
});
