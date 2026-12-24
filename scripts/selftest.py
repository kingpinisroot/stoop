#!/usr/bin/env python3
"""Funktionstest des Daemons gegen ein eigenes Vollbildfenster, etwa eine Minute.

Das Fenster protokolliert jede Eingabe. Geklickt und getippt wird nur, solange der Screenshot
zeigt, dass es wirklich vorne liegt. Beim ersten Lauf erscheint vorher der Freigabedialog von GNOME.

Mit `--ask` läuft stattdessen nur der Teil, den ein Mensch prüfen muss: zweimal „Allow“ klicken.
"""

import argparse
import base64
import io
import random
import statistics
import subprocess
import threading
import time
import traceback

import gi

gi.require_version("Gdk", "4.0")
gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk
from PIL import Image

from stoopd import Client, RpcError, accessibility, cpu_seconds, start_daemon, video_nodes

MARK = (255, 0, 255)
TEXT, HTML = "text/plain;charset=utf-8", "text/html"


# Eingaben, die lange genug dauern, um sie mittendrin anzuhalten.
RUNNING = (
    ("beim Scrollen", "scroll", ("input.pointer", {"action": "scroll", "x": 300, "y": 100, "dy": 50})),
    ("mitten im Tastenkürzel", "key", ("input.key", {"keys": "ctrl+shift+F9"})),
    ("mitten im Klick", "press", ("input.pointer", {"action": "click", "x": 300, "y": 100, "count": 3})),
)


