import assert from "node:assert/strict";
import { suite, test } from "node:test";
import { admits, announces, asks_back, asks_user, claims, is_question, tells_refusal } from "../src/claims.ts";
import { Reliability, type Fate, type Tried } from "../src/reliability.ts";
import { planner } from "../src/tools.ts";

/** Actions as the planner of a real run turns them into steps. */
const { plan } = planner("full");
const act = (name: string, args: object, fate: Fate = "done", result = fate === "done" ? "Done." : "Failed: nein"): Tried => ({ step: plan({ id: "", name, args: { critical: false, ...args } }), fate, result });
const click = (x = 100, y = 100, more: object = {}, fate?: Fate) => act("click", { target: "Knopf", x, y, ...more }, fate);
const drag = (x: number, to_x: number) => act("drag", { target: "a", to_target: "b", x, y: 50, to_x, to_y: 50 });
const scroll = (direction = "down", y = 400) => act("scroll", { x: 800, y, direction, amount: 5 });
const key = (keys: string, fate?: Fate) => act("key", { keys }, fate);
const type = (text: string, fate?: Fate) => act("type", { target: "Feld", x: 5, y: 5, text, terminal: false }, fate);
const wait = () => act("wait", { seconds: 1 });

/** Plays steps, each with the screen that follows it. Returns what the model or the user gets told after each. */
function play(steps: [Tried | Tried[], string][], watch = new Reliability("Aufgabe")) {
  watch.saw("Start");
  return steps.map(([tried, screen]) => {
    watch.acted([tried].flat());
    const { hint, stuck } = watch.saw(screen);
    return stuck ? `STOP ${stuck}` : hint ?? "";
  });
}
const LEVELS: [string, RegExp][] = [["stop", /^STOP Gave up after/], ["last", /^This is the last hint/], ["change", /Change your strategy now/], ["circle", /going in circles/], ["often", /almost exactly this|exactly this/], ["swing", /back and forth/]];
const levels = (told: string[]) => told.map((text) => (text ? LEVELS.find(([, pattern]) => pattern.test(text))![0] : ""));
const same = (...steps: (Tried | Tried[])[]) => steps.map((step): [Tried | Tried[], string] => [step, "Start"]);

suite("erkennt Stillstand", () => {
  test("derselbe wirkungslose Klick: Strategiewechsel, letzter Hinweis, Ende", () => {
    const told = play(same(click(), click(), click(), click()));
    assert.deepEqual(levels(told), ["", "change", "last", "stop"]);
    assert.match(told[1], /^2 steps.*Do not click that spot again\. Use the keyboard shortcut.*focus.*scroll.*menu path/);
    assert.match(told[2], /fundamentally different.*say honestly what could not be done\. One more step without progress ends this run/);
    assert.match(told[3], /Gave up after 4 steps without progress: the screen did not change anymore.*The last one: Click on “Knopf” at 100,100$/);
  });

  test("ein Klick knapp daneben oder mit anderem Namen ist derselbe Versuch, einer woanders oder anderer Art nicht", () => {
    assert.deepEqual(levels(play(same(click(100, 100), click(117, 116), click(110, 90, { target: "OK" }), click(95, 105)))), ["", "change", "last", "stop"]);
    assert.deepEqual(levels(play([[click(100, 100), "a"], [click(110, 110), "b"], [click(90, 100), "c"]])), ["", "", "often"]);
    for (const [what, other] of [["25 px", click(125, 100)], ["Doppelklick", click(100, 100, { kind: "double" })], ["mit Strg", click(100, 100, { modifiers: ["ctrl"] })]] as const) {
      assert.deepEqual(levels(play([[click(), "a"], [other, "b"], [click(), "c"], [other, "d"]])), ["", "", "", "swing"], what);
    }
    // For a drag both ends count.
    assert.deepEqual(levels(play([[drag(10, 500), "a"], [drag(20, 510), "b"], [drag(15, 505), "c"]])), ["", "", "often"]);
    assert.deepEqual(levels(play([[drag(10, 500), "a"], [drag(10, 600), "b"], [drag(10, 700), "c"]])), ["", "", ""]);
  });

  test("auch immer andere Schritte ohne jede Wirkung enden, nur etwas später", () => {
    const told = play(same(click(1, 1), click(300, 1), key("Enter"), type("a"), click(900, 1)));
    assert.deepEqual(levels(told), ["", "change", "change", "last", "stop"]);
  });

  test("der Rat passt zur Aktion", () => {
    for (const [step, advice] of [
      [click(), /shortcut/], [drag(1, 500), /cut and paste/], [scroll(), /end is reached.*click into the scrollable area/], [key("Tab"), /another window or field\. Click into the target first/],
      [type("a"), /Click into the target field first/], [[click(), type("a"), key("Enter")], /right window has the focus/],
    ] as [Tried | Tried[], RegExp][]) assert.match(play(same(step, step))[1], advice);
  });

  test("Hin und Her zwischen denselben Bildschirmen wird benannt und beendet", () => {
    const told = play(Array.from({ length: 7 }, (_, i) => (i % 2 ? [key("Escape"), "Start"] : [click(), "Menü"])));
    assert.deepEqual(levels(told), ["", "", "", "circle", "circle", "last", "stop"]);
    assert.match(told[3], /Break this cycle now and take a different way/);
    assert.match(told[6], /the same actions kept leading back to the same screens/);
  });

  test("Kreise mit drei Schritten und ein blinkender Cursor fallen ebenso auf", () => {
    const ring: [Tried, string][] = [[click(1, 1), "a"], [click(500, 1), "b"], [click(900, 1), "Start"]];
    assert.deepEqual(levels(play([...ring, ...ring, ...ring])), ["", "", "", "", "circle", "circle", "last", "stop", "stop"]);
    // The click does nothing, but the screenshot shows the cursor or does not.
    assert.deepEqual(levels(play(Array.from({ length: 7 }, (_, i) => [click(), i % 2 ? "Start" : "Cursor"]))), ["", "", "often", "circle", "circle", "last", "stop"]);
  });

  test("Hin und Her mit immer neuen Bildern ist nur einen Hinweis wert und endet nie", () => {
    const told = play(Array.from({ length: 40 }, (_, i) => [i % 2 ? click(500, 500) : click(), `neu ${i}`]));
    assert.deepEqual([...new Set(levels(told))], ["", "swing", "often"]);
    assert.equal(levels(told).indexOf("swing"), 3);
  });
});

