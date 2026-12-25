// The other sides of the agent for the tests: a daemon and a model.
import { once } from "node:events";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import type { TestContext } from "node:test";
import { Daemon } from "../src/daemon.ts";
import type { Call, Provider, Reply, Request } from "../src/provider.ts";

export type Handler = (params: any) => object | Promise<object>;
export const fail = (code: number, message = "nein"): never => { throw { code, message }; };

/** A fake daemon behind a real socket. `handlers` replace single answers. */
export async function daemon(t: TestContext, handlers: Record<string, Handler> = {}) {
  const calls: { method: string; params: any }[] = [];
  const sockets: Socket[] = [];
  let shots = 0;
  const answer: Record<string, Handler> = {
    "session.start": () => ({}), "session.stop": () => ({}), "input.pointer": () => ({ input_ms: 1 }), "input.key": () => ({ input_ms: 1 }),
    "input.text": () => ({ delivered: true }), "safety.confirm": () => ({ allowed: true, changed: false }),
    "capture.screenshot": () => ({ mime: "image/jpeg", data: `Bild${++shots}`, width: 1600, height: 900, image_width: 1600, image_height: 900, calm: true, capture_ms: 1, encode_ms: 1 }),
    ...handlers,
  };
  const dir = mkdtempSync(join(tmpdir(), "stoop-test-"));
  const server = createServer((socket) => {
    sockets.push(socket);
    createInterface({ input: socket }).on("line", async (line) => {
      const { id, method, params } = JSON.parse(line);
      calls.push({ method, params });
      try {
        socket.write(`${JSON.stringify({ jsonrpc: "2.0", id, result: await answer[method](params) })}\n`);
      } catch (error) {
        socket.write(`${JSON.stringify({ jsonrpc: "2.0", id, error })}\n`);
      }
    });
  }).listen(join(dir, "s"));
  await once(server, "listening");
  t.after(() => (sockets.forEach((socket) => socket.destroy()), server.close(), rmSync(dir, { recursive: true })));
  const connect = () => Daemon.connect(join(dir, "s"));
  return { daemon: await connect(), connect, calls, sockets, inputs: () => calls.filter(({ method }) => method.startsWith("input.")).map(({ method }) => method) };
}

export const reply = (text: string, ...calls: [string, object][]): Reply => ({
  text, calls: calls.map(([name, args], i): Call => ({ id: `${text}-${i}`, name, args })), raw: { raw: text },
  ttft_ms: 1, total_ms: 2, tokens: { input: 1, cached: 0, output: 1 },
});

/** A model following a script. It remembers what it got to see. */
export function script(...replies: Reply[]) {
  const seen: Request["turns"][] = [];
  const provider: Provider = { next: async ({ turns }) => (seen.push(structuredClone(turns)), replies[seen.length - 1]) };
  return { provider, seen };
}
