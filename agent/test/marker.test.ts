import assert from "node:assert/strict";
import { PassThrough } from "node:stream";
import { test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import type { Session } from "../src/daemon.ts";
import { serve } from "../src/jobs.ts";
import { run } from "../src/loop.ts";
import { Marker, type Target } from "../src/marker.ts";
import { daemon, reply, script } from "./fake.ts";

const left = { x: 0, width: 1600, height: 900, desktop: { x: 0, y: 0, width: 1280, height: 720 } };
const right = { x: 1600, width: 800, height: 600, desktop: { x: 1280, y: 0, width: 800, height: 600 } };
const click = (x: number, y: number) => ({ action: "click", x, y });

/** Everything that was sent, and the marker. */
function marker() {
  const sent: Target[] = [];
  return { sent, marker: new Marker((target) => sent.push(target)) };
}

test("rechnet das Ziel in Anteile seines Monitors um", () => {
  const { sent, marker: m } = marker();
  m.show("input.pointer", click(799.5, 449.5), [left, right]);
  m.show("input.pointer", { action: "drag", x: 1799.5, y: 149.5, to_x: 1999.5, to_y: 299.5 }, [left, right]);
  // The end is on another monitor.
  m.show("input.pointer", { action: "drag", x: 0, y: 0, to_x: 1700, to_y: 10 }, [left, right]);
  assert.deepEqual(sent.map(({ at, to, desktop }) => [at, to, desktop.x]), [
    [[0.5, 0.5], undefined, 0], [[0.25, 0.25], [0.5, 0.5], 1280], [[0.5 / 1600, 0.5 / 900], undefined, 0],
  ]);
  assert.ok(sent[1].id > sent[0].id && sent[0].until > Date.now());
  for (const target of sent) m.unmarked(target.id);
});

test("zeigt nichts für andere Eingaben, neben den Monitoren oder wenn deren Platz unbekannt ist", async () => {
  const { sent, marker: m } = marker();
  const cases: [string, object, Session["monitors"]][] = [
    ["input.pointer", { action: "scroll", x: 1, y: 1 }, [left]], ["input.pointer", { action: "hold", x: 1, y: 1 }, [left]], ["input.key", { keys: "a" }, [left]],
    ["input.pointer", click(1700, 700), [left, right]], ["input.pointer", click(1, 1), [{ ...left, desktop: null }]], ["input.pointer", click(1, 1), undefined],
  ];
  for (const [method, params, monitors] of cases) m.show(method, params, monitors);
  assert.deepEqual([sent, await m.clean()], [[], {}]);
});

test("wartet auf den neuesten Marker und nennt dem nächsten Bild alle Stellen", async () => {
  const { sent, marker: m } = marker();
  m.show("input.pointer", click(1, 1), [left]);
  m.show("input.pointer", click(2, 2), [left]);
  let is_gone = false;
  const gone = m.gone().then(() => (is_gone = true));
  m.unmarked(sent[0].id);
  m.unmarked(NaN);
  await sleep(20);
  assert.equal(is_gone, false);
  m.unmarked(sent[1].id);
  await gone;
  assert.deepEqual([await m.clean(), await m.clean()], [{ marks: [[1, 1], [2, 2]] }, {}]);
});

test("ein stummer Orb hält nur einmal auf, danach gibt es keine Marker mehr", async () => {
  const { sent, marker: m } = marker();
  const start = performance.now();
  m.show("input.pointer", click(1, 1), [left]);
  // The timer alone keeps nothing alive, here the test does.
  const awake = setTimeout(() => {}, 5000);
  assert.deepEqual(await m.clean(), { marks: [[1, 1]] });
  clearTimeout(awake);
  assert.ok(performance.now() - start >= 790 && performance.now() - start < 3000);
  m.show("input.pointer", click(1, 1), [left]);
  assert.equal(sent.length, 1);
});

test("ein Abbruch wartet nicht auf den Orb", async () => {
  const { marker: m } = marker(), stop = new AbortController();
  m.show("input.pointer", click(1, 1), [left]);
  setTimeout(() => stop.abort(new Error("Schluss")), 10);
  await assert.rejects(m.gone(stop.signal), /Schluss/);
});

test("kein Bild und keine Frage, solange ein Marker zu sehen ist", async (t) => {
  let visible = 0;
  const seen: [string, number, object?][] = [];
  const note = (method: string) => (params: { marks?: object } = {}) => {
    seen.push([method, visible, params.marks]);
    return method === "confirm" ? { allowed: true, changed: false } : { mime: "image/jpeg", data: `${seen.length}`, width: 1600, height: 900, image_width: 1600, image_height: 900 };
  };
  const { daemon: d } = await daemon(t, {
    "session.start": () => ({ width: 1600, height: 900, monitors: [left] }), "capture.screenshot": note("shot"), "safety.confirm": note("confirm"),
  });
  const m: Marker = new Marker(({ id }) => {
    visible = id;
    setTimeout(() => (visible = 0, m.unmarked(id)), 60);
  });
  const { provider } = script(
    reply("a", ["click", { target: "Feld", x: 5, y: 5, critical: false }]),
    reply("b", ["click", { target: "Senden", x: 500, y: 500, critical: true }]),
    reply("fertig"),
  );
  await run({ task: "Test", daemon: d, provider, signal: new AbortController().signal, report: () => {}, consent: () => {}, marker: m });
  assert.deepEqual(seen, [["shot", 0, undefined], ["shot", 0, [[5, 5]]], ["confirm", 0, undefined], ["shot", 0, [[500, 500]]]]);
});

test("ein Auftrag schaltet ihn ein, und die Antwort des Orbs kommt über die Eingabe", async (t) => {
  const { connect, calls } = await daemon(t, { "session.start": () => ({ width: 1600, height: 900, monitors: [left] }) });
  const { provider } = script(...[1, 2].flatMap(() => [reply("a", ["click", { target: "Feld", x: 5, y: 5, critical: false }]), reply("fertig")]));
  const input = new PassThrough(), events: { type: string; id?: number }[] = [];
  const code = serve({
    input, signal: new AbortController().signal, consents: { has: () => true } as never, yes: true,
    send: (event) => {
      events.push(event as { type: string });
      const { type, id } = events.at(-1)!;
      if (type === "target") input.write(`unmarked ${id}\n`);
      if (type === "end") events.filter(({ type }) => type === "end").length === 2 ? input.end() : input.write(`{"task":"ohne"}\n`);
    },
    prepare: () => ({ choice: "test", provider, write: () => {} }),
    open: async () => {
      const daemon = await connect();
      return { daemon, close: () => daemon.close() };
    },
  });
  input.write(`{"task":"mit","marker":true}\n`);
  assert.equal(await code, 0);
  assert.equal(events.filter(({ type }) => type === "target").length, 1);
  assert.equal(calls.filter(({ params }) => params?.marks).length, 1);
});