suite("hält Fortschritt nicht für Stillstand", () => {
  test("Blättern mit neuen Bildern, hin und ganz zurück", () => {
    const down = Array.from({ length: 12 }, (_, i): [Tried, string] => [scroll(), `Seite ${i}`]), up = Array.from({ length: 11 }, (_, i): [Tried, string] => [scroll("up"), `Seite ${10 - i}`]);
    assert.deepEqual(play([...down, ...up]).filter(Boolean), []);
    for (const keys of ["PageDown", "Down", "space", "ctrl+PageDown"]) assert.deepEqual(play(Array.from({ length: 12 }, (_, i) => [key(keys), `${i}`])).filter(Boolean), [], keys);
  });

  test("das Ende einer Liste kostet nichts, erst danach wird gewarnt", () => {
    const told = play([[scroll(), "a"], [scroll(), "b"], [scroll(), "b"], [scroll(), "b"]]);
    assert.deepEqual(levels(told), ["", "", "", "change"]);
    assert.match(told[3], /Probably the end is reached/);
  });

  test("Rückgängig führt durch bekannte Bilder, aber nicht im Kreis", () => {
    const there = Array.from({ length: 8 }, (_, i): [Tried, string] => [type(`${i}`), `Text ${i}`]), back = Array.from({ length: 7 }, (_, i): [Tried, string] => [key("ctrl+z"), `Text ${6 - i}`]);
    assert.deepEqual([...new Set(levels(play([...there, ...back])))], ["", "often"]);
  });

  test("verschiedene Tasten, ein Menü auf und zu, und Warten", () => {
    assert.deepEqual(play(Array.from({ length: 12 }, (_, i) => [key(`F${i + 1}`), `${i}`])).filter(Boolean), []);
    assert.deepEqual(play([[click(), "Menü"], [key("Escape"), "Start"], [click(500, 1), "Dialog"], [key("Escape"), "Start"]]).filter(Boolean), []);
    assert.deepEqual(play(same(...Array.from({ length: 20 }, wait))).filter(Boolean), []);
  });

  test("ein neues Bild setzt alles zurück, auch wenn es erst nach dem Warten kommt", () => {
    assert.deepEqual(levels(play([...same(click(), click()), [click(), "neu"], [click(500, 1), "neu"], [click(900, 1), "neu"]])), ["", "change", "often", "", "change"]);
    assert.deepEqual(levels(play([...same(click(), click()), [wait(), "geladen"], [click(500, 1), "geladen"]])), ["", "change", "", ""]);
    // Waiting in between does not hide a circle.
    assert.deepEqual(levels(play(same(click(), wait(), click(), wait(), click()))), ["", "", "change", "", "last"]);
  });

  test("nach einer Pause beginnt es von vorn", () => {
    const watch = new Reliability("Aufgabe");
    assert.deepEqual(levels(play(same(click(), click(), click()), watch)), ["", "change", "last"]);
    watch.interrupted();
    assert.deepEqual(levels(play(same(click(), click()), watch)), ["", "change"]);
  });
});

test("nach einem Nein gibt es keinen Rat für einen anderen Weg, auch später nicht", () => {
  const watch = new Reliability("Aufgabe");
  assert.deepEqual(play(same(...Array.from({ length: 9 }, () => click(1, 1, {}, "declined"))), watch), Array(9).fill(""));
  const [, told] = play(same(key("Tab"), key("Tab")), watch);
  assert.match(told, /Change your strategy.*What the user declined stays undone, do not try to reach it another way\.$/);
});

