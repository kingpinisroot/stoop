// MCP over stdio. Each line stands alone, so cancellation can overtake a waiting call.
import { createInterface } from "node:readline";
import { PROVIDERS, version } from "./cli.ts";
import type { Consents } from "./consent.ts";
import { jobs, toolFailure } from "./mcp-jobs.ts";
import type { Providers } from "./providers.ts";

const VERSIONS = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const empty = { type: "object", properties: {}, additionalProperties: false };
const nonempty = { type: "string", minLength: 1, pattern: "\\S" };
const byJob = { ...empty, properties: { job_id: { ...nonempty, description: "Exact ID returned by stoop_run_task." } } };
const tools = [
  {
    name: "stoop_run_task",
    description: "Control the GNOME desktop. One task at a time. Model tasks send screenshots to the selected provider after human consent. Instant commands need no key or screenshot. Human approvals and the hard guard remain in force. Never supply secrets.",
    inputSchema: {
      ...empty, required: ["task"],
      properties: {
        task: { ...nonempty, description: "A desktop task or instant command, e.g. scroll down." },
        access: { type: "string", enum: ["safe", "full"], default: "safe", description: "Safe asks before critical actions. Full reduces prompts, including for some shortcuts." },
        provider: { type: "string", enum: PROVIDERS, description: "Override the configured provider for this task." },
        turbo: { type: "boolean", description: "Use Gemini when true. Do not combine true with provider." },
        monitor: { oneOf: [{ type: "integer", minimum: 1, maximum: 99 }, { type: "string", const: "all" }], description: "Monitor from the left, or all monitors." },
        window: { type: "boolean", default: false, description: "Require a single shared window. Keys still go to the focused window." },
        wait: { type: "boolean", default: true, description: "Wait for the result, or return a job_id for polling and cancellation." },
      },
      not: { anyOf: [
        { required: ["monitor", "window"], properties: { window: { const: true } } },
        { required: ["provider", "turbo"], properties: { turbo: { const: true } } },
      ] },
    },
  },
  { name: "stoop_task_status", description: "Read the current or last task, steps and outcome without screenshots. An ID must match.", inputSchema: byJob },
  { name: "stoop_cancel_task", description: "Cancel the running task and release input and capture without locking stoopd. An ID must match.", inputSchema: byJob },
  { name: "stoop_kill", description: "Emergency stop for all stoopd input, including other clients. Locks stoopd. Only a human can unlock in the terminal or control center.", inputSchema: empty },
  { name: "stoop_status", description: "Read stoopd state and this server's current or last task without starting a session.", inputSchema: empty },
  { name: "stoop_providers", description: "Read providers, active selection, key presence and screenshot consent. Never returns credentials or connects to a provider.", inputSchema: empty },
];

type Fields = Record<string, unknown>;
type Id = string | number;
const object = (value: unknown): value is Fields => typeof value === "object" && !!value && !Array.isArray(value);
const string = (value: unknown): value is string => typeof value === "string" && !!value.trim();
const identifier = (value: unknown): value is Id => typeof value === "string" || Number.isSafeInteger(value);
const error = (id: Id | null, code: number, message: string) => ({ jsonrpc: "2.0", id, error: { code, message } });
const success = (id: Id, result: object) => ({ jsonrpc: "2.0", id, result });

function call(server: ReturnType<typeof jobs>, id: Id, { name, arguments: args = {} }: Fields) {
  const tool = tools.find((tool) => tool.name === name);
  if (!tool || !object(args) || Object.keys(args).some((key) => !Object.hasOwn(tool.inputSchema.properties, key))) return;
  const { task, access, provider, monitor, window, turbo, wait, job_id } = args;
  if (job_id !== undefined && !string(job_id)) return;
  switch (name) {
    case "stoop_run_task":
      if (!string(task) || access !== undefined && access !== "safe" && access !== "full"
        || provider !== undefined && (!string(provider) || !PROVIDERS.includes(provider))
        || monitor !== undefined && monitor !== "all" && (typeof monitor !== "number" || !Number.isInteger(monitor) || monitor < 1 || monitor > 99)
        || turbo !== undefined && typeof turbo !== "boolean" || window !== undefined && typeof window !== "boolean"
        || wait !== undefined && typeof wait !== "boolean" || window && monitor !== undefined || turbo && provider) return;
      return server.start({ task: task.trim(), access, provider, monitor, window, turbo, wait }, id);
    case "stoop_task_status": return server.status(job_id);
    case "stoop_cancel_task": return server.cancel(job_id);
    case "stoop_kill": return server.kill();
    case "stoop_status": return server.daemon();
    case "stoop_providers": return server.providers();
  }
}

