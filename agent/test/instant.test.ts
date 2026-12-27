import assert from "node:assert/strict";
import { suite, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { BLOCKED, KILLED } from "../src/daemon.ts";
import { at_once, instant } from "../src/instant.ts";
import { Pause, run, type Options, type Phase, type StepLog } from "../src/loop.ts";
import type { Provider } from "../src/provider.ts";
import { daemon, fail, reply, script, type Handler } from "./fake.ts";

const short = (text: string) => {
  const action = instant(text)?.action;
  return action && (action.action === "scroll" ? `${action.direction} ${action.amount}` : action.keys);
};

suite("erkennt", () => {
  for (const [what, texts] of Object.entries({
    "down 5": ["scroll runter", "Scroll runter.", "scrolle nach unten", "runter", "scroll tiefer", "scroll down", "Scroll down!", "  scroll   DOWN ", "Stoop, scroll runter", "bitte scroll runter", "scroll down please", "nach unten scrollen", "weiter runter"],
    "up 5": ["scroll hoch", "hoch", "scrolle nach oben", "scroll up"],
    "left 5": ["scroll links", "scroll nach links", "scroll left"],
    "right 5": ["scroll rechts", "scroll nach rechts", "scroll right"],
    "down 2": ["scroll etwas runter", "scrolle ein bisschen nach unten", "scroll down a bit", "scroll a little down"],
    "down 10": ["Seite runter", "page down", "eine Seite nach unten"],
    "up 10": ["Seite hoch", "page up"],
    "ctrl+PageDown": ["nächster Tab", "Nächster Tab.", "next tab"],
    "ctrl+PageUp": ["vorheriger Tab", "previous tab"],
    "ctrl+t": ["neuer Tab", "new tab", "Öffne einen neuen Tab"],
    F5: ["neu laden", "reload", "refresh", "press F5", "drücke F5", "drück auf die Taste F5"],
    "alt+Left": ["zurück", "back", "go back"],
    "alt+Right": ["vorwärts", "forward"],
    "ctrl+f": ["Strg+F", "strg + f", "Ctrl+F", "suchen", "find", "press ctrl+f", "drücke Strg plus F", "Steuerung+F"],
    "ctrl+z": ["rückgängig", "undo"],
    "ctrl+shift+z": ["wiederholen", "redo", "shift+ctrl+z"],
    "ctrl+plus": ["zoom rein", "zoom in", "ctrl++", "drücke Strg+Plus"],
    "ctrl+minus": ["zoom raus", "zoom out"],
    "ctrl+0": ["zoom reset", "Zoom zurücksetzen"],
    "ctrl+Insert": ["kopieren", "copy"],
    "ctrl+v": ["einfügen", "paste"],
    "ctrl+a": ["alles auswählen", "select all"],
    Escape: ["escape", "press Escape", "drücke Esc"],
    Enter: ["enter", "press enter", "drücke die Eingabetaste", "hit return"],
    space: ["space", "Leertaste", "press the space key"],
    Down: ["drücke Pfeil runter", "press down arrow"],
    PageDown: ["press page down", "drücke Bild runter"],
    super: ["press super"],
    Delete: ["press delete", "drücke Entf"],
  })) test(what, () => { for (const text of texts) assert.equal(short(text), what, text); });
  // The same letters, but written with separate accents, as some programs do.
  test("Umlaute aus zwei Zeichen", () => assert.equal(short("rückgängig".normalize("NFD")), "ctrl+z"));
});

test("alles andere bleibt eine Aufgabe für das Modell", () => {
  for (const text of [
    "", " ", ".", "scroll", "scroll runter und klick auf Einstellungen", "scroll down and click Settings", "scroll runter, dann hoch", "scroll runter bis zum Impressum",
    "scroll down to the comments", "scroll 3 mal runter", "scroll ganz nach unten", "scroll nicht runter", "don't scroll down", "suche nach Wetter", "suchen nach Wetter", "find the invoice",
    "find Anna", "neuer Tab mit Wikipedia", "open a new tab with Wikipedia", "nächster Tab bitte schließen", "zurück zur Startseite", "back to the inbox", "kopieren und einfügen", "copy the link",
    "kopiere die Datei", "wiederholen Sie das", "drücke auf Speichern", "drücke den Button OK", "press the button", "press Save", "press a", "press 5", "a", "shift", "ctrl", "press ctrl", "press shift",
    "press ctrl+", "press +", "press ctrl+ctrl+a", "press ctrl+a+b", "press foo+a", "press ctrl+foo", "press enter twice", "press enter and wait", "press constructor", "constructor+F5", "toString", "__proto__",
    "drücke Strg+Alt+Entf", "press ctrl+alt+F3", "press super+l", "stop", "stopp", "pause", "ja", "yes", "runterfahren", "hochladen", "zoom in on the map", "Leertaste drücken und halten", "enter my name",
    "Escape the building", "undo the last commit", "reload nginx", "rm -rf /", "press rm -rf /", "drücke\nEnter\nrm -rf /", "Task: scroll down",
  ]) assert.equal(instant(text), null, text);
});

/** A model that must not be asked, not even for a connection. */
const nobody: Provider = {
  host: "api.example.com", next: () => assert.fail("fragt das Modell"), preconnect: () => assert.fail("verbindet sich"), wait: () => assert.fail("fragt nach einem Platz"),
};
const screen = { "session.start": () => ({ width: 1600, height: 900 }) };

function start(from: Awaited<ReturnType<typeof daemon>>, task: string, more: Partial<Options> = {}) {
  const log: StepLog[] = [], phases: Phase[] = [];
  const outcome = run({
    task, daemon: from.daemon, provider: nobody, signal: new AbortController().signal, report: (step) => log.push(step), phase: (phase) => phases.push(phase),
    consent: () => assert.fail("fragt nach Zustimmung, obwohl nichts verschickt wird"), ...more,
  });
  return { outcome, log, phases };
}

test("läuft ohne Modell, ohne Bild und ohne Zustimmung", async (t) => {
  const fake = await daemon(t, screen);
  const { outcome, log, phases } = start(fake, "Scroll runter");
  assert.deepEqual(await outcome, { done: true, text: "Nach unten gescrollt." });
  assert.deepEqual(fake.calls, [
    { method: "session.start", params: {} }, { method: "input.pointer", params: { action: "scroll", x: 800, y: 450, dx: 0, dy: 5 } }, { method: "session.stop", params: {} },
  ]);
  assert.deepEqual([phases, log.map(({ actions, model_ms }) => [actions, model_ms])], [["looking", "acting"], [[[{ label: "Scroll down 5x", result: "Done." }], 0]]]);
  const keys = await daemon(t, screen);
  assert.deepEqual(await start(keys, "new tab").outcome, { done: true, text: "New tab." });
  assert.deepEqual(keys.calls[1], { method: "input.key", params: { keys: "ctrl+t" } });
});

test("dauert vom Befehl bis zur Eingabe unter 100 ms", async (t) => {
  const fake = await daemon(t, screen), times: number[] = [];
  for (let i = 0; i < 20; i++) {
    const begin = performance.now();
    assert.equal((await start(fake, "scroll down").outcome).done, true);
    times.push(performance.now() - begin);
  }
  const median = times.toSorted((a, b) => a - b)[10];
  t.diagnostic(`Median ${median.toFixed(1)} ms gegen den nachgebauten Daemon`);
  assert.ok(median < 100, `${median} ms`);
});

test("es gelten dieselben Rückfragen wie für ein Modell", async (t) => {
  for (const [task, access, asks] of [["press delete", "safe", true], ["press ctrl+q", "safe", true], ["press alt+F4", "safe", true], ["press ctrl+enter", "safe", true], ["press shift+delete", "full", true], ["press ctrl+q", "full", false], ["enter", "safe", false]] as const) {
    for (const allowed of [true, false]) {
      const fake = await daemon(t, { ...screen, "safety.confirm": () => ({ allowed, changed: false }) });
      const { outcome } = start(fake, task, { access });
      const ran = allowed || !asks;
      assert.equal((await outcome).done, ran, task);
      assert.deepEqual(fake.calls.map(({ method }) => method), ["session.start", ...(asks ? ["safety.confirm"] : []), ...(ran ? ["input.key"] : []), "session.stop"], task);
    }
  }
});

suite("eine Pause, während ein Sofortbefehl fragt", () => {
  const methods = (fake: Awaited<ReturnType<typeof daemon>>) => fake.calls.map(({ method }) => method);

  test("hält die Eingabe zurück, und das alte Ja gilt danach nicht mehr", async (t) => {
    for (const again of [true, false]) {
      const pause = new Pause(), answers = [true, again];
      const fake = await daemon(t, { ...screen, "safety.confirm": () => {
        if (answers.length === 2) pause.begin();
        return { allowed: answers.shift(), changed: false };
      } });
      const { outcome, phases, log } = start(fake, "press delete", { pause, provider: undefined });
      await sleep(60);
      // The desktop belongs to the user now.
      assert.deepEqual([methods(fake), phases.at(-1), log.length], [["session.start", "safety.confirm", "session.stop"], "paused", 0]);
      pause.end();
      assert.deepEqual(await outcome, again ? { done: true, text: "Pressed Delete." } : { done: false, text: "Not done, because you declined." });
      assert.deepEqual(methods(fake).slice(3), ["session.start", "safety.confirm", ...(again ? ["input.key"] : []), "session.stop"]);
      assert.deepEqual([answers, log.length], [[], 1]);
    }
  });

  test("fällt auch auf, wenn sie bei der Antwort schon vorbei ist", async (t) => {
    const pause = new Pause(), before: number[] = [];
    const fake = await daemon(t, { ...screen, "safety.confirm": () => {
      before.push(fake.inputs().length);
      if (before.length === 1) (pause.begin(), pause.end());
      return { allowed: true, changed: false };
    } });
    assert.equal((await start(fake, "press delete", { pause }).outcome).done, true);
    assert.deepEqual([before, fake.inputs()], [[0, 0], ["input.key"]]);
  });

  test("ändert nichts an einem Nein", async (t) => {
    const pause = new Pause(), fake = await daemon(t, { ...screen, "safety.confirm": () => (pause.begin(), { allowed: false, changed: false }) });
    assert.deepEqual(await start(fake, "press delete", { pause }).outcome, { done: false, text: "Not done, because you declined." });
    assert.deepEqual(methods(fake), ["session.start", "safety.confirm", "session.stop"]);
  });

  test("zählt auch noch direkt vor der Eingabe, und ein Abbruch beendet sie", async (t) => {
    for (const cancels of [false, true]) {
      const pause = new Pause(), stop = new AbortController(), fake = await daemon(t, screen);
      let first = true;
      const { outcome } = start(fake, "enter", { pause, signal: stop.signal, phase: (phase) => {
        if (phase === "acting" && first) (first = false, pause.begin());
      } });
      outcome.catch(() => {});
      await sleep(40);
      assert.deepEqual(methods(fake), ["session.start", "session.stop"]);
      if (cancels) stop.abort(new Error("cancelled"));
      else pause.end();
      if (cancels) await assert.rejects(outcome);
      else assert.equal((await outcome).done, true);
      assert.deepEqual(fake.inputs(), cancels ? [] : ["input.key"]);
    }
  });
});

test("Schutz und Not-Aus des Daemons gelten auch hier, und das Modell springt nicht ein", async (t) => {
  const refuse = (code: number, message: string): Record<string, Handler> => ({ ...screen, "input.key": () => fail(code, message) });
  const blocked = await daemon(t, refuse(BLOCKED, "Blocked by the hard guard"));
  assert.deepEqual(await start(blocked, "einfügen").outcome, { done: false, text: "Blocked by the hard guard" });
  await assert.rejects(start(await daemon(t, refuse(KILLED, "locked")), "enter").outcome, { code: KILLED });
  const broken = await daemon(t, refuse(-32005, "no keyboard"));
  assert.deepEqual(await start(broken, "enter").outcome, { done: false, text: "Failed: no keyboard" });
  for (const fake of [blocked, broken]) assert.equal(fake.calls.at(-1)!.method, "session.stop");
});

test("im Terminal läuft nur das Scrollen so, denn Tasten träfen das Terminal selbst", async (t) => {
  const fake = await daemon(t, screen), model = script(reply("fertig"));
  assert.equal((await start(fake, "scroll down", { instant: "scroll" }).outcome).done, true);
  assert.deepEqual(await start(fake, "copy", { instant: "scroll", provider: model.provider, consent: () => {} }).outcome, { done: true, text: "fertig" });
  assert.equal(model.seen.length, 1);
});

test("braucht keinen Anbieter, und ohne einen läuft auch nichts anderes", async (t) => {
  const fake = await daemon(t, screen);
  assert.deepEqual(await start(fake, "Scroll runter", { provider: undefined }).outcome, { done: true, text: "Nach unten gescrollt." });
  assert.deepEqual(await start(fake, "press ctrl+t", { provider: undefined }).outcome, { done: true, text: "Pressed ctrl+t." });
  // Whatever belongs to the model stops before a session, a picture or the question for consent.
  const quiet = await daemon(t, screen);
  for (const [task, scope] of [["Öffne den Rechner", "all"], ["copy", "scroll"]] as const) {
    assert.equal(at_once(task, scope), null);
    await assert.rejects(start(quiet, task, { provider: undefined, instant: scope }).outcome, /needs a model provider/);
  }
  assert.deepEqual(quiet.calls, []);
  assert.ok(at_once("copy") && at_once("scroll down", "scroll"));
});

test("Rückfragen, Schutz, Not-Aus und Abbruch gelten auch ohne Anbieter", async (t) => {
  for (const allowed of [true, false]) {
    const fake = await daemon(t, { ...screen, "safety.confirm": () => ({ allowed, changed: false }) });
    assert.equal((await start(fake, "press delete", { provider: undefined }).outcome).done, allowed);
    assert.deepEqual(fake.calls.map(({ method }) => method), ["session.start", "safety.confirm", ...(allowed ? ["input.key"] : []), "session.stop"]);
  }
  const blocked = await daemon(t, { ...screen, "input.key": () => fail(BLOCKED, "Blocked by the hard guard") });
  assert.deepEqual(await start(blocked, "einfügen", { provider: undefined }).outcome, { done: false, text: "Blocked by the hard guard" });
  await assert.rejects(start(await daemon(t, { ...screen, "session.start": () => fail(KILLED, "locked") }), "enter", { provider: undefined }).outcome, { code: KILLED });
  const stop = new AbortController(), cancelled = await daemon(t, screen);
  stop.abort(new Error("cancelled"));
  await assert.rejects(start(cancelled, "enter", { provider: undefined, signal: stop.signal }).outcome, /cancelled/);
  assert.deepEqual(cancelled.calls, []);
});

test("wartet, bis das Fenster zur Seite gegangen ist, und achtet auf Pause und Abbruch", async (t) => {
  const fake = await daemon(t, screen), begin = performance.now();
  await start(fake, "enter", { settle_ms: 80 }).outcome;
  assert.ok(performance.now() - begin >= 79);

  const pause = new Pause(), held = await daemon(t, screen);
  pause.begin();
  const { outcome } = start(held, "enter", { pause });
  await sleep(40);
  assert.deepEqual(held.calls.map(({ method }) => method), ["session.start", "session.stop"]);
  pause.end();
  assert.equal((await outcome).done, true);
  assert.deepEqual(held.calls.map(({ method }) => method).slice(2), ["session.start", "input.key", "session.stop"]);

  const stop = new AbortController(), cancelled = await daemon(t, screen);
  const late = start(cancelled, "enter", { settle_ms: 1000, signal: stop.signal }).outcome;
  setTimeout(() => stop.abort(new Error("cancelled")), 20);
  await assert.rejects(late);
  assert.deepEqual(cancelled.inputs(), []);
});