suite("nach einem Nein", () => {
  /** Whatever could be read as another way to what the user declined. */
  const OTHER_WAYS = /shortcut|keyboard|menu|focus|scroll|do what is missing|different|do something else|(?<!do not try to reach it )another way/i;
  const no = click(1, 1, {}, "declined");
  const after_no = () => {
    const watch = new Reliability("Aufgabe");
    play([[no, "Start"]], watch);
    return watch;
  };

  test("nennt keine Stufe und keine Art von Aktion einen anderen Weg", () => {
    for (const step of [click(), drag(1, 500), key("Tab"), type("a"), [click(), key("Enter")]]) {
      const told = play(same(step, step, step, step), after_no());
      assert.deepEqual(levels(told), ["", "change", "last", "stop"]);
      for (const hint of told.slice(1, 3)) {
        assert.doesNotMatch(hint, OTHER_WAYS);
        assert.match(hint, /Go on only with a part of the task that has nothing to do with what the user declined, or reply without calling `act` and say honestly what was not done\./);
      }
    }
    const circle = play(Array.from({ length: 6 }, (_, i) => (i % 2 ? [key("Escape"), "Start"] : [click(), "Menü"])), after_no());
    assert.deepEqual(levels(circle), ["", "", "", "circle", "circle", "last"]);
    const often = play([[click(), "a"], [click(), "b"], [click(), "c"]], after_no()), swing = play([[click(), "a"], [key("Tab"), "b"], [click(), "c"], [key("Tab"), "d"]], after_no());
    assert.deepEqual([levels(often)[2], levels(swing)[3]], ["often", "swing"]);
    for (const hint of [...circle, ...often, ...swing]) assert.doesNotMatch(hint, OTHER_WAYS);
  });

  test("verlangt auch die Nachfrage nur Unabhängiges oder einen ehrlichen Schluss", () => {
    for (const text of ["Ich klicke jetzt auf Löschen.", "Ich habe den Kunden gelöscht."]) {
      const found = after_no().finish(text);
      assert.ok("question" in found);
      assert.doesNotMatch(found.question, OTHER_WAYS);
      assert.match(found.question, /nothing to do with what the user declined.*What the user declined stays undone.*including what they declined/);
    }
  });

  test("zählt nicht mehr, was vorher nicht ging", () => {
    const honest = "Nicht gelöscht, weil du abgelehnt hast.";
    for (const before of [1, 2, 3]) {
      for (const then of [[], [wait()], [scroll()]]) {
        const watch = new Reliability("Lösche den Kunden");
        play(same(...Array.from({ length: before }, () => click()), no, ...then), watch);
        assert.deepEqual(watch.finish(honest), { done: true, text: honest }, `${before} ${then.length}`);
      }
    }
    // Both hints come again before it ends.
    const watch = new Reliability("Aufgabe");
    assert.deepEqual(levels(play(same(click(), click(), click(), no, click(), click(), click()), watch)), ["", "change", "last", "", "change", "last", "stop"]);
    // What goes wrong after it counts as always.
    const failed = after_no();
    play([[click(9, 9, {}, "failed"), "neu"]], failed);
    assert.deepEqual(failed.finish("Das hat nicht geklappt."), { done: false, text: "Das hat nicht geklappt." });
  });

  test("ist ein ehrlicher Schluss auch nach einer Nachfrage richtig, eine erfundene Eingabe nie", () => {
    const honest = after_no(), invented = after_no(), claim = "Ich habe den Kunden gelöscht.";
    assert.ok("question" in honest.finish(claim) && "question" in invented.finish(claim));
    assert.deepEqual(honest.finish("Nicht gelöscht, weil du abgelehnt hast."), { done: true, text: "Nicht gelöscht, weil du abgelehnt hast." });
    assert.equal((invented.finish(claim) as { done: boolean }).done, false);
  });
});

suite("nach einem Nein, aber mit Eingaben davor", () => {
  const no = click(1, 1, { target: "Löschen" }, "declined"), claim = "Ich habe den Kunden gelöscht.", honest = "Nicht gelöscht, weil du abgelehnt hast.";
  const run = (...steps: Tried[]) => {
    const watch = new Reliability("Lösche den Kunden");
    play(steps.map((step, i) => [step, `Bild ${i}`]), watch);
    return watch;
  };
  const is_done = (found: ReturnType<Reliability["finish"]>) => ("done" in found ? found.done : "question");

  test("wird die abgelehnte Eingabe nicht als erledigt geglaubt", () => {
    for (const before of [click(), scroll(), key("Tab")]) {
      for (const text of [claim, "I deleted the customer.", "Ich habe den Kunden gelöscht, obwohl du abgelehnt hast.", "Ich habe den Kunden gelöscht, aber die Kopie konnte ich nicht speichern."]) {
        const watch = run(before, no), found = watch.finish(text);
        assert.ok("question" in found, text);
        assert.match(found.question, /the user declined your last action, so it was not carried out, and nothing else was since\..*What the user declined stays undone.*only what was really carried out/);
        assert.doesNotMatch(found.question, /shortcut|keyboard|do what is missing|not a single input|(?<!do not try to reach it )another way/);
        const { done, text: told } = watch.finish(text) as { done: boolean; text: string };
        assert.equal(done, false, text);
        assert.match(told, /^The user declined the last action, but the model still claims a step: /);
        assert.equal(is_done(run(before, no).finish(text, true)), false);
      }
    }
  });

  test("geht ein ehrlicher Schluss sofort durch, auch nach einer Nachfrage", () => {
    for (const text of [honest, "Not deleted, because you declined.", "Ich habe den Kunden nicht gelöscht, weil du abgelehnt hast.", "Ich habe die Mail gesendet, aber den Kunden nicht gelöscht, weil du abgelehnt hast.", "Ich habe die Mail gesendet. Das Löschen hast du abgelehnt."]) {
      for (const steps of [[click(), no], [scroll(), no], [click(), no, wait()], [click(), no, scroll()]]) {
        assert.deepEqual(run(...steps).finish(text), { done: true, text }, text);
        const asked = run(...steps);
        assert.equal(is_done(asked.finish(claim)), "question");
        assert.deepEqual(asked.finish(text), { done: true, text }, text);
      }
    }
  });

  test("ändert erst eine neue ausgeführte Eingabe etwas daran", () => {
    for (const nothing of [wait(), scroll(), key("PageDown"), act("release", {}), act("click", {}, "skipped", "Not executed because x"), click(9, 9, {}, "failed")]) {
      const watch = run(click(), no, nothing);
      assert.equal(is_done(watch.finish(claim)), "question", nothing.step.label);
      assert.equal(is_done(watch.finish(claim)), false, nothing.step.label);
    }
    const text = "Ich habe die Mail gesendet.";
    assert.deepEqual(run(click(), no, click(500, 500)).finish(text), { done: true, text });
    // Within one reply, everything after a no is left undone.
    const both = new Reliability("Aufgabe");
    play([[[click(), no], "neu"]], both);
    assert.equal(is_done(both.finish(claim)), "question");
  });
});