export function protocol(server: ReturnType<typeof jobs>) {
  let negotiated: string | undefined, ready = false;
  async function handle(message: unknown) {
    if (!object(message) || message.jsonrpc !== "2.0" || !string(message.method)
      || "result" in message || "error" in message) return error(null, -32600, "Invalid Request");
    const { method, id, params = {} } = message;
    if (id === undefined) {
      // Notifications never execute tools, even if they look like tools/call.
      if (object(params)) {
        if (method === "notifications/initialized" && negotiated) ready = true;
        if (method === "notifications/cancelled") server.cancelRequest(params.requestId);
      }
      return;
    }
    if (!identifier(id)) return error(null, -32600, "Invalid Request");
    const invalid = error(id, -32602, "Invalid params");
    if (!object(params) || "_meta" in params && !object(params._meta)) return invalid;
    switch (method) {
      case "initialize": {
        const { protocolVersion, capabilities, clientInfo } = params;
        if (!string(protocolVersion) || !object(capabilities) || !object(clientInfo)
          || !string(clientInfo.name) || typeof clientInfo.version !== "string") return invalid;
        if (negotiated) return error(id, -32600, "Already initialized");
        negotiated = VERSIONS.includes(protocolVersion) ? protocolVersion : VERSIONS[0];
        return success(id, { protocolVersion: negotiated, capabilities: { tools: {} }, serverInfo: { name: "stoop", version: version() } });
      }
      case "ping": return success(id, {});
      case "tools/list":
      case "tools/call": {
        if (!ready) return error(id, -32600, "Initialize the MCP session first");
        if (method === "tools/list") return params.cursor === undefined ? success(id, { tools }) : invalid;
        try {
          const result = await call(server, id, params);
          return result ? success(id, result) : invalid;
        } catch {
          return success(id, toolFailure());
        }
      }
      default: return error(id, -32601, "Method not found");
    }
  }

  return async (line: string) => {
    let message: unknown;
    try {
      message = JSON.parse(line);
    } catch {
      return error(null, -32700, "Parse error");
    }
    // Only the March 2025 revision requires JSON-RPC batches.
    if (negotiated === "2025-03-26" && Array.isArray(message) && message.length) {
      const replies = (await Promise.all(message.map(handle))).filter(Boolean);
      return replies.length ? replies : undefined;
    }
    return handle(message);
  };
}

export async function mcp(providers: Providers, consents: Consents, yes: boolean): Promise<number> {
  const server = jobs(providers, consents, yes), receive = protocol(server);
  const lines = createInterface({ input: process.stdin, crlfDelay: Infinity });
  const pending = new Set<Promise<void>>();
  const signals = ["SIGINT", "SIGTERM", "SIGHUP"] as const;
  const stop = () => lines.close();
  const closed = new Promise<void>((resolve) => lines.once("close", resolve));
  for (const signal of signals) process.on(signal, stop);
  process.stdout.on("error", stop);
  lines.on("error", stop);
  lines.on("line", (line) => {
    const work = receive(line).then((reply) => {
      if (reply && process.stdout.writable) process.stdout.write(JSON.stringify(reply) + "\n");
    }).catch(stop).finally(() => pending.delete(work));
    pending.add(work);
  });
  await closed;
  process.stdin.destroy();
  await server.close();
  await Promise.all(pending);
  for (const signal of signals) process.off(signal, stop);
  return 0;
}
