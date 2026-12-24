import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { suite, test, type TestContext } from "node:test";
import type { Connection } from "../src/chat.ts";
import { DeepSeek } from "../src/deepseek.ts";
import { Gemini } from "../src/gemini.ts";
import type { Pace } from "../src/pace.ts";
import { Busy, type Request } from "../src/provider.ts";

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
async function serve(t: TestContext, answers: ((res: ServerResponse) => void)[], more: Connection = {}, Kind: typeof DeepSeek | typeof Gemini = DeepSeek) {
  const seen: { body: any; key?: string }[] = [];
  const server = createServer(async (req, res) => {
    let body = "";
    for await (const data of req) body += data;
    seen.push({ body: JSON.parse(body), key: req.headers.authorization });
    answers[seen.length - 1](res);
  }).listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => (server.closeAllConnections(), server.close()));
  const provider = new Kind("geheim", { base: `http://127.0.0.1:${(server.address() as AddressInfo).port}`, ...more });
  return { seen, provider, next: (signal = new AbortController().signal) => provider.next(REQUEST, signal) };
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