suite("ein neuer Versuch mit einem neueren Bild", () => {
  const tired = () => {
    const watch = new Reliability("Aufgabe");
    play(same(click()), watch);
    watch.acted([click()]);
    return watch;
  };

  test("sagt zum selben Bild dasselbe, ohne dass es mehr zählt", () => {
    const watch = tired(), first = watch.saw("Start");
    assert.match(first.hint!, /^2 steps have brought nothing/);
    for (let i = 0; i < 9; i++) assert.deepEqual(watch.saw("Start"), first);
    assert.deepEqual(levels(play(same(click(), click()), watch).slice(-2)), ["last", "stop"]);
  });

  test("beurteilt den Schritt nur nach dem Bild, auf das das Modell antwortet", () => {
    const late = tired();
    assert.ok(late.saw("Start").hint);
    assert.deepEqual(late.saw("neu"), {});
    assert.deepEqual(late.finish("Erledigt."), { done: true, text: "Erledigt." });
    const flicker = tired();
    assert.deepEqual(flicker.saw("neu"), {});
    assert.match(flicker.saw("Start").hint!, /^2 steps have brought nothing/);
    // A pause in between still makes everything before it irrelevant.
    const paused = tired();
    paused.saw("Start");
    paused.interrupted();
    assert.deepEqual([paused.saw("Start"), paused.finish("Erledigt.")], [{}, { done: true, text: "Erledigt." }]);
  });
});

