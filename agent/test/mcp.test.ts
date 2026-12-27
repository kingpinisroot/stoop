import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { createServer as http, type ServerResponse } from "node:http";
import { createServer, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test, type TestContext } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { version } from "../src/cli.ts";
import { Consents } from "../src/consent.ts";
import { BLOCKED, KILLED } from "../src/daemon.ts";
import { jobs } from "../src/mcp-jobs.ts";
import { protocol } from "../src/mcp.ts";
import { Providers } from "../src/providers.ts";

const hello = (protocolVersion = "2025-03-26") => ({ protocolVersion, capabilities: {}, clientInfo: { name: "test", version: "1" } });
const request = (id: number | string | undefined, method: string, params?: object) => ({ jsonrpc: "2.0", id, method, params });
const scratch = (t: TestContext) => {
  const dir = mkdtempSync(join(tmpdir(), "stoop-mcp-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
};

test("protocol negotiation, notifications, batches and JSON-RPC error codes", async (t) => {
  const dir = scratch(t);
  const server = jobs(new Providers(join(dir, ".env")), new Consents(join(dir, "consent")), false);
  t.after(() => server.close());
  for (const wanted of ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25", "unknown"]) {
    const receive = protocol(server);
    const send = async (value: unknown): Promise<any> => receive(JSON.stringify(value));
    assert.deepEqual(await receive("{"), { jsonrpc: "2.0", id: null, error: { code: -32700, message: "Parse error" } });
    for (const invalid of [null, [], 1, {}, { id: 1, method: "ping" }, { ...request(1, "ping"), id: null }, request(1.5, "ping")]) {
      assert.equal((await send(invalid)).error.code, -32600);
    }
    assert.equal((await send(request(0, "initialize", {}))).error.code, -32602);
    assert.deepEqual((await send(request("init", "initialize", hello(wanted)))).result, {
      capabilities: { tools: {} }, protocolVersion: wanted === "unknown" ? "2025-11-25" : wanted, serverInfo: { name: "stoop", version: version() },
    });
    assert.equal((await send(request(1, "tools/list"))).error.code, -32600);
    assert.equal(await send(request(undefined, "notifications/initialized")), undefined);
    assert.equal(await send(request(undefined, "tools/call", { name: "stoop_run_task", arguments: { task: "scroll down" } })), undefined);
    assert.equal((await send(request(2, "unknown"))).error.code, -32601);
    assert.deepEqual(await send(request(3, "ping")), { jsonrpc: "2.0", id: 3, result: {} });
    if (wanted === "2025-03-26") {
      assert.deepEqual(await send([request(undefined, "notice"), request(4, "ping")]), [{ jsonrpc: "2.0", id: 4, result: {} }]);
    }
    assert.equal((await send(request(5, "tools/call", { name: "stoop_task_status" }))).result.isError, true);
  }
  assert.deepEqual(readdirSync(dir), []);
});

const SECRET = "fake-api-key-DONT-LEAK-123456";
const SCREEN = "VEhJU19JU19BX1NDUkVFTg==";
async function until(condition: () => boolean) {
  for (let i = 0; i < 500 && !condition(); i++) await sleep(5);
  assert.ok(condition(), "Timed out waiting for the fake peer.");
}

type Options = { yes?: boolean; env?: NodeJS.ProcessEnv; answers?: Record<string, object | null>; offline?: boolean };

/** A real stdio client and Unix socket. A null answer leaves that RPC pending until disconnect. */
async function client(t: TestContext, { yes, env, answers = {}, offline }: Options = {}) {
  const dir = scratch(t), calls: string[] = [], sessions: object[] = [], sockets = new Set<Socket>();
  let locked = false;
  const defaults: Record<string, object> = {
    "session.start": { width: 1600, height: 900 },
    "capture.screenshot": { mime: "image/png", data: SCREEN, width: 1600, height: 900, image_width: 800, image_height: 450, capture_ms: 4, encode_ms: 1 },
  };
  if (!offline) {
    mkdirSync(join(dir, "stoopd"));
    const daemon = createServer((socket) => {
      sockets.add(socket);
      socket.on("close", () => sockets.delete(socket));
      createInterface({ input: socket }).on("line", (line) => {
        const { method, params, id } = JSON.parse(line);
        calls.push(method);
        if (method === "session.start") sessions.push(params);
        if (method === "safety.kill") locked = true;
        const answer = method === "daemon.hello" ? { state: locked ? "killed" : "idle", killed_by: null }
          : locked && method === "session.start" ? { code: KILLED, message: "locked" }
          : method in answers ? answers[method] : defaults[method] ?? {};
        if (answer === null) return;
        const body = "code" in answer ? { error: answer } : { result: answer };
        socket.write(JSON.stringify({ jsonrpc: "2.0", id, ...body }) + "\n");
      });
    }).listen(join(dir, "stoopd/daemon.sock"));
    await once(daemon, "listening");
    t.after(() => {
      sockets.forEach((socket) => socket.destroy());
      daemon.close();
    });
  }
  const child = spawn(process.execPath, [join(import.meta.dirname, "../src/main.ts"), "mcp", ...(yes ? ["--yes"] : [])], {
    env: { HOME: dir, XDG_CONFIG_HOME: dir, XDG_STATE_HOME: dir, XDG_RUNTIME_DIR: dir, ...env },
    stdio: "pipe",
  });
  const exit = once(child, "close");
  t.after(async () => {
    if (child.exitCode === null && !child.signalCode) child.kill("SIGKILL");
    await exit;
  });
  let id = 0, errors = "";
  child.stderr.setEncoding("utf8").on("data", (chunk) => errors += chunk);
  const pending = new Map<number, (reply: any) => void>();
  createInterface({ input: child.stdout }).on("line", (line) => {
    assert.ok(!line.includes(SECRET) && !line.includes(SCREEN));
    const reply = JSON.parse(line);
    assert.equal(reply.jsonrpc, "2.0");
    assert.ok(pending.has(reply.id), "Unsolicited output on stdout");
    pending.get(reply.id)!(reply);
    pending.delete(reply.id);
  });
  const rpc = (method: string, params?: object) => new Promise<any>((resolve) => {
    pending.set(++id, resolve);
    child.stdin.write(JSON.stringify(request(id, method, params)) + "\n");
  });
  const notify = (method: string, params?: object) => child.stdin.write(JSON.stringify(request(undefined, method, params)) + "\n");
  const tool = async (name: string, args: object = {}, isError = false) => {
    const { result, error } = await rpc("tools/call", { name, arguments: args });
    assert.equal(error, undefined);
    assert.equal(result.isError, isError, JSON.stringify(result));
    assert.deepEqual(result.content, [{ type: "text", text: JSON.stringify(result.structuredContent) }]);
    return result.structuredContent;
  };
  const end = async (signal?: NodeJS.Signals) => {
    if (signal) child.kill(signal);
    else child.stdin.end();
    assert.deepEqual(await exit, [0, null]);
    assert.equal(errors, "");
    assert.equal(pending.size, 0);
    await until(() => !sockets.size);
    if (existsSync(join(dir, "stoop"))) assert.ok(!readdirSync(join(dir, "stoop")).some((file) => file.endsWith(".jsonl")));
  };
  assert.equal((await rpc("initialize", hello())).result.serverInfo.name, "stoop");
  notify("notifications/initialized");
  assert.deepEqual((await rpc("ping")).result, {});
  return { dir, rpc, tool, end, calls, sessions, notify, id: () => id };
}

test("stdio catalog and strict validation reject unsafe options, notifications and unlock", { timeout: 10000 }, async (t) => {
  const c = await client(t, { offline: true });
  const { tools } = (await c.rpc("tools/list")).result;
  assert.deepEqual(tools.map((tool: any) => tool.name).sort(), ["stoop_cancel_task", "stoop_kill", "stoop_providers", "stoop_run_task", "stoop_status", "stoop_task_status"]);
  assert.ok(tools.every((tool: any) => tool.inputSchema.additionalProperties === false && tool.description));
  const run = tools.find((tool: any) => tool.name === "stoop_run_task").inputSchema;
  assert.deepEqual([run.required, run.properties.access.default, run.properties.wait.default], [["task"], "safe", true]);
  const invalid = async (name: string, args: unknown) => assert.equal((await c.rpc("tools/call", { name, arguments: args })).error.code, -32602);
  for (const args of [null, [], {}, { task: "   " }, { task: 1 }]) await invalid("stoop_run_task", args);
  for (const bad of [{ access: "root" }, { provider: "unknown" }, { turbo: true, provider: "custom" }, { turbo: 1 }, { yes: true }, { consent: true },
    { window: true, monitor: "all" }, { window: "yes" }, { wait: null }, ...[0, -1, 1.5, "1", false, 100].map((monitor) => ({ monitor }))]) {
    await invalid("stoop_run_task", { task: "test", ...bad });
  }
  for (const name of ["stoop_task_status", "stoop_cancel_task"]) {
    await invalid(name, { job_id: " " });
    await invalid(name, { job_id: 1 });
  }
  for (const name of ["stoop_providers", "stoop_status", "stoop_kill"]) await invalid(name, { unknown: true });
  await invalid("stoop_unlock", {});
  assert.deepEqual(await c.tool("stoop_status"), { state: "not running", job: null });
  await c.end();
});

test("keyless instant commands, safety.confirm despite --yes, hard guard even with full access", { timeout: 10000 }, async (t) => {
  const c = await client(t, { yes: true, answers: {
    "safety.confirm": { allowed: false, changed: false },
    "input.key": { code: BLOCKED, message: "Blocked by the hard guard." },
  } });
  const missing = await c.tool("stoop_run_task", { task: "Open files", wait: false }, true);
  assert.deepEqual([missing.provider, missing.state], ["deepseek", "error"]);
  assert.match(missing.error, /No API key/);
  assert.deepEqual(c.calls, []);
  const job = await c.tool("stoop_run_task", { task: "scroll down", monitor: 2, wait: true });
  assert.deepEqual([job.access, job.state, job.provider, job.outcome.text], ["safe", "done", "instant", "Scrolled down."]);
  assert.deepEqual([job.steps[0].step, job.steps[0].actions, job.tokens], [1, [{ label: "Scroll down 5x", result: "Done." }], { input: 0, output: 0, cached: 0 }]);
  assert.ok(job.steps[0].total_ms >= 0 && job.total_ms >= job.steps[0].total_ms);
  assert.deepEqual(await c.tool("stoop_task_status", { job_id: job.job_id }), job);
  assert.deepEqual(await c.tool("stoop_status"), { state: "ready", job });
  const no = await c.tool("stoop_run_task", { task: "press delete", window: true }, true);
  assert.equal(no.state, "stopped");
  assert.match(no.outcome.text, /declined/);
  const guard = await c.tool("stoop_run_task", { task: "paste", access: "full", monitor: "all" }, true);
  assert.match(guard.outcome.text, /hard guard/);
  assert.equal(guard.state, "stopped");
  assert.deepEqual(c.sessions, [{ monitor: 2 }, { window: true }, { monitor: "all" }]);
  assert.deepEqual(c.calls, ["session.start", "input.pointer", "session.stop", "daemon.hello", "session.start", "safety.confirm", "session.stop", "session.start", "input.key", "session.stop"]);
  await c.tool("stoop_task_status", { job_id: job.job_id }, true);
  await c.tool("stoop_cancel_task", {}, true);
  assert.ok(!existsSync(join(c.dir, "stoop/consent.json")));
  await c.end();
});

test("remote consent fails before session or network, --yes records only the selected host", { timeout: 10000 }, async (t) => {
  // Disable preconnect. The locked daemon stops the run before a network request is possible.
  const env = { GEMINI_API_KEY: SECRET, NODE_USE_ENV_PROXY: "1" };
  const c = await client(t, { env });
  const recipient = { provider: "gemini", host: "generativelanguage.googleapis.com" };
  const denied = await c.tool("stoop_run_task", { task: "Read this", turbo: true, wait: false }, true);
  assert.deepEqual(denied.consent_required, recipient);
  assert.match(denied.error, /generativelanguage\.googleapis\.com.*gemini/);
  assert.deepEqual(await c.tool("stoop_task_status"), denied);
  assert.equal(denied.state, "error");
  assert.deepEqual(c.calls, []);
  const info = await c.tool("stoop_providers");
  assert.equal(info.active, "deepseek");
  assert.deepEqual(info.providers.map((p: any) => p.key), ["not set", "set", "not set"]);
  assert.equal(info.providers[1].consent, "not given");
  assert.equal((await c.tool("stoop_run_task", { task: "reload" })).provider, "instant");
  await c.end();
  const allowed = await client(t, { env, yes: true, answers: { "session.start": { code: KILLED, message: SECRET } } });
  assert.equal((await allowed.tool("stoop_run_task", { task: "Read this", provider: "gemini" }, true)).state, "killed");
  assert.deepEqual(allowed.calls, ["session.start"]);
  assert.equal((await allowed.tool("stoop_providers")).providers[1].consent, "given");
  const { allowed: grants } = JSON.parse(readFileSync(join(allowed.dir, "stoop/consent.json"), "utf8"));
  assert.deepEqual(grants, [{ ...recipient, at: grants[0].at }]);
  await allowed.end();
});

/** An OpenAI-compatible provider on loopback. The test decides when each request ends. */
async function model(t: TestContext) {
  const requests: string[] = [], responses: ServerResponse[] = [];
  const server = http(async (req, res) => {
    let body = "";
    for await (const chunk of req) body += chunk;
    requests.push(body);
    responses.push(res);
  }).listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  const { port } = server.address() as { port: number };
  const env = { STOOP_CUSTOM_URL: `http://127.0.0.1:${port}/v1`, STOOP_CUSTOM_MODEL: "test", STOOP_CUSTOM_KEY: SECRET, STOOP_PROVIDER: "custom" };
  const reply = async (index: number, content: string, click = false) => {
    await until(() => !!responses[index]);
    const args = { target: "Button", x: 10, y: 20, critical: false };
    const tool_calls = click ? [{ id: "c", function: { name: "click", arguments: JSON.stringify(args) } }] : undefined;
    const packet = {
      choices: [{ delta: { content, tool_calls }, finish_reason: click ? "tool_calls" : "stop" }],
      usage: { prompt_tokens: 10, prompt_cache_hit_tokens: 3, completion_tokens: 4 },
    };
    responses[index].end("data: " + JSON.stringify(packet) + "\n\ndata: [DONE]\n\n");
  };
  return { env, requests, responses, reply };
}

test("background job reports phases, rejects duplicate starts and returns compact results and token totals", { timeout: 10000 }, async (t) => {
  const m = await model(t), c = await client(t, { env: m.env });
  const start = await c.tool("stoop_run_task", { task: "What do you see?", wait: false });
  assert.equal(start.state, "running");
  const { job_id } = start;
  assert.ok(job_id);
  await until(() => m.requests.length === 1);
  assert.ok(m.requests[0].includes(SCREEN));
  const status = await c.tool("stoop_task_status", { job_id });
  assert.deepEqual([status.state, status.phase, status.task, status.provider], ["running", "thinking", "What do you see?", "custom"]);
  assert.equal((await c.tool("stoop_run_task", { task: "reload" }, true)).job_id, job_id);
  await c.tool("stoop_cancel_task", { job_id: "stale" }, true);
  assert.ok(!c.calls.includes("safety.cancel"));
  await m.reply(0, "One window.");
  let done = status;
  for (let i = 0; i < 100 && done.state === "running"; i++) {
    await sleep(5);
    done = await c.tool("stoop_task_status", { job_id });
  }
  assert.equal(done.state, "done");
  assert.deepEqual(done.outcome, { done: true, text: "One window." });
  assert.deepEqual(done.tokens, { input: 10, cached: 3, output: 4 });
  assert.deepEqual(done.steps, [{ step: 1, total_ms: done.steps[0].total_ms, tokens: done.tokens, actions: [] }]);
  assert.deepEqual(c.calls, ["session.start", "capture.screenshot", "session.stop"]);
  const bad = c.tool("stoop_run_task", { task: "Check model" }, true);
  await until(() => m.responses.length === 2);
  m.responses[1].writeHead(401).end("Bearer " + SECRET + " private-error-body");
  const error = await bad;
  assert.equal(error.state, "error");
  assert.doesNotMatch(JSON.stringify(error), /private-error-body|DONT-LEAK/);
  const echo = c.tool("stoop_run_task", { task: "What do you see?", wait: true });
  await m.reply(2, "Visible " + SECRET + " data:image/png;base64," + SCREEN);
  assert.match((await echo).outcome.text, /\[redacted\].*\[image\]/);
  await c.end();
});

test("synchronous model task uses the loop's strategy change and anti-loop stop", { timeout: 10000 }, async (t) => {
  const m = await model(t), c = await client(t, { env: m.env });
  const run = c.tool("stoop_run_task", { task: "Open the files", provider: "custom" }, true);
  for (let i = 0; i < 4; i++) await m.reply(i, "Trying", true);
  const job = await run;
  assert.match(m.requests[2], /Change your strategy now/);
  assert.match(job.outcome.text, /Gave up after 4 steps/);
  assert.equal(job.state, "stopped");
  assert.equal(job.steps.length, 4);
  assert.deepEqual(job.tokens, { input: 40, output: 16, cached: 12 });
  assert.equal(c.calls.filter((name) => name === "input.pointer").length, 4);
  await c.end();
});

test("cancel interrupts an outstanding approval, including a synchronous tools/call, and permits a fresh task", { timeout: 10000 }, async (t) => {
  const c = await client(t, { answers: { "safety.confirm": null } });
  const waiting = c.tool("stoop_run_task", { task: "press delete" }, true);
  await until(() => c.calls.includes("safety.confirm"));
  const { job_id, phase } = await c.tool("stoop_task_status");
  assert.equal(phase, "asking");
  const cancelled = await c.tool("stoop_cancel_task", { job_id });
  assert.deepEqual(await waiting, cancelled);
  assert.equal(cancelled.state, "cancelled");
  assert.deepEqual(c.calls, ["session.start", "safety.confirm", "safety.cancel"]);
  assert.equal((await c.tool("stoop_run_task", { task: "reload" })).state, "done");
  const again = c.tool("stoop_run_task", { task: "press delete" }, true);
  const requestId = c.id();
  await until(() => c.calls.at(-1) === "safety.confirm");
  c.notify("notifications/cancelled", { requestId });
  assert.equal((await again).state, "cancelled");
  assert.equal(c.calls.at(-1), "safety.cancel");
  await c.end();
});

test("background cancellation reports an unconfirmed release when the daemon refuses", { timeout: 10000 }, async (t) => {
  const c = await client(t, { answers: { "session.start": null, "safety.cancel": { code: -32601, message: SECRET } } });
  const { job_id } = await c.tool("stoop_run_task", { task: "reload", wait: false });
  await until(() => c.calls.includes("session.start"));
  const stopped = await c.tool("stoop_cancel_task", {}, true);
  assert.match(stopped.error, /did not confirm/);
  assert.equal((await c.tool("stoop_task_status", { job_id })).state, "cancelled");
  assert.deepEqual(c.calls, ["session.start", "safety.cancel"]);
  await c.end();
});

test("kill stops the model and locks subsequent jobs without reset", { timeout: 10000 }, async (t) => {
  const m = await model(t), c = await client(t, { env: m.env });
  const { job_id } = await c.tool("stoop_run_task", { task: "Read this", wait: false });
  await until(() => m.responses.length === 1);
  const stopped = await c.tool("stoop_kill");
  assert.deepEqual([stopped.job.job_id, stopped.job.state], [job_id, "killed"]);
  assert.ok(c.calls.includes("safety.kill"));
  assert.equal((await c.tool("stoop_status")).state, "killed");
  assert.equal((await c.tool("stoop_run_task", { task: "reload" }, true)).state, "killed");
  assert.ok(!c.calls.includes("daemon.reset") && !c.calls.includes("input.key"));
  await until(() => m.responses[0].destroyed);
  await c.end();
});

for (const signal of [undefined, "SIGINT", "SIGTERM", "SIGHUP"] as const) {
  test(`${signal ?? "EOF"} cancels the active job and closes daemon and provider sockets`, { timeout: 10000 }, async (t) => {
    const m = await model(t), c = await client(t, { env: m.env });
    await c.tool("stoop_run_task", { task: "Read this", wait: false });
    await until(() => m.responses.length === 1);
    await c.end(signal);
    assert.ok(c.calls.includes("safety.cancel"));
    assert.ok(!c.calls.includes("safety.kill"));
    await until(() => m.responses[0].destroyed);
  });
}
