import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { Providers } from "../src/providers.ts";

const NAMES = ["DEEPSEEK_API_KEY", "GEMINI_API_KEY", "GROQ_API_KEY", "STOOP_PROVIDER", "STOOP_PROFILE", "STOOP_CUSTOM_URL", "STOOP_CUSTOM_MODEL", "STOOP_CUSTOM_KEY"];

/** A file of its own and an environment without any keys. The real ones are never read. */
function setup(t: TestContext) {
  const dir = mkdtempSync(join(tmpdir(), "stoop-providers-")), file = join(dir, ".env"), old = { ...process.env };
  t.after(() => (rmSync(dir, { recursive: true }), process.env = old));
  for (const name of NAMES) delete process.env[name];
  return { file, write: (...lines: string[]) => writeFileSync(file, `${lines.join("\n")}\n`) };
}

test("der eigene Anbieter übernimmt neue Einträge mit der nächsten Aufgabe", async (t) => {
  const { file, write } = setup(t), providers = new Providers(file, true), seen: unknown[] = [];
  const server = createServer(async (req, res) => {
    let body = "";
    for await (const data of req) body += data;
    seen.push([req.url, JSON.parse(body).model, req.headers.authorization]);
    res.end('data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n');
  }).listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => (providers.close(), server.closeAllConnections(), server.close()));
  const url = `http://127.0.0.1:${(server.address() as AddressInfo).port}/v1`;
  const ask = () => providers.get("").provider.next({ system: "S", tools: [], turns: [{ role: "user", text: "x" }] }, new AbortController().signal);

  write("STOOP_PROVIDER=custom");
  assert.throws(() => providers.get(""), /STOOP_CUSTOM_URL is missing/);
  write("STOOP_PROVIDER=custom", `STOOP_CUSTOM_URL=${url}`);
  assert.throws(() => providers.get(""), /STOOP_CUSTOM_MODEL is missing/);
  write("STOOP_PROVIDER=custom", `STOOP_CUSTOM_URL=${url}`, "STOOP_CUSTOM_MODEL='llama 3'");
  assert.equal(providers.get("").choice, "custom");
  await ask();
  write("STOOP_PROVIDER=custom", `STOOP_CUSTOM_URL=${url}/chat/completions`, "STOOP_CUSTOM_MODEL=qwen", "STOOP_CUSTOM_KEY=k");
  await ask();
  assert.equal(providers.get(""), providers.get(""));
  assert.deepEqual(seen, [["/v1/chat/completions", "llama 3", undefined], ["/v1/chat/completions", "qwen", "Bearer k"]]);
  write("DEEPSEEK_API_KEY=x");
  assert.deepEqual([providers.get("").choice, process.env.STOOP_CUSTOM_KEY], ["deepseek", undefined]);
});

test("was das Kontrollzentrum speichert, gilt für seinen Agenten vor der Umgebung, für andere nicht", (t) => {
  const { file, write } = setup(t);
  // Like the .env of the source folder, which Node loads before the program starts.
  Object.assign(process.env, { STOOP_PROVIDER: "gemini", GEMINI_API_KEY: "alt", DEEPSEEK_API_KEY: "alt", GROQ_API_KEY: "alt" });
  write("STOOP_PROVIDER=deepseek", "DEEPSEEK_API_KEY=neu", "GEMINI_API_KEY=", "GROQ_API_KEY=neu");
  const now = () => [process.env.DEEPSEEK_API_KEY, process.env.GEMINI_API_KEY, process.env.GROQ_API_KEY];
  const terminal = new Providers(file);
  assert.deepEqual([terminal.get("").choice, ...now()], ["gemini", "alt", "alt", "alt"]);
  const worker = new Providers(file, true);
  // An empty entry replaces nothing.
  assert.deepEqual([worker.get("").choice, ...now()], ["deepseek", "neu", "alt", "alt"]);
  write("DEEPSEEK_API_KEY=neuer");
  assert.deepEqual([worker.get("").choice, ...now()], ["gemini", "neuer", "alt", "alt"]);
  // Once it is gone from the file, the environment counts again.
  rmSync(file);
  assert.deepEqual([worker.get("").choice, ...now()], ["gemini", "alt", "alt", "alt"]);
});