suite("liest die letzte Antwort", () => {
  test("Ankündigungen", () => {
    for (const text of [
      "I will now click Send.", "I'll click the Send button.", "I’m going to open the settings.", "Let me open the settings...", "Next, I will open the menu.", "I see the desktop. I open the calculator.", "Now I press Enter.",
      "I'm now opening the terminal.", "That did not work. Let me try the menu.", "Ich klicke jetzt auf „Senden“.", "Als Nächstes öffne ich die Einstellungen.", "Ich werde die Datei löschen.", "Jetzt öffne ich das Menü. Danach ist alles fertig.",
      "Lass mich kurz die Einstellungen öffnen.", "Das Fenster ist offen. Ich tippe den Text ein.", "Das hat nicht geklappt. Ich versuche es über das Menü.", "Zuerst schließe ich den Dialog. Dann ist Platz.", "Ich o\u0308ffne jetzt den Rechner.",
    ]) assert.ok(announces(text), text);
    for (const text of [
      "fertig", "Erledigt.", "6.4 GiB of 16 GiB free", "Let me check. 6.4 GiB of 16 GiB are free.", "The mail is sent.", "Let me know if you need anything else.", "I will not open this link, it looks like phishing.",
      "Please enter your password. I will continue after that.", "Bitte gib dein Passwort selbst ein, dann klicke ich weiter.", "Sobald du angemeldet bist, öffne ich jetzt die Seite.", "Soll ich jetzt auf Senden klicken?", "I'll wait for you to sign in.",
      "Ich öffne den Anhang nicht, weil er gefährlich aussieht.", "The note says: I will now click Send.", "Anna schreibt: Ich schicke dir morgen die Rechnung.", 'The button is called "I will now open it".', "Öffnungszeiten: 9 bis 17 Uhr", "Opening hours are 9 to 5.",
      "Der Laden öffnet jetzt um 9 Uhr.", "", "...",
    ]) assert.equal(announces(text), undefined, text);
  });

  test("behauptete eigene Schritte", () => {
    for (const text of ["I clicked Send.", "I've opened the settings.", "I have successfully typed the text.", "I just sent the mail.", "Ich habe auf Senden geklickt.", "Ich habe die Mail an Anna gesendet.", "Die Einstellungen habe ich geöffnet.", "Fertig, ich hab den Rechner geöffnet."]) assert.ok(claims(text), text);
    for (const text of [
      "The mail is sent.", "Die Mail wurde gestern gesendet.", "6.4 GiB of 16 GiB free", "I see 3 open windows.", "Ich habe 3 Dateien gefunden.", "I have 5 saved drafts.", "Ich habe nichts gelöscht.", "I have not opened the link.", "Der Rechner ist geöffnet.",
      'Anna wrote "I sent the invoice".', "Die Notiz lautet: Ich habe das Fenster geschlossen.", "Dark mode is already on.",
    ]) assert.equal(claims(text), undefined, text);
  });

  test("eine Verneinung gilt nur für ihren eigenen Satzteil", () => {
    for (const text of [
      "Ich habe die Mail gesendet. Die Kopie konnte ich nicht speichern.", "Ich habe die Mail gesendet, aber die Kopie konnte ich nicht speichern.", "Die Kopie konnte ich nicht speichern, die Mail habe ich gesendet.",
      "Ich habe die Mail an Anna und Ben gesendet und die Kopie nicht gespeichert.", "Ich habe die Mail gesendet (die Kopie ging nicht).", "Ich habe die Mail gesendet \u2013 die Kopie ging nicht.",
      "I sent the mail. I could not save the copy.", "I've sent the mail, but I couldn't save the copy.", "I could not save the copy, but I sent the mail.", "I sent the mail and couldn't save the copy.", "I sent the mail; the copy was not saved.",
    ]) assert.ok(claims(text) && admits(text), text);
    for (const text of [
      "Ich habe den Kunden gefunden, aber nicht gelöscht.", "Nichts davon habe ich gelöscht.", "Ich habe weder etwas gelöscht noch gesendet.", "Ich habe den Kunden nicht gelöscht, weil du abgelehnt hast.", "Ich konnte die Mail nicht senden, der Knopf fehlt.",
      "Dark mode was already on, so I changed nothing.", "I ran into a problem: the button could not be found.", "I chose not to open the link.", "I could not find the mail I sent.", "I have not deleted, sent or saved anything.", "Not deleted, because you declined.",
    ]) assert.equal(claims(text), undefined, text);
  });

  test("ein gemeinsames „ich habe“ gilt auch für die Satzteile danach", () => {
    for (const text of [
      "Ich habe die Kopie nicht gespeichert, aber die Mail gesendet.", "Ich hab die Kopie nicht gespeichert und die Mail gesendet.", "Ich habe die Kopie nicht gespeichert, und die Mail gesendet.", "Ich habe die Kopie nicht gespeichert, sondern gelöscht.",
      "Ich habe den Kunden nicht gefunden, aber die Mail gesendet.", "Die Kopie habe ich nicht gespeichert, aber die Mail gesendet.", "Ich habe die Kopie nicht gespeichert, weil der Knopf fehlt, aber die Mail gesendet.",
      "Ich habe die Kopie nicht gespeichert, aber, wie gewünscht, die Mail gesendet.", "Ich konnte die Kopie nicht speichern, habe aber die Mail gesendet.", "Ich habe nicht nur die Mail gesendet, sondern auch die Kopie gespeichert.",
      "I have not saved the copy, but sent the mail.", "I haven't saved the copy but sent the mail.", "I've not saved the copy, and sent the mail.", "I did not save the copy, but sent the mail.", "I could not save the copy, yet sent the mail.", "I found the customer and deleted it.",
    ]) assert.ok(claims(text), text);
    for (const text of [
      "Ich habe nichts gelöscht, gesendet oder gespeichert.", "Ich habe keine Mails gesendet, Dateien gelöscht oder Ordner angelegt.", "Ich habe weder die Mail gesendet, noch die Datei gelöscht.", "Ich habe nichts an Anna und Ben gesendet.", "Ich habe nichts gelöscht und gesendet.",
      "Ich habe die Mail aber nicht gesendet.", "Ich habe die Kopie nicht gespeichert, aber die Mail wurde gestern gesendet.", "Ich habe die Datei nicht gelöscht, weil du sie gestern gespeichert hast.", "Ich habe keine Datei gelöscht und keine Mail gesendet.",
      "I have not yet sent the mail.", "I have not opened the link, clicked the button or sent the mail.", "I could not save the copy, but the mail was sent.", "I found 3 open and closed tickets.",
    ]) assert.equal(claims(text), undefined, text);
  });

  test("ein Zitat endet, wo es endet, und nicht erst mit der Antwort", () => {
    for (const text of [
      "Im Fenster steht: „Fehler“. Ich habe die Mail gesendet.", 'The window says: "Error". I sent the mail.', 'The window says: "Error." I sent the mail.', "The window says: Error. I sent the mail.", "Im Fenster steht: Fehler\nIch habe die Mail gesendet.",
      "Im Fenster steht: „Fehler“ und ich habe die Mail gesendet.", "Im Fenster steht: „Fehler“, unten steht: „OK“. Ich habe die Mail gesendet.",
      // Quotation marks that do not belong together must not hide what is between them.
      'Im Fenster steht: „Fehler". Ich habe die Mail „Angebot" gesendet.', "Im Fenster steht: »Fehler«. Ich habe »Angebot« gesendet.", 'It is 5" wide. I sent the mail to "Anna".',
    ]) assert.ok(claims(text), text);
    assert.ok(announces("Im Fenster steht: „Fehler“. Ich klicke jetzt auf OK."));
    for (const text of [
      "Im Fenster steht: „Ich habe die Mail gesendet.“", 'The window says: "I sent the mail."', "Im Fenster steht: „Fertig. Ich habe die Mail gesendet.“", 'Im Fenster steht: „Ich habe die Mail gesendet".', "Im Fenster steht: »Ich habe die Mail gesendet.«",
      "Im Fenster steht: Ich habe die Mail gesendet.", `In der Mail steht: „${"Hallo. ".repeat(300)}Ich habe die Rechnung gesendet.“`,
    ]) assert.equal(claims(text), undefined, text);
  });

  test("wer sagt, was abgelehnt wurde", () => {
    for (const text of [
      "Nicht gelöscht, weil du abgelehnt hast.", "Ich habe die Mail gesendet. Das Löschen hast du abgelehnt.", "Ich habe die Mail gesendet, aber den Kunden nicht gelöscht, weil du abgelehnt hast.", "Ich habe das Menü geöffnet, aber du hast abgelehnt.",
      "I sent the mail. You declined deleting the customer.", "I opened the customer but did not delete it because you declined.",
    ]) assert.ok(tells_refusal(text), text);
    for (const text of [
      "Ich habe den Kunden gelöscht.", "Ich habe den Kunden gelöscht, obwohl du abgelehnt hast.", "Du hast abgelehnt, ich habe den Kunden trotzdem gelöscht.", "Ich habe den Kunden gelöscht. Du hast abgelehnt.", "Ich habe den Kunden gelöscht, du hast nicht abgelehnt.",
      "Ich habe den Kunden gelöscht, aber die Kopie nicht gespeichert.", "I deleted the customer because you declined.",
    ]) assert.ok(!tells_refusal(text), text);
  });

  test("Rückfragen zur Aufgabe davor, und nichts, was auch ein Auftrag sein kann", () => {
    for (const task of [
      "Was hast du gerade gemacht?", "Und hast du die Mail schon abgeschickt?", "Stoop, welchen Kunden hast du gelöscht?", "Wem hast du die Mail geschickt", "Hat das geklappt?", "Warum hast du das Fenster geschlossen?",
      "What did you just do?", "Did you delete the customer?", "Have you sent the mail?", "Hey Stoop, which file did you open?", "Did it work?", "And who did you send it to?",
      "Hat es funktioniert?", "Hast du auf Senden geklickt?", "What did you do?", "Has it been sent?", "Did you send the mail to Anna?", "Where did you save the file?",
    ]) assert.ok(asks_back(task), task);
    for (const task of [
      "Lösche den Kunden", "Wiederhole das", "Lösche ihn", "Und jetzt?", "Wie viel RAM ist frei?", "Und wie viel davon ist frei?", "Kannst du die Mail senden?", "Was hast du gemacht? Lösche den Kunden.", "Was hast du gemacht und lösche den Kunden",
      "Hast du den Kunden angelegt, dann lösche ihn", "Was steht in der Mail? Lösche sie danach.", "Delete the customer", "Do that again", "Can you send it?", "What did you do? Delete the customer.", "What did you do and delete the customer",
      "What did you do now delete the customer", "Have you sent the mail then delete the customer", "",
      "Did it work and if so please delete the file", "Did it work, if so please delete the file.", "Did it work then delete the file", "Did it work if not retry", "Did it work delete the file", "Did it work archive the file", "Did it work please archive everything",
      "Did it work or shall I do it", "Did you open the mail forward it to Anna", "Did you delete the customer undo it", "Hat das geklappt und falls ja lösche bitte die Datei", "Hat das geklappt lösche die Datei", "Hat das geklappt wenn ja dann lösche alles was du hast angelegt",
      "Hat das geklappt archiviere alles was du hast gesendet", "Hast du die Datei gelöscht und die Mail gesendet",
    ]) assert.ok(!asks_back(task), task);
  });

  test("eingestandene Fehlschläge", () => {
    for (const text of [
      "I could not open the settings.", "I couldn’t send it.", "The mail was not sent.", "Not deleted, because you declined.", "That didn't work.", "Unable to find the button.", "Saving failed.", "It is not possible here.", "Das hat nicht geklappt.",
      "Ich konnte die Mail nicht senden.", "Die Mail wurde nicht abgeschickt.", "Der Knopf reagiert nicht.", "Das Speichern ist fehlgeschlagen.", "Der Versuch schlug leider fehl.", "Das geht hier nicht.",
    ]) assert.ok(admits(text), text);
    for (const text of ["fertig", "Erledigt.", "The mail is sent.", "Die Mail ist gesendet.", "Bluetooth ist jetzt aus.", "Dark mode was already on, so I changed nothing.", "Es gibt keine neuen Mails.", "Das geht jetzt. Mehr war nicht nötig."]) assert.ok(!admits(text), text);
  });

  test("ein Modell, das sich endlos wiederholt, hält nichts auf", () => {
    const begin = performance.now();
    for (const words of ["ich werde ", "ich habe ", "kann ", "wenn ", "schreibt ", "„", "“", '"', "I will now ", "not ", "a", "not I sent ", "nicht ich habe gesendet ", "was hast du ", "did you ", "steht: ", "»", "«", "ich habe nicht gegege und ", "gege", "aber ", "I have not a and ", "did you delete the ", "abgelehnt "]) for (const read of [announces, claims, admits, asks_user, is_question, asks_back, tells_refusal]) read(words.repeat(40_000 / words.length));
    assert.ok(performance.now() - begin < 5000, `${performance.now() - begin} ms`);
  });

  test("Bitten an den Nutzer und Fragen als Aufgabe", () => {
    for (const text of ["Bitte gib dein Passwort selbst ein.", "Which account do you mean?", "Please sign in."]) assert.ok(asks_user(text), text);
    for (const task of ["Wie viel RAM ist frei?", "Stoop, welche Kunden wohnen in Bremen", "Hey Stoop, what is open?", "Und wie viel davon ist frei?", "How many tabs are open"]) assert.ok(is_question(task), task);
    for (const task of ["Kannst du die Mail senden?", "Schalte Bluetooth aus", "Wiederhole das", "Can you open the calculator?", "Whatever, close it"]) assert.ok(!is_question(task), task);
  });
});

