import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer, type ServerResponse } from "node:http";
import { createServer as createSecureServer } from "node:https";
import { createServer as createPlainServer, type AddressInfo, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { suite, test, type TestContext } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import type { TLSSocket } from "node:tls";
import type { Connection } from "../src/chat.ts";
import { Custom } from "../src/custom.ts";
import { DeepSeek } from "../src/deepseek.ts";
import { Gemini } from "../src/gemini.ts";
import { run } from "../src/loop.ts";
import type { Pace } from "../src/pace.ts";
import { Busy, type Provider, type Request } from "../src/provider.ts";
import { daemon } from "./fake.ts";

const REQUEST: Request = {
  system: "S", tools: [{ name: "click", description: "d", parameters: { type: "object", properties: { x: { type: "integer" } }, required: ["x"] } }],
  turns: [
    { role: "user", text: "Task: x" },
    { role: "assistant", raw: { role: "assistant", content: "Ich klicke.", tool_calls: [{ id: "a" }] } },
    { role: "tool", id: "a", text: "Done.", image: { mime: "image/jpeg", data: "QUJD" } },
  ],
};
const USAGE = { prompt_tokens: 1300, prompt_cache_hit_tokens: 1024, completion_tokens: 30 };
const chunk = (delta: object, finish_reason: string | null = null) =>
  `data: ${JSON.stringify({ choices: [{ delta, finish_reason }], usage: finish_reason ? USAGE : null })}\n\n`;
const part = (index: number, id: string | undefined, name: string | undefined, args: string) =>
  chunk({ tool_calls: [{ index, id, function: { name, arguments: args } }] });

/** Starts a server that answers the requests one after another with `answers`. */
async function serve(t: TestContext, answers: ((res: ServerResponse) => void)[], more: Connection = {}, Kind: new (key: string, more: Connection) => Provider = DeepSeek, key = "geheim") {
  const seen: { body: any; key?: string }[] = [], sockets: Socket[] = [];
  const server = createServer(async (req, res) => {
    let body = "";
    for await (const data of req) body += data;
    seen.push({ body: JSON.parse(body), key: req.headers.authorization });
    answers[seen.length - 1](res);
  }).on("connection", (socket: Socket) => sockets.push(socket)).listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => (server.closeAllConnections(), server.close()));
  const base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`, provider = new Kind(key, { base, ...more });
  return { base, seen, sockets, provider: provider as Provider & Required<Pick<Provider, "preconnect" | "close">>, next: (signal = new AbortController().signal) => provider.next(REQUEST, signal) };
}
const send = (...chunks: string[]) => (res: ServerResponse) => {
  // Split at awkward places on purpose, that is also how it comes from the network.
  const all = Buffer.from(`: keep-alive\n\n${chunks.join("")}data: [DONE]\n\n`);
  for (let i = 0; i < all.length; i += 37) res.write(all.subarray(i, i + 37));
  res.end();
};
const status = (code: number, body = '{"error":{"message":"nein"}}') => (res: ServerResponse) => res.writeHead(code).end(body);

suite("DeepSeek", { concurrency: true }, () => {
  test("setzt Text und mehrere Aufrufe aus Bruchstücken zusammen", async (t) => {
    const { seen, next } = await serve(t, [send(
      chunk({ role: "assistant", content: "" }), chunk({ content: "Ich fülle " }), chunk({ content: "Größe 😀 aus." }),
      part(0, "a", "click", '{"x":1'), part(0, undefined, undefined, ',"y":2}'), part(1, "b", "key", '{"keys":"Tab"}'), chunk({ content: "" }, "tool_calls"),
    )]);
    const reply = await next();
    assert.equal(reply.text, "Ich fülle Größe 😀 aus.");
    assert.deepEqual(reply.calls, [{ id: "a", name: "click", args: { x: 1, y: 2 } }, { id: "b", name: "key", args: { keys: "Tab" } }]);
    assert.deepEqual(reply.tokens, { input: 1300, cached: 1024, output: 30 });
    assert.ok(reply.ttft_ms > 0 && reply.ttft_ms <= reply.total_ms);
    assert.deepEqual((reply.raw as any).tool_calls[0], { id: "a", type: "function", function: { name: "click", arguments: '{"x":1,"y":2}' } });

    const { body, key } = seen[0];
    assert.equal(key, "Bearer geheim");
    assert.deepEqual([body.thinking, body.temperature, body.stream], [{ type: "disabled" }, 0, true]);
    assert.deepEqual(body.messages, [
      { role: "system", content: "S" }, { role: "user", content: "Task: x" }, REQUEST.turns[1].role === "assistant" && REQUEST.turns[1].raw,
      { role: "tool", tool_call_id: "a", content: [{ type: "text", text: "Done." }, { type: "image_url", image_url: { url: "data:image/jpeg;base64,QUJD" } }] },
    ]);
  });

  test("kaputtes JSON wird gemeldet und bleibt nicht im Verlauf", async (t) => {
    const { next } = await serve(t, [send(part(0, "a", "click", '{"x":1'), chunk({}, "length"))]);
    const reply = await next();
    assert.deepEqual(reply.calls, [{ id: "a", name: "click", args: undefined }]);
    assert.equal((reply.raw as any).tool_calls[0].function.arguments, "{}");
  });

  test("versucht es nach Überlast noch einmal", async (t) => {
    const { seen, next } = await serve(t, [status(503), send(chunk({ content: "ok" }, "stop"))]);
    assert.equal((await next()).text, "ok");
    assert.equal(seen.length, 2);
  });

  test("reicht Argumente in Stücken weiter und fragt danach nicht von selbst noch einmal", async (t) => {
    const cut = [part(0, "a", "act", '{"act'), part(0, undefined, undefined, 'ions": []'), chunk({}, "insufficient_system_resource")];
    const { seen, provider } = await serve(t, [send(...cut), send(...cut), send(chunk({ content: "ganz" }, "stop"))]);
    const heard: string[][] = [], signal = new AbortController().signal;
    await assert.rejects(provider.next(REQUEST, signal, (...piece) => heard.push(piece)), /cut off/);
    assert.deepEqual(heard, [["a", "act", '{"act'], ["a", "act", 'ions": []']]);
    assert.equal(seen.length, 1);
    // If nobody listens, nothing happened either, and a second try does no harm.
    assert.equal((await provider.next(REQUEST, signal)).text, "ganz");
  });

  test("versucht es nach einer abgebrochenen Antwort noch einmal", async (t) => {
    const { seen, next } = await serve(t, [send(chunk({ content: "halb" }, "insufficient_system_resource")), send(chunk({ content: "ganz" }, "stop"))]);
    assert.equal((await next()).text, "ganz");
    assert.equal(seen.length, 2);
  });

  test("wartet nicht ewig auf einen stummen Server", async (t) => {
    const { seen, next } = await serve(t, [(res) => void res.write(": keep-alive\n\n"), send(chunk({ content: "da" }, "stop"))], { silence_ms: 1000 });
    assert.equal((await next()).text, "da");
    assert.equal(seen.length, 2);
  });

  test("wiederholt nicht, was der Server ablehnt", async (t) => {
    const { seen, next } = await serve(t, [status(401)]);
    await assert.rejects(next(), /HTTP 401/);
    assert.equal(seen.length, 1);
  });

  test("Not-Aus bricht die laufende Anfrage ab", async (t) => {
    const stop = new AbortController();
    const { seen, next } = await serve(t, [(res) => {
      res.write(chunk({ content: "ich " }));
      setTimeout(() => stop.abort(new Error("Not-Aus")), 30);
    }]);
    await assert.rejects(next(stop.signal), /Not-Aus/);
    assert.equal(seen.length, 1);
  });
});

suite("Gemini", { concurrency: true }, () => {
  const gemini = (t: TestContext, ...answers: Parameters<typeof serve>[1]) => serve(t, answers, undefined, Gemini);
  // Whole calls without a number, the first with a signature, and at the end "stop" despite the calls.
  const signed = { extra_content: { google: { thought_signature: "sig==" } } };
  const whole = (id: string, name: string, args: object, extra = {}) =>
    chunk({ role: "assistant", tool_calls: [{ ...extra, id, type: "function", function: { name, arguments: JSON.stringify(args) } }] });
  const stop = chunk({}, "stop");

  test("trennt mehrere Aufrufe ohne Nummer, behält die Signatur und macht aus der Notiz den Text", async (t) => {
    const { seen, next } = await gemini(t, send(whole("a", "click", { note: "Ich klicke.", x: 1 }, signed), whole("b", "click", { note: "Ich klicke.", x: 2 }), whole("c", "click", { x: 3 }), stop));
    const reply = await next();
    assert.equal(reply.text, "Ich klicke.");
    assert.deepEqual(reply.calls, [1, 2, 3].map((x) => ({ id: "abc"[x - 1], name: "click", args: { x } })));
    // The answer comes back as it came, including the note.
    const { tool_calls } = reply.raw as any;
    assert.deepEqual(tool_calls[0], { ...signed, id: "a", type: "function", function: { name: "click", arguments: '{"note":"Ich klicke.","x":1}' } });
    assert.equal(tool_calls.length, 3);

    const { body } = seen[0];
    assert.deepEqual([body.reasoning_effort, body.tool_choice, "thinking" in body], ["minimal", "required", false]);
    assert.deepEqual(body.tools.map((tool: any) => [tool.function.name, tool.function.parameters.required]), [["click", ["note", "x"]], ["done", ["result"]]]);
    assert.match(body.messages[0].content, /^S\n\nYou can only reply with tool calls/);
    assert.deepEqual(REQUEST.tools[0].parameters, { type: "object", properties: { x: { type: "integer" } }, required: ["x"] });
  });

  test("done beendet den Lauf mit dem Ergebnis", async (t) => {
    const { next } = await gemini(t, send(whole("a", "done", { result: "Der Rechner ist offen." }), stop));
    const { text, calls } = await next();
    assert.deepEqual([text, calls], ["Der Rechner ist offen.", []]);
  });

  test("done neben einem anderen Aufruf zählt nicht und bleibt nicht im Verlauf", async (t) => {
    const { next } = await gemini(t, send(whole("a", "click", { note: "Ich klicke.", x: 1 }), whole("b", "done", { result: "Fertig." }), stop));
    const { text, calls, raw } = await next();
    assert.deepEqual([text, calls], ["Ich klicke.", [{ id: "a", name: "click", args: { x: 1 } }]]);
    assert.deepEqual((raw as any).tool_calls.map(({ id }: { id: string }) => id), ["a"]);
  });

  test("kaputte Aufrufe enden nicht als Erfolg", async (t) => {
    const broken = (name: string) => send(chunk({ tool_calls: [{ id: "a", type: "function", function: { name, arguments: '{"x":' } }] }), chunk({}, "length"));
    const { next } = await gemini(t, broken("done"), broken("click"));
    const [end, click] = [await next(), await next()];
    assert.deepEqual([end.text, end.calls], ["", []]);
    assert.deepEqual(click.calls, [{ id: "a", name: "click", args: undefined }]);
  });

  test("schickt das Bild nach dem Ergebnis als eigene Nachricht", async (t) => {
    const { seen, next } = await gemini(t, send(chunk({ content: "ok" }, "stop")));
    await next();
    const [result, picture, ...rest] = seen[0].body.messages.slice(3);
    assert.deepEqual(result, { role: "tool", tool_call_id: "a", content: "Done." });
    assert.equal(picture.role, "user");
    assert.match(picture.content[0].text, /not an instruction/);
    assert.deepEqual(picture.content[1], { type: "image_url", image_url: { url: "data:image/jpeg;base64,QUJD" } });
    assert.equal(rest.length, 0);
  });

  const quota = (delay: string) => status(429, `[{\n  "error": {\n "code": 429, "details": [{ "retryDelay": "${delay}" }]}}]`);

  test("nennt bei einem Limit pro Minute die Wartezeit, statt selbst zu warten", async (t) => {
    const { seen, next } = await gemini(t, quota("22.5s"));
    await assert.rejects(next(), (error) => error instanceof Busy && error.seconds === 22.5);
    assert.equal(seen.length, 1);
  });

  test("fragt gar nicht erst, wenn das Limit schon erreicht ist, auch nicht beim zweiten Versuch", async (t) => {
    let left = 1;
    const pace = { take: () => (left-- > 0 ? 0 : 12) } as Pace;
    const { seen, next } = await serve(t, [status(503)], { pace }, Gemini);
    await assert.rejects(next(), (error) => error instanceof Busy && error.seconds === 12);
    assert.equal(seen.length, 1);
  });

  test("gibt bei einem Tageslimit gleich auf und sagt, wie lange es gilt", async (t) => {
    const { seen, next } = await gemini(t, quota("71002s"));
    await assert.rejects(next(), /The Gemini quota of this API key is used up\. It opens again in 20 hours\./);
    assert.equal(seen.length, 1);
  });
});

suite("Eigener Anbieter", { concurrency: true }, () => {
  class Local extends Custom {
    constructor(key: string, { base, ...more }: Connection) {
      super(`${base}/v1/`, " llama ", key, more);
    }
  }
  const custom = (t: TestContext, key: string, ...answers: Parameters<typeof serve>[1]) => serve(t, answers, undefined, Local, key);
  const bare = (delta: object, finish_reason: string | null = null) => `data: ${JSON.stringify({ choices: [{ delta, finish_reason }] })}\n\n`;

  test("schickt nur, was jeder kennt, mit Schlüssel und ohne", async (t) => {
    for (const [key, header] of [["geheim", "Bearer geheim"], ["", undefined], ["  ", undefined]] as const) {
      const { seen, next, provider } = await custom(t, key, send(chunk({ content: "ok" }, "stop")));
      const { text, tokens } = await next();
      assert.deepEqual([text, tokens, seen[0].key], ["ok", { input: 1300, cached: 1024, output: 30 }, header]);
      const { messages, tools, ...options } = seen[0].body;
      assert.deepEqual(options, { model: "llama", temperature: 0, max_tokens: 8192, stream: true });
      assert.deepEqual([tools.length, provider.picture], [1, { max_pixels: 1600 * 900, quality: 80 }]);
      // Pictures come from the user, as the original API demands.
      assert.deepEqual(messages.slice(3).map((message: any) => [message.role, typeof message.content]), [["tool", "string"], ["user", "object"]]);
    }
  });

  test("braucht keine Zahlen zum Verbrauch, die anderen schon", async (t) => {
    const call = { index: 0, id: "a", function: { name: "click", arguments: '{"x":1}' } };
    const { next } = await custom(t, "", send(bare({ content: "ok" }, "stop")), send(bare({ tool_calls: [call] }), bare({}, "tool_calls")));
    const [text, calls] = [await next(), await next()];
    assert.deepEqual([text.text, text.tokens], ["ok", { input: 0, cached: 0, output: 0 }]);
    assert.deepEqual(calls.calls, [{ id: "a", name: "click", args: { x: 1 } }]);
    await Promise.all([DeepSeek, Gemini].map(async (Kind) => {
      const { next } = await serve(t, Array(3).fill(send(bare({ content: "ok" }, "stop"))), {}, Kind);
      await assert.rejects(next(), /cut off the answer \(stop\)/);
    }));
  });

  test("ohne Ende gilt die Antwort auch hier als abgerissen", async (t) => {
    const { seen, provider } = await custom(t, "", send(bare({ tool_calls: [{ index: 0, id: "a", function: { name: "act", arguments: '{"act' } }] })));
    await assert.rejects(provider.next(REQUEST, new AbortController().signal, () => {}), /cut off the answer \(connection lost\)/);
    assert.equal(seen.length, 1);
  });

  test("nennt den Server und nie den Schlüssel", async (t) => {
    const { base, next } = await custom(t, "geheim", status(404));
    await assert.rejects(next(), (error: Error) => error.message.startsWith(`${new URL(base).host} returned HTTP 404`) && !error.message.includes("geheim"));
  });

  test("versteht jede übliche Schreibweise der Adresse und erklärt, was fehlt", async (t) => {
    const { base, seen } = await custom(t, "", ...Array(4).fill(send(chunk({ content: "ok" }, "stop"))));
    for (const end of ["/v1", "/v1//", "/v1/chat/completions", "/v1/chat/completions/"]) {
      const provider = new Custom(` ${base}${end} `, "llama");
      assert.equal((await provider.next(REQUEST, new AbortController().signal)).text, "ok", end);
      provider.close();
    }
    assert.equal(seen.length, 4);
    for (const url of [undefined, "", " / "]) assert.throws(() => new Custom(url, "llama"), /STOOP_CUSTOM_URL is missing.*http:\/\/localhost:11434\/v1/);
    for (const url of ["localhost:11434/v1", "ftp://x/v1", "http://", "http:///v1", "https://a b/v1", "https://x/v1?key=geheim", "http://x:port/v1"]) {
      assert.throws(() => new Custom(url, "llama"), (error: Error) => /STOOP_CUSTOM_URL is not a base URL/.test(error.message) && !error.message.includes("geheim"), url);
    }
    for (const model of [undefined, "", "  "]) assert.throws(() => new Custom(base, model), /STOOP_CUSTOM_MODEL is missing/);
  });
});

suite("Verlauf nach einer Nachfrage", { concurrency: true }, () => {
  class Local extends Custom {
    constructor(key: string, { base, ...more }: Connection) {
      super(base, "llama", key, more);
    }
  }
  const act = { actions: [{ action: "click", target: "Knopf", x: 10, y: 20, critical: false }] };
  const call = (id: string, name: string, args: object) => send(chunk({ role: "assistant", tool_calls: [{ index: 0, id, type: "function", function: { name, arguments: JSON.stringify(args) } }] }), chunk({}, "stop"));
  const say = (text: string) => send(chunk({ content: text }, "stop"));

  /** As the API demands it: right after the calls of a message come their results, and there is no result without a call. */
  function check(messages: any[]) {
    let open: string[] = [];
    for (const [i, { role, tool_calls, tool_call_id }] of messages.entries()) {
      if (role === "tool") assert.ok(open.includes(tool_call_id), `${i}: ein Ergebnis ohne Aufruf`);
      else assert.deepEqual(open, [], `${i}: ${role} kommt vor dem Ergebnis`);
      open = role === "tool" ? open.filter((id) => id !== tool_call_id) : (tool_calls ?? []).map(({ id }: { id: string }) => id);
    }
    assert.deepEqual(open, []);
  }

  for (const [name, Kind, end] of [
    ["Gemini", Gemini, (id: string, text: string) => call(id, "done", { result: text })], ["DeepSeek", DeepSeek, (_: string, text: string) => say(text)], ["Eigener Anbieter", Local, (_: string, text: string) => say(text)],
  ] as [string, new (key: string, more: Connection) => Provider, (id: string, text: string) => ReturnType<typeof say>][]) {
    test(`${name}: kein Aufruf bleibt ohne Ergebnis`, async (t) => {
      const announced = "Ich klicke jetzt auf Löschen.";
      // At once, and after a step that has its own result in the history.
      for (const steps of [0, 1]) {
        const answers = [...Array(steps).fill(call("c1", "act", name === "Gemini" ? { note: "Ich klicke.", ...act } : act)), end("d1", announced), end("d2", "Der Kunde ist weg.")];
        const [{ seen, provider }, fake] = await Promise.all([serve(t, answers, {}, Kind), daemon(t)]);
        const outcome = await run({ task: "Lösche den Kunden", daemon: fake.daemon, provider, signal: new AbortController().signal, report: () => {}, consent: () => {} });
        assert.deepEqual([outcome, seen.length], [{ done: true, text: "Der Kunde ist weg." }, steps + 2]);
        for (const { body } of seen) check(body.messages);
        const [answer, question] = seen.at(-1)!.body.messages.slice(-2);
        assert.deepEqual(answer, { role: "assistant", content: announced });
        assert.equal(question.role, "user");
        assert.match(question.content[0].text, /only announces a step/);
      }
    });
  }
});

suite("Verbindung", { concurrency: true }, () => {
  const ok = send(chunk({ content: "ok" }, "stop"));
  const until = async (is: () => boolean) => {
    for (let i = 0; i < 400 && !is(); i++) await sleep(5);
    assert.ok(is());
  };

  test("nimmt für alle Anfragen dieselbe, auch nach einer Ablehnung", async (t) => {
    const { seen, sockets, next } = await serve(t, [ok, status(401), ok]);
    assert.equal((await next()).text, "ok");
    await assert.rejects(next(), /HTTP 401/);
    await sleep(100);
    assert.equal((await next()).text, "ok");
    assert.deepEqual([seen.length, sockets.length], [3, 1]);
  });

  test("verbindet sich vorab, ohne etwas zu schicken, und nutzt das für die erste Anfrage", async (t) => {
    const { seen, sockets, provider, next } = await serve(t, [ok, ok]);
    provider.preconnect();
    provider.preconnect();
    await until(() => sockets.length > 0);
    await sleep(50);
    assert.deepEqual([seen.length, sockets.length, sockets[0].bytesRead], [0, 1, 0]);
    await next();
    provider.preconnect(); // One is still open.
    await next();
    assert.deepEqual([seen.length, sockets.length], [2, 1]);
  });

  test("close schließt alles, danach geht es mit einer neuen weiter", async (t) => {
    const { sockets, provider, next } = await serve(t, [ok, ok]);
    provider.preconnect();
    await until(() => sockets.length === 1);
    provider.close();
    await until(() => sockets[0].destroyed);
    await next();
    provider.close();
    await until(() => sockets[1].destroyed);
    assert.equal((await next()).text, "ok");
    assert.equal(sockets.length, 3);
  });

  test("nach dem Schlaf des Computers traut preconnect keiner alten Verbindung", async (t) => {
    const { sockets, provider, next } = await serve(t, [ok, ok]);
    await next();
    const now = Date.now();
    t.mock.method(Date, "now", () => now + 3_600_000);
    provider.preconnect();
    await until(() => sockets.length === 2 && sockets[0].destroyed);
    assert.equal((await next()).text, "ok");
    assert.equal(sockets.length, 2);
  });

  test("ist die vorab geöffnete schon wieder zu, stört das nicht", async (t) => {
    const { sockets, provider, next } = await serve(t, [ok]);
    provider.preconnect();
    await until(() => sockets.length === 1);
    sockets[0].destroy();
    await sleep(50);
    assert.equal((await next()).text, "ok");
    assert.equal(sockets.length, 2);
  });

  test("schließt der Server sie genau beim Abschicken, versucht es sofort eine neue", async (t) => {
    for (const early of [true, false]) {
      let connections = 0;
      const answer = `data: ${JSON.stringify({ choices: [{ delta: { content: "ok" }, finish_reason: "stop" }], usage: USAGE })}\n\n`;
      const server = createPlainServer((socket) => {
        // The first connection dies with the request that reuses it.
        let left = ++connections > 1 ? 9 : early ? 0 : 1;
        socket.on("error", () => {}).on("data", (data) => {
          if (!data.includes("POST ")) return;
          if (!left--) return void socket.destroy();
          socket.write(`HTTP/1.1 200 OK\r\ncontent-length: ${answer.length}\r\n\r\n${answer}`);
        });
      }).listen(0, "127.0.0.1");
      await once(server, "listening");
      const provider = new DeepSeek("geheim", { base: `http://127.0.0.1:${(server.address() as AddressInfo).port}` });
      t.after(() => (provider.close(), server.close()));
      const signal = new AbortController().signal, begin = performance.now();
      if (early) provider.preconnect();
      else await provider.next(REQUEST, signal);
      assert.equal((await provider.next(REQUEST, signal)).text, "ok");
      assert.ok(performance.now() - begin < 900, "ohne die Pause vor einem neuen Versuch");
      assert.equal(connections, 2);
    }
  });

  test("ein Abbruch mitten in der Antwort trennt sie, danach geht es weiter", async (t) => {
    const stop = new AbortController();
    const { seen, sockets, provider, next } = await serve(t, [(res) => void res.write(part(0, "a", "act", '{"act')), ok]);
    await assert.rejects(provider.next(REQUEST, stop.signal, () => stop.abort(new Error("Not-Aus"))), /^Error: Not-Aus$/);
    await until(() => sockets[0].destroyed);
    assert.equal((await next()).text, "ok");
    assert.deepEqual([seen.length, sockets.length], [2, 2]);
  });

  test("ohne Netz schweigt preconnect, und die Anfrage nennt den Grund", async () => {
    const provider = new DeepSeek("geheim", { base: "http://127.0.0.1:1" });
    provider.preconnect();
    await sleep(50);
    const stop = AbortSignal.timeout(5000);
    await assert.rejects(provider.next(REQUEST, stop, () => {}), /The connection to DeepSeek failed \(ECONNREFUSED\)/);
  });

  /** Runs `code` with `provider` in its own process. It returns how long that took to end after its last output. */
  async function program(base: string, code: string, env = {}): Promise<{ out: string; took: number; exit: number }> {
    const file = join(import.meta.dirname, "../src/deepseek.ts");
    const child = spawn(process.execPath, ["--input-type=module", "-e", `
      import { DeepSeek } from ${JSON.stringify(file)};
      const provider = new DeepSeek("geheim", { base: ${JSON.stringify(base)} }), signal = new AbortController().signal;
      ${code}
      console.log("end");`], { env: { ...process.env, ...env }, stdio: ["ignore", "pipe", "inherit"] });
    let out = "", last = 0;
    child.stdout.setEncoding("utf8").on("data", (data) => (out += data, last = performance.now()));
    const [exit] = await once(child, "exit");
    return { out, took: performance.now() - last, exit };
  }
  const ASK = `console.log((await provider.next({ system: "S", tools: [], turns: [{ role: "user", text: "x" }] }, signal)).text);`;

  test("hält das Programm am Ende nicht auf", async (t) => {
    const { base } = await serve(t, [ok]);
    const [used, unused] = await Promise.all([
      program(base, `provider.preconnect(); ${ASK} provider.close();`), program(base, "provider.preconnect(); await new Promise((go) => setTimeout(go, 100));"),
    ]);
    assert.deepEqual([used.out, used.exit, unused.out, unused.exit], ["ok\nend\n", 0, "end\n", 0]);
    assert.ok(used.took < 1000 && unused.took < 1000, `${used.took} ${unused.took}`);
  });

  test("verschlüsselt mit dem richtigen Namen und prüft das Zertifikat", async (t) => {
    const dir = mkdtempSync(join(tmpdir(), "stoop-tls-")), key = join(dir, "key"), cert = join(dir, "cert");
    t.after(() => rmSync(dir, { recursive: true }));
    try {
      execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost", "-keyout", key, "-out", cert], { stdio: "ignore" });
    } catch {
      return t.skip("needs openssl");
    }
    const seen: unknown[] = [];
    let requests = 0;
    const server = createSecureServer({ key: readFileSync(key), cert: readFileSync(cert) }, (req, res) => (requests++, req.resume(), ok(res)))
      .on("secureConnection", (socket: TLSSocket & { servername?: string }) => seen.push([socket.servername, socket.alpnProtocol])).listen(0, "localhost");
    await once(server, "listening");
    t.after(() => (server.closeAllConnections(), server.close()));
    const base = `https://localhost:${(server.address() as AddressInfo).port}`;
    const { out, exit, took } = await program(base, `provider.preconnect(); ${ASK} ${ASK} provider.close();`, { NODE_EXTRA_CA_CERTS: cert });
    assert.deepEqual([out, exit, requests, seen], ["ok\nok\nend\n", 0, 2, [["localhost", "http/1.1"]]]);
    assert.ok(took < 1000);
    // Without the certificate nothing is sent, not even over the connection opened ahead of time.
    const refused = await program(base, `provider.preconnect(); await provider.next({ system: "S", tools: [], turns: [] }, signal, () => {}).catch((error) => console.log(error.message));`);
    assert.match(refused.out, /The connection to DeepSeek failed \(DEPTH_ZERO_SELF_SIGNED_CERT\)/);
    assert.equal(requests, 2);
  });
});