class Window:
    """Vollbildfenster mit Farbmarken in den Ecken. Methoden mit `do` laufen im GTK-Thread."""

    def __init__(self, app):
        self.events = []
        self.window = Gtk.ApplicationWindow(application=app, title="stoop Selbsttest")
        area = Gtk.DrawingArea()
        area.set_draw_func(self.draw)
        self.view = Gtk.TextView(wrap_mode=Gtk.WrapMode.CHAR)
        box = Gtk.ScrolledWindow(child=self.view, halign=Gtk.Align.CENTER, valign=Gtk.Align.CENTER)
        box.set_size_request(700, 250)
        overlay = Gtk.Overlay(child=area)
        overlay.add_overlay(box)
        self.window.set_child(overlay)
        self.menu = Gtk.Popover(child=Gtk.Label(label="Alles löschen", width_request=200, height_request=60))
        self.menu.set_parent(overlay)

        def on(controller, **signals):
            controller.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
            overlay.add_controller(controller)
            for name, handler in signals.items():
                controller.connect(name.replace("_", "-"), handler)

        def pressed(gesture, n, x, y):
            button = gesture.get_current_button()
            self.log("press", x=x, y=y, n=n, button=button)
            if button == 3:
                spot = Gdk.Rectangle()
                spot.x, spot.y, spot.width, spot.height = int(x), int(y), 1, 1
                self.menu.set_pointing_to(spot)
                self.menu.popup()

        click = Gtk.GestureClick(button=0)
        on(
            click,
            pressed=pressed,
            released=lambda g, n, x, y: self.log("release", x=x, y=y, button=g.get_current_button()),
        )
        on(
            Gtk.EventControllerKey(),
            key_pressed=lambda _, key, code, state: self.log("key", key=Gdk.keyval_name(key), down=True),
            key_released=lambda _, key, code, state: self.log("key", key=Gdk.keyval_name(key), down=False),
        )
        flags = Gtk.EventControllerScrollFlags.BOTH_AXES | Gtk.EventControllerScrollFlags.DISCRETE
        on(Gtk.EventControllerScroll(flags=flags), scroll=lambda _, dx, dy: self.log("scroll", dx=dx, dy=dy))
        self.window.fullscreen()
        self.window.present()
        self.view.grab_focus()
        self.clipboard = self.window.get_clipboard()

    def log(self, kind, **data):
        self.events.append((time.monotonic(), kind, data))
        return False

    def draw(self, _, cr, width, height):
        cr.set_source_rgb(1, 1, 1)
        cr.paint()
        cr.set_source_rgb(*(c / 255 for c in MARK))
        for x in (0, width - 40):
            for y in (0, height - 40):
                cr.rectangle(x, y, 40, 40)
        cr.fill()

    def do(self, action):
        """Führt `action(fertig)` im GTK-Thread aus und wartet auf den Aufruf von `fertig(wert)`."""
        done, box = threading.Event(), []
        GLib.idle_add(lambda: action(lambda value=None: (box.append(value), done.set())) and False)
        if not done.wait(5):
            raise TimeoutError("GTK antwortet nicht")
        return box[0]

    def take(self, wait=0.25):
        """Ereignisse seit dem letzten Aufruf."""
        time.sleep(wait)
        events, self.events = self.events, []
        return events

    def until(self, kind, limit=1):
        """Wartet auf das erste Ereignis der Art, erst danach auf Nachzügler. Unter Last kommt es spät an."""
        end = time.monotonic() + limit
        while not any(k == kind for _, k, _ in self.events) and time.monotonic() < end:
            time.sleep(0.002)
        return self.take(0.03)

    def text(self):
        buffer = self.view.get_buffer()
        return self.do(lambda ok: ok(buffer.get_text(*buffer.get_bounds(), True)))

    def clear(self):
        self.do(lambda ok: ok((self.view.get_buffer().set_text(""), self.view.grab_focus())))

    def copy(self, content):
        """Legt `{typ: bytes}` in die Zwischenablage, `None` leert sie."""
        provider = None
        if content is not None:
            provider = Gdk.ContentProvider.new_union([Gdk.ContentProvider.new_for_bytes(t, GLib.Bytes.new(b)) for t, b in content.items()])
        self.do(lambda ok: ok(self.clipboard.set_content(provider)))

    def types(self):
        return {t for t in self.do(lambda ok: ok(self.clipboard.get_formats().get_mime_types())) or [] if "/" in t}

    def pasteboard(self):
        """Inhalt der Zwischenablage als `{typ: bytes}`."""
        return {t: self.read(t) for t in self.types()}

    def read(self, kind):
        def start(ok):
            def finished(clipboard, result):
                try:
                    stream, _ = clipboard.read_finish(result)
                    out = Gio.MemoryOutputStream.new_resizable()
                    flags = Gio.OutputStreamSpliceFlags.CLOSE_SOURCE | Gio.OutputStreamSpliceFlags.CLOSE_TARGET
                    out.splice_async(stream, flags, 0, None, lambda o, r: (o.splice_finish(r), ok(o.steal_as_bytes().get_data())))
                except GLib.Error as error:
                    ok(error.message)

            self.clipboard.read_async([kind], 0, None, finished)

        return self.do(start)