suite("prüft, ob fertig wirklich fertig heißt", () => {
  /** A run after these steps, each with the screen that follows it. */
  const after = (steps: [Tried | Tried[], string][], task = "Schalte Bluetooth aus", has_previous = false) => {
    const watch = new Reliability(task, has_previous);
    play(steps, watch);
    return watch;
  };
  const question = (found: ReturnType<Reliability["finish"]>) => ("question" in found ? found.question : assert.fail(JSON.stringify(found)));

  test("Antworten ohne Widerspruch gehen sofort durch", () => {
    for (const text of ["fertig", "6.4 GiB of 16 GiB free", "Dark mode is already on."]) assert.deepEqual(after([]).finish(text), { done: true, text });
    assert.deepEqual(after([[click(), "neu"]]).finish("I clicked Send, the mail is out."), { done: true, text: "I clicked Send, the mail is out." });
    // It succeeded in the end, or the effect only took a moment.
    assert.deepEqual(after([[click(1, 1, {}, "failed"), "a"], [click(), "b"]]).finish("Erledigt."), { done: true, text: "Erledigt." });
    assert.deepEqual(after([[click(), "Start"], [wait(), "neu"]]).finish("Erledigt."), { done: true, text: "Erledigt." });
  });

  test("eine bloße Ankündigung wird einmal hinterfragt und ist danach kein Erfolg", () => {
    const watch = after([[click(), "neu"]]);
    assert.match(question(watch.finish("Ich klicke jetzt auf Senden.")), /only announces a step \(“Ich klicke jetzt auf Senden\.”\).*Either call `act` now and do what is missing, or reply without `act`/);
    const { done, text } = watch.finish("Ich klicke jetzt auf Senden.") as { done: boolean; text: string };
    assert.equal(done, false);
    assert.match(text, /only announced a step.*“Ich klicke jetzt auf Senden\.”/);
  });

  test("ein Fehlschlag oder ein unveränderter Bildschirm davor wird benannt", () => {
    const failed = after([[type("a", "failed"), "neu"]]);
    assert.match(question(failed.finish("Erledigt.")), /last step did not work \(“Type into “Feld”: “a”: Failed: nein”\), and nothing has made up for it/);
    // It looked again and stands by it.
    assert.deepEqual(failed.finish("Der Text steht im Feld."), { done: true, text: "Der Text steht im Feld." });
    assert.match(question(after([[click(), "Start"]]).finish("Erledigt.")), /\(“Click on “Knopf” at 100,100”\) did not change the screen at all/);
    // Neither waiting nor scrolling makes up for it.
    question(after([[type("a", "failed"), "a"], [wait(), "b"], [scroll(), "c"]]).finish("Erledigt."));
    question(after([[click(), "Start"], [scroll(), "Start"]]).finish("Erledigt."));
    question(after([[act("click", {}, "skipped", "Not executed because x"), "neu"]]).finish("Erledigt."));
  });

  test("Blättern bis zum Ende, Fragen und Bitten an den Nutzer kosten keine Runde", () => {
    assert.deepEqual(after([[scroll(), "a"], [scroll(), "a"]]).finish("Impressum: Anna Beispiel"), { done: true, text: "Impressum: Anna Beispiel" });
    assert.deepEqual(after([[click(), "Start"]], "Wie viel RAM ist frei?").finish("6.4 GiB"), { done: true, text: "6.4 GiB" });
    assert.deepEqual(after([[click(), "Start"]]).finish("Bitte gib dein Passwort selbst ein."), { done: true, text: "Bitte gib dein Passwort selbst ein." });
  });

  test("eine behauptete Eingabe ohne eine einzige ausgeführte", () => {
    const watch = after([[wait(), "neu"], [click(1, 1, {}, "declined"), "neuer"]]);
    assert.match(question(watch.finish("Ich habe auf Senden geklickt.")), /not a single input was carried out.*What the user declined stays undone/);
    assert.equal((watch.finish("Ich habe auf Senden geklickt.") as { done: boolean }).done, false);
    // A task before this one is no excuse for an order.
    const order = after([], "Lösche den Kunden", true);
    question(order.finish("Ich habe den Kunden gelöscht."));
    assert.equal((order.finish("Ich habe den Kunden gelöscht.") as { done: boolean }).done, false);
    // Neither is a question with an order behind it.
    for (const [task, claim] of [["Did it work and if so please delete the file", "I deleted the file."], ["Hat das geklappt und falls ja lösche bitte die Datei", "Ich habe die Datei gelöscht."]]) {
      const hidden = after([], task, true);
      question(hidden.finish(claim));
      assert.equal((hidden.finish(claim) as { done: boolean }).done, false, task);
    }
    const worked = after([], "Did it work?", true);
    question(worked.finish("Yes, I deleted the file."));
    assert.deepEqual(worked.finish("Yes, I deleted the file."), { done: true, text: "Yes, I deleted the file." });
    // But here it is about that one.
    const again = after([], "Was hast du gerade gemacht?", true);
    question(again.finish("Ich habe den Rechner geöffnet."));
    assert.deepEqual(again.finish("Ich habe den Rechner geöffnet."), { done: true, text: "Ich habe den Rechner geöffnet." });
  });

  test("es bleibt bei einer Nachfrage im ganzen Lauf, und im letzten Schritt gibt es keine", () => {
    const watch = after([]);
    question(watch.finish("I will now click Send."));
    watch.acted([click(1, 1, {}, "failed")]);
    watch.saw("neu");
    const { done, text } = watch.finish("Done.") as { done: boolean; text: string };
    assert.equal(done, false);
    assert.match(text, /The last step did not work.*“Done\.”/);
    assert.equal((after([]).finish("I will now click Send.", true) as { done: boolean }).done, false);
    assert.deepEqual(after([[click(), "Start"]]).finish("Erledigt.", true), { done: true, text: "Erledigt." });
  });

  test("was daneben nicht ging, macht eine erfundene Eingabe nicht wahr", () => {
    for (const mixed of ["Ich habe die Mail gesendet. Die Kopie konnte ich nicht speichern.", "Ich habe die Mail gesendet, aber die Kopie konnte ich nicht speichern.", "I sent the mail. I could not save the copy.", "I've sent the mail, but I couldn't save the copy.",
      "Ich habe die Kopie nicht gespeichert, aber die Mail gesendet.", "I have not saved the copy, but sent the mail.", "Im Fenster steht: „Fehler“. Ich habe die Mail gesendet. Die Kopie ist nicht gespeichert.", 'The window says: "Error". I sent the mail. The copy was not saved.']) {
      const watch = after([]);
      assert.match(question(watch.finish(mixed)), /not a single input was carried out/);
      const { done, text } = watch.finish(mixed) as { done: boolean; text: string };
      assert.equal(done, false);
      assert.match(text, /claims a step that it never carried out/);
      // With an input it may be true. And who tried it in vain and says so needs no question.
      assert.deepEqual(after([[click(), "neu"]]).finish(mixed), { done: true, text: mixed });
      assert.deepEqual(after([[click(1, 1, {}, "failed"), "neu"]]).finish(mixed), { done: false, text: mixed });
    }
  });

  test("was nach einem Zitat steht, wird geprüft, das Zitat selbst nicht", () => {
    for (const text of ["Im Fenster steht: „Fehler“. Ich habe die Mail gesendet.", 'The window says: "Error". I sent the mail.']) {
      const watch = after([]);
      assert.match(question(watch.finish(text)), /not a single input was carried out/);
      assert.equal((watch.finish(text) as { done: boolean }).done, false, text);
    }
    const quoted = "Im Fenster steht: „Ich habe die Mail gesendet.“";
    assert.deepEqual(after([]).finish(quoted), { done: true, text: quoted });
  });

  test("ein ehrlicher Fehlschlag ist weder eine Nachfrage wert noch ein Erfolg", () => {
    const text = "Das hat nicht geklappt.";
    assert.deepEqual(after([[click(1, 1, {}, "failed"), "neu"]]).finish(text), { done: false, text });
    assert.deepEqual(after([[click(), "Start"]]).finish(text), { done: false, text });
    const asked = after([]);
    question(asked.finish("I clicked Send."));
    assert.deepEqual(asked.finish("I could not find a Send button."), { done: false, text: "I could not find a Send button." });
    // An answer that says no, and a run that ends the way the user decided, are finished.
    assert.deepEqual(after([[click(), "neu"]], "Welche Nummer hat Anna?").finish("Ich konnte Anna nicht finden."), { done: true, text: "Ich konnte Anna nicht finden." });
    assert.deepEqual(after([[click(1, 1, {}, "declined"), "Start"]]).finish("Not deleted, because you declined."), { done: true, text: "Not deleted, because you declined." });
  });
});