class Test:
    def __init__(self, window, daemon, client):
        self.window, self.daemon, self.client, self.failed = window, daemon, client, 0

    def check(self, name, good, detail=""):
        self.failed += not good
        print(f"{'ok  ' if good else 'FEHL'} {name}{f'  {detail}' if detail != '' else ''}", flush=True)
        return good

    def shot(self, client, **params):
        shot = client.call("capture.screenshot", **params)
        return shot, Image.open(io.BytesIO(base64.b64decode(shot["data"]))).convert("RGB")

    def in_front(self, client):
        """Nur wenn alle vier Farbmarken sichtbar sind, darf die Eingabe loslegen."""
        for _ in range(20):
            shot, image = self.shot(client)
            w, h = image.size
            corners = [image.getpixel(p) for p in ((15, 15), (w - 15, 15), (15, h - 15), (w - 15, h - 15))]
            # Farbton statt Helligkeit: Erweiterungen wie soft-brightness dunkeln auch den Bildstrom ab.
            if all(min(r, b) > 40 and g < 0.3 * r and abs(r - b) < 30 for r, g, b in corners):
                return shot
            time.sleep(0.25)
        raise SystemExit(f"Testfenster liegt nicht vorne (Ecken: {corners}), Test ohne Eingaben abgebrochen")

    def run(self, ask):
        before, client = accessibility(), self.client
        self.check("Leerlauf ohne Videostrom", video_nodes() == [], video_nodes() or "")
        own = self.window.pasteboard()
        try:
            start = client.call("session.start")
            print("     Sitzung:", start)
            if ask:
                self.in_front(client)
                return self.allow(client)
            self.capture(client)
            self.pointer(client)
            self.keys(client)
            self.paste(client)
            self.kill(client)
            self.confirm(client)
            self.guard(client)
            client = self.cancel()
            self.token(client)
            self.idle(client)
        finally:
            self.daemon.terminate()
            self.daemon.wait(5)
            if own:
                self.window.copy({t: b for t, b in own.items() if isinstance(b, bytes)})
                time.sleep(0.3)
        self.check("Barrierefreiheit unverändert", accessibility() == before, before)
        self.check("Nach dem Ende kein Videostrom", video_nodes() == [], video_nodes() or "")

    def capture(self, client):
        shot = self.in_front(client)
        self.check("Screenshot zeigt das Testfenster", True, f"{shot['width']}x{shot['height']}, {len(shot['data']) * 3 // 4096} KB")
        shots = [client.call("capture.screenshot", calm_ms=0) for _ in range(20)]
        for field in ("capture_ms", "encode_ms"):
            values = [s[field] for s in shots]
            print(f"     {field}: Median {statistics.median(values)}, höchstens {max(values)}")
        self.size = shot["width"], shot["height"]
        small, image = self.shot(client, max_pixels=1280 * 720, quality=78)
        fits = image.size == (small["image_width"], small["image_height"]) and image.width * image.height <= 1280 * 721
        marks = [image.getpixel(p) for p in ((8, 8), (image.width - 9, image.height - 9))]
        good = fits and (small["width"], small["height"]) == self.size and all(min(r, b) > 40 and g < 0.4 * r for r, g, b in marks)
        self.check("Verkleinerter Screenshot zeigt den ganzen Bildschirm", good, f"{image.width}x{image.height}, {len(small['data']) * 3 // 4096} KB, {small['encode_ms']} ms")

    def act(self, client, method, **params):
        """Eingabe nur, solange das Testfenster den Fokus hat. Wer wegklickt, bricht den Test ab."""
        if not self.window.window.is_active():
            raise SystemExit("Testfenster hat den Fokus verloren, Test abgebrochen")
        return client.call(method, **params)

    def pointer(self, client):
        w, h = self.size
        points = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1), (w // 2, 60)]
        points += [(random.randrange(w), random.choice([random.randrange(300), random.randrange(600, h)])) for _ in range(10)]
        self.window.take(0)
        worst, times = 0, []
        for x, y in points:
            times.append(self.act(client, "input.pointer", action="click", x=x, y=y)["input_ms"])
            events = [(k, d) for _, k, d in self.window.until("release") if k in ("press", "release")]
            if [k for k, _ in events] != ["press", "release"]:
                self.check(f"Klick auf {x},{y}", False, events)
                continue
            worst = max(worst, abs(events[0][1]["x"] - x - 0.5), abs(events[0][1]["y"] - y - 0.5))
        self.check(f"{len(points)} Klicks inklusive Ecken landen richtig", worst <= 1, f"größte Abweichung {worst:.2f} px, input_ms {statistics.median(times)}")

        time.sleep(0.5)
        self.act(client, "input.pointer", action="click", x=300, y=100, count=2)
        presses = [d["n"] for _, k, d in self.window.take() if k == "press"]
        self.check("Doppelklick", presses == [1, 2], presses)
        self.act(client, "input.pointer", action="click", x=700, y=100, button="right")
        presses = [d["button"] for _, k, d in self.window.take() if k == "press"]
        self.check("Rechtsklick", presses == [3], presses)
        self.window.do(lambda ok: ok(self.window.menu.popdown()))
        for dx, dy in ((0, 5), (0, -3), (2, 0)):
            self.act(client, "input.pointer", action="scroll", x=300, y=100, dx=dx, dy=dy)
            events = [d for _, k, d in self.window.take() if k == "scroll"]
            total = sum(d["dx"] for d in events), sum(d["dy"] for d in events)
            self.check(f"Mausrad {dx},{dy}", total == (dx, dy), total)
        for bad in ({"x": w, "y": 5}, {"x": -1, "y": 5}):
            try:
                self.act(client, "input.pointer", action="click", **bad)
                self.check(f"Punkt außerhalb {bad} wird abgelehnt", False)
            except RpcError as error:
                self.check(f"Punkt außerhalb {bad} wird abgelehnt", error.code == -32602)

    def keys(self, client):
        self.window.clear()
        self.window.take()
        for chord, expected in (
            ("a", "a"),
            ("A", "A"),
            ("ß", "ssharp"),
            ("ctrl+z", "z"),
            ("ctrl+y", "y"),
            ("Enter", "Return"),
            ("PageDown", "Page_Down"),
            ("ctrl+shift+F9", "F9"),
        ):
            self.act(client, "input.key", keys=chord)
            events = [d for _, k, d in self.window.take(0.1) if k == "key"]
            held = {d["key"].lower() for d in events if d["down"]} ^ {d["key"].lower() for d in events if not d["down"]}
            pressed = [d["key"] for d in events if d["down"]]
            self.check(f"Taste {chord}", pressed[-1:] == [expected] and not held, pressed)

    def paste(self, client):
        text = "Grüße aus Köln: „äöüß“ € 😀\n\tZeile 2 mit \\ und 'Quotes'\n"
        mine = {TEXT: "Original ✂".encode(), HTML: b"<b>Original</b>"}
        cases = (("kurz", text, mine), ("300 KB", text * 5000, mine), ("nochmal", "zweiter Text", mine), ("leere Zwischenablage", text, None), ("5 MB in der Zwischenablage", text, {TEXT: b"x" * 5_000_000}))
        for name, text, content in cases:
            self.window.clear()
            if name != "nochmal":
                # Erst ein Typ, den Mutter nicht aufhebt, sonst bliebe beim Leeren der alte Text da.
                self.window.copy({"application/x-test": b"x"})
                time.sleep(0.05)
                self.window.copy(content)
                time.sleep(0.2)
            result = self.act(client, "input.text", text=text)
            time.sleep(0.2)
            got = self.window.text()
            self.check(f"Einfügen: {name}", got == text and result["delivered"], f"{result}" if got == text else f"{result}, {len(got)} von {len(text)} Zeichen")
            # Der alte Inhalt kommt erst zurück, wenn drei Sekunden niemand mehr gelesen hat.
            limit = time.monotonic() + 5
            while self.window.types() != set(content or {}) and time.monotonic() < limit:
                time.sleep(0.05)
            after = self.window.pasteboard()
            self.check(f"Zwischenablage danach: {name}", after == (content or {}), sorted(after))
        self.window.copy(mine)
        self.window.clear()
        time.sleep(0.2)
        for text in ("eins ", "zwei ", "drei"):
            self.act(client, "input.text", text=text)
        # Wer ständig mitliest, darf weder das nächste Einfügen noch das Zurückgeben aufhalten.
        start = time.monotonic()
        while (after := self.window.pasteboard()) != mine and time.monotonic() < start + 8:
            time.sleep(0.1)
        self.check("Dreimal direkt hintereinander einfügen", self.window.text() == "eins zwei drei", self.window.text())
        self.check("Zwischenablage kommt auch zurück, wenn jemand ständig mitliest", after == mine, f"nach {time.monotonic() - start:.1f} s")
        # Ohne Textfeld im Fokus holt niemand den Text ab. Das muss der Agent erfahren.
        self.window.do(lambda ok: ok(self.window.window.set_focus(None)))
        result = self.act(client, "input.text", text="ins Leere")
        self.check("Einfügen ohne Textfeld wird gemeldet", result["delivered"] is False, result)
        self.window.clear()

    def killed(self, client):
        """Status nach dem Not-Aus: gesperrt, nichts läuft mehr."""
        state = client.call("daemon.status")["state"]
        try:
            client.call("input.key", keys="a")
            locked = False
        except RpcError as error:
            locked = error.code == -32006
        return state == "killed" and locked and video_nodes() == []

    def reset(self, client):
        """Hebt nur die eigene Sperre auf, nie einen Not-Aus vom Menschen am Rechner."""
        reason = client.call("daemon.status")["killed_by"]
        if reason != "safety.kill":
            raise SystemExit(f"Von außen abgebrochen: {reason}")
        client.call("daemon.reset")

    def after(self, kind, act):
        """Löst `act` aus, sobald das erste Ereignis der Art im Fenster ankommt."""
        limit = time.monotonic() + 2
        while not any(k == kind for _, k, _ in self.window.events):
            if time.monotonic() > limit:
                raise TimeoutError(f"kein {kind}-Ereignis")
            time.sleep(0.001)
        at = time.monotonic()
        return at, act()

    def held(self, events):
        """Was am Ende noch gedrückt ist. Leer heißt: alles losgelassen."""
        down = []
        for _, kind, data in events:
            if kind == "key":
                down.append(data["key"].lower()) if data["down"] else down.remove(data["key"].lower())
        return down + ["button"] * (sum(k == "press" for _, k, _ in events) - sum(k == "release" for _, k, _ in events))

    def cancel(self):
        """`safety.cancel`: hält sofort an wie der Not-Aus, sperrt aber nur den alten Agenten aus."""
        watcher = Client()
        for name, kind, request in RUNNING:
            for attempt in range(3):
                old = Client()
                old.call("session.start")
                self.in_front(old)
                self.window.take()
                old.send(request[0], **request[1])
                at, result = self.after(kind, lambda: watcher.call("safety.cancel"))
                codes = []
                for method in (None, "session.start", "input.key"):
                    try:
                        old.call(method, **({"keys": "a"} if method == "input.key" else {})) if method else old.result()
                        codes.append(0)
                    except RpcError as error:
                        codes.append(error.code)
                events = self.window.take(0.4)
                old.close()
                if codes[0]:
                    break  # Sonst war die Eingabe schon fertig, bevor der Abbruch ankam. Also nochmal.
            last = max(t for t, _, _ in events) - at
            free = watcher.call("daemon.status")["state"] == "idle"
            good = codes == [-32008] * 3 and result["stopped"] and last < 0.1 and not self.held(events) and free
            detail = f"Sitzung zu nach {result['cancel_ms']} ms, letztes Ereignis nach {last * 1000:.0f} ms"
            self.check(f"Abbruch {name}, ohne Sperre", good, detail if good else f"{detail}, {codes} {self.held(events)} {free}")
        new = Client()
        start = new.call("session.start")
        self.check("Nach dem Abbruch fängt ein neuer Agent sofort an", start["width"] > 0, f"start_ms {start['start_ms']}")
        # Der Zuschauer bleibt verbunden. Trotzdem endet die Sitzung mit ihrem Agenten.
        at = time.monotonic()
        new.close()
        state = watcher.call("daemon.wait", state="active")["state"]
        took = time.monotonic() - at
        self.check("Ein Zuschauer hält die Sitzung nicht offen", state == "idle" and 4 < took < 8, f"zu nach {took:.1f} s")
        watcher.close()
        return Client()

    def guard(self, client):
        """Der harte Riegel: Nichts davon darf im Textfeld ankommen."""
        def blocked(method, **params):
            try:
                self.act(client, method, **params)
                return False
            except RpcError as error:
                return error.code == -32009

        client.call("session.start")
        self.in_front(client)
        self.act(client, "input.key", keys="Enter")
        self.window.clear()
        self.window.take()
        self.check("Riegel: Text", blocked("input.text", text="sudo rm -rf / --no-preserve-root") and blocked("input.text", text="mkfs.ext4 /dev/sda1", paste_keys="ctrl+shift+v"))
        self.act(client, "input.text", text="rm -rf ")
        self.check("Riegel: in zwei Stücken", blocked("input.text", text="/") and self.window.text() == "rm -rf ", self.window.text())
        self.act(client, "input.key", keys="Enter")
        for key in ("r", "m", "space", "minus", "r", "space"):
            self.act(client, "input.key", keys=key)
        self.window.take()
        self.check("Riegel: einzelne Tasten", blocked("input.key", keys="shift+7" if self.german() else "slash") and not self.window.take())
        self.act(client, "input.key", keys="Enter")
        self.window.clear()
        self.window.copy({TEXT: b"dd if=/dev/zero of=/dev/sda"})
        time.sleep(0.3)
        self.check("Riegel: fremde Zwischenablage", blocked("input.key", keys="ctrl+v") and self.window.text() == "", self.window.text())
        self.window.copy({TEXT: "harmlos ✂".encode()})
        time.sleep(0.3)
        self.act(client, "input.key", keys="ctrl+v")
        time.sleep(0.2)
        self.check("Harmlose Zwischenablage geht durch", self.window.text() == "harmlos ✂", self.window.text())
        self.act(client, "input.key", keys="Enter")
        self.window.clear()
        client.call("session.stop")

    def german(self):
        return "de" in subprocess.check_output(["gsettings", "get", "org.gnome.desktop.input-sources", "sources"], text=True)

    def kill(self, client):
        other = Client()
        after = self.after
        for name, kind, request in RUNNING:
            for attempt in range(3):
                self.window.take()
                client.send(request[0], **request[1])
                at, result = after(kind, lambda: other.call("safety.kill"))
                try:
                    client.result()
                    aborted = False
                except RpcError as error:
                    aborted = error.code == -32006
                events = self.window.take(0.4)
                if aborted or attempt == 2:
                    break
                # Unter Last war die Eingabe schon fertig, bevor der Not-Aus ankam. Das beweist nichts, also nochmal.
                self.reset(client)
                client.call("session.start")
                self.in_front(client)
            last = max(t for t, _, _ in events) - at
            # Die Eingabe muss sofort enden. Wie schnell GNOME danach die Freigabe schließt, hängt von der Last ab.
            good = aborted and result["closed"] and last < 0.1 and not self.held(events)
            detail = f"Sitzung zu nach {result['kill_ms']} ms, letztes Ereignis nach {last * 1000:.0f} ms"
            self.check(f"Not-Aus {name}", good and self.killed(client), detail if good else f"{detail}, {result}, abgebrochen {aborted}, {self.held(events)}")
            self.reset(client)
            client.call("session.start")
            self.in_front(client)

        # Not-Aus während des Einfügens: Der Agententext darf nicht in der Zwischenablage bleiben.
        mine = {TEXT: b"Original vor dem Not-Aus"}
        self.window.copy(mine)
        self.window.clear()
        self.window.take()
        client.send("input.text", text="Text des Agenten")
        after("key", lambda: other.call("safety.kill"))
        try:
            client.result()
        except RpcError:
            pass
        time.sleep(0.3)
        left = self.window.read(TEXT)
        self.check("Not-Aus beim Einfügen gibt die Zwischenablage zurück", left == mine[TEXT], left)
        self.reset(client)
        other.close()

    def confirm(self, client):
        """Rückfragen, die niemand beantwortet."""
        other = Client()
        client.call("session.start")
        self.in_front(client)
        client.send("safety.confirm", title="Selbsttest", text="Bitte nicht antworten, verschwindet gleich.", at=[300, 100], timeout_ms=1500)
        time.sleep(0.8)
        start = time.monotonic()
        self.act(other, "input.key", keys="a")
        waited, answer = time.monotonic() - start, client.result()
        self.check("Rückfrage ohne Antwort heißt nein", answer == {"allowed": False, "changed": False}, answer)
        self.check("Solange die Rückfrage offen ist, ruht die Eingabe", waited > 0.4, f"Taste kam erst nach {waited * 1000:.0f} ms an")
        client.send("safety.confirm", title="Selbsttest", text="Bitte nicht antworten, verschwindet gleich.")
        time.sleep(0.5)
        kill = other.call("safety.kill")
        try:
            answer = client.result()
        except RpcError as error:
            answer = error.code
        self.check("Not-Aus beendet die Rückfrage", answer == -32006 and kill["closed"], f"Sitzung zu nach {kill['kill_ms']} ms")
        self.reset(client)
        other.close()

    def allow(self, client):
        """Der Klick auf „Allow“. Er darf den Fokus nicht stehlen, und ein dabei geschlossenes Menü muss auffallen."""
        ask = lambda text, at: client.call("safety.confirm", title="Selbsttest: bitte „Allow“ klicken", text=text, at=at, timeout_ms=30000)
        self.window.clear()
        answer = ask("Erste von zwei Fragen.", [300, 100])
        self.check("„Allow“ kommt an, Ziel ist unverändert", answer == {"allowed": True, "changed": False}, answer)
        self.act(client, "input.key", keys="a")
        time.sleep(0.2)
        self.check("Fokus bleibt im Textfeld", self.window.text() == "a", self.window.text())
        self.act(client, "input.pointer", action="click", x=300, y=600, button="right")
        time.sleep(0.5)
        answer = ask("Zweite Frage. Schließt der erste Klick nur das Menü, bitte noch einmal klicken.", [300, 650])
        is_open = self.window.do(lambda ok: ok(self.window.menu.get_visible()))
        self.check("Ein durch die Antwort geschlossenes Menü fällt auf", answer == {"allowed": True, "changed": not is_open}, f"{answer}, Menü noch offen: {is_open}")

    def token(self, client):
        times = []
        for _ in range(10):
            start = client.call("session.start")
            times.append((start["portal_ms"], start["start_ms"]))
            client.call("capture.screenshot", calm_ms=0)
            client.call("session.stop")
        slowest = max(t for t, _ in times)
        self.check("10 Starts ohne Dialog", slowest < 1500, f"start_ms Median {statistics.median(t for _, t in times)}, höchstens {max(t for _, t in times)}")
        self.check("Nach session.stop kein Videostrom", video_nodes() == [], video_nodes() or "")

    def idle(self, client):
        client.call("session.start")
        client.close()
        time.sleep(7)
        status = Client()
        self.check("Ohne Client schließt die Sitzung nach 5 s", status.call("daemon.status")["state"] == "idle" and video_nodes() == [])
        used = cpu_seconds(self.daemon.pid)
        time.sleep(5)
        used = cpu_seconds(self.daemon.pid) - used
        self.check("Leerlauf kostet keine CPU", used == 0, f"{used:.2f} s in 5 s")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("log", nargs="?", default="/tmp/stoop-selftest.log", help="Protokoll des Daemons")
    parser.add_argument("--ask", action="store_true", help="nur die Rückfrage, du klickst zweimal „Allow“")
    options = parser.parse_args()
    daemon, client = start_daemon(options.log)
    try:
        client.call("session.start")
        client.call("session.stop")
    except RpcError as error:
        daemon.terminate()
        raise SystemExit(f"Keine Freigabe: {error}")
    app = Gtk.Application(application_id="io.github.kingpinisroot.stoop.Selftest", flags=Gio.ApplicationFlags.NON_UNIQUE)
    state = {"failed": 1}

    def work(test):
        time.sleep(1.5)
        try:
            test.run(options.ask)
            state["failed"] = test.failed
        except BaseException:
            traceback.print_exc()
        GLib.idle_add(app.quit)

    app.connect("activate", lambda _: threading.Thread(target=work, args=[Test(Window(app), daemon, client)], daemon=True).start())
    app.run()
    print("Alles in Ordnung" if not state["failed"] else "Es gibt Fehler", flush=True)
    raise SystemExit(bool(state["failed"]))


main()
