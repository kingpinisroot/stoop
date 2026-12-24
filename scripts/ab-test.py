#!/usr/bin/env python3
"""A/B-Test: Bleibt ein anderes Programm sauber, während der Daemon neben ihm läuft?

    scripts/ab-test.py /opt/meine-app/meine-app

Vorher dort etwas starten, das laufend Text ausgibt, und das Fenster sichtbar lassen.
Braucht Pillow und für die GPU-Last `nvidia-smi`.
T3 bis T5 fehlen, solange der Daemon weder AT-SPI noch Overlay hat.
Ob es flackert, entscheidet am Ende das Auge. Die Flackersuche in T2 ist nur ein Zusatz: Sie
sieht höchstens so viele Bilder, wie sie abholen kann, und nur, was über den Bildstrom läuft.
"""

import argparse
import base64
import io
import json
import subprocess
import time
from datetime import datetime

from PIL import Image, ImageChops, ImageStat

from stoopd import ROOT, Client, accessibility, cpu_seconds, start_daemon, video_nodes

results, failed = {}, 0


def check(test, name, good, detail=""):
    global failed
    failed += not good
    results.setdefault(test, []).append({"name": name, "ok": bool(good), "detail": detail})
    print(f"{'ok  ' if good else 'FEHL'} {test} {name}{f'  {detail}' if detail != '' else ''}", flush=True)


def app_pids(app):
    return [int(p) for p in subprocess.run(["pgrep", "-f", "--", f"^{app}"], capture_output=True, text=True).stdout.split()]


def load(app, seconds, work=None):
    """CPU des Programms und GPU-Last, während `work` läuft oder die Zeit vergeht."""
    pids = app_pids(app)
    cpu = lambda: sum(cpu_seconds(p) for p in pids)
    gpu = subprocess.Popen(["nvidia-smi", "--query-gpu=utilization.gpu", "--format=csv,noheader,nounits", "-lms", "500"], stdout=subprocess.PIPE, text=True)
    start, before = time.monotonic(), cpu()
    value = work() if work else time.sleep(seconds)
    used, elapsed = cpu() - before, time.monotonic() - start
    gpu.terminate()
    samples = [int(line) for line in gpu.stdout.read().split() if line.isdigit()]
    alive = set(pids) <= set(app_pids(app))
    return {"app_cpu_prozent": round(100 * used / elapsed), "gpu_prozent": round(sum(samples) / max(len(samples), 1)), "prozesse_stabil": alive}, value


def accessibility_bus():
    """Prozesse auf dem Accessibility-Bus. Viele Programme sind immer dort, der Daemon darf keins dazubringen."""
    address = subprocess.check_output(["busctl", "--user", "call", "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus", "GetAddress"], text=True).split('"')[1]
    listed = subprocess.check_output(["busctl", f"--address={address}", "list", "--no-legend"], text=True)
    return {int(line.split()[1]) for line in listed.splitlines() if line.split()[1].isdigit()}


def flashes(images):
    """Kacheln, die für ein einzelnes Bild stark abweichen und danach wieder aussehen wie vorher."""
    found = []
    small = [i.convert("L").resize((160, 90), Image.Resampling.BOX) for i in images]
    for n in range(1, len(small) - 1):
        a, b, c = small[n - 1 : n + 2]
        out_and_back = ImageChops.darker(ImageChops.difference(a, b), ImageChops.difference(b, c))
        spike = ImageChops.subtract(out_and_back, ImageChops.difference(a, c))
        tiles = [
            (x, y)
            for x in range(0, 160, 16)
            for y in range(0, 90, 15)
            if ImageStat.Stat(spike.crop((x, y, x + 16, y + 15))).mean[0] > 40
        ]
        if tiles:
            found.append({"bild": n, "kacheln": len(tiles)})
    return found


def flow(images):
    """Kleinster Anteil der Bildfläche, der sich in einem Drittel der Zeit verändert hat.

    Bei laufendem Text ist er groß, bei einer reinen „Denkt nach“-Anzeige fast null. Ohne laufenden
    Text wäre ein sauberer T2 kein Beweis.
    """
    third = (len(images) - 1) // 3
    tiles = [(x, y, x + 80, y + 75) for x in range(0, 800, 80) for y in range(0, 450, 75)]
    shares = []
    for n in range(3):
        change = ImageChops.difference(images[n * third], images[(n + 1) * third]).point(lambda v: 255 * (v > 20))
        shares.append(sum(ImageStat.Stat(change.crop(tile)).mean[0] > 8 for tile in tiles) / len(tiles))
    return min(shares)


def stream(client, seconds):
    images, end = [], time.monotonic() + seconds
    while time.monotonic() < end:
        shot = client.call("capture.screenshot", calm_ms=0)
        image = Image.open(io.BytesIO(base64.b64decode(shot["data"])))
        image.draft("L", (800, 450))
        images.append(image.copy())
    return images


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("app", help="Anfang der Befehlszeile des Programms, etwa /opt/meine-app/meine-app")
    parser.add_argument("--seconds", type=int, default=15, help="Dauer von T0 und T2")
    parser.add_argument("--capture-only", action="store_true", help="ohne Eingabe, fragt beim ersten Mal eigens nach Freigabe")
    options = parser.parse_args()
    if not app_pids(options.app):
        raise SystemExit(f"{options.app} läuft nicht")
    before, on_bus_before = accessibility(), accessibility_bus()

    check("T0", "kein Videostrom", video_nodes() == [], video_nodes() or "")
    baseline, _ = load(options.app, options.seconds)
    check("T0", "Ausgangswert ohne Daemon", baseline["prozesse_stabil"], baseline)

    daemon, client = start_daemon(ROOT / "results/ab-daemon.log")
    try:
        used = cpu_seconds(daemon.pid)
        time.sleep(5)
        check("T1", "Daemon im Leerlauf: kein Videostrom", video_nodes() == [], video_nodes() or "")
        check("T1", "Daemon im Leerlauf: keine CPU", cpu_seconds(daemon.pid) == used)
        check("T1", "Barrierefreiheit unverändert", accessibility() == before, before)

        start = client.call("session.start", capture=True, input=not options.capture_only)
        check("T2", "Bildstrom läuft", len(video_nodes()) > 0, video_nodes())
        during, images = load(options.app, options.seconds, lambda: stream(client, options.seconds))
        check("T2", "Programm läuft weiter", during["prozesse_stabil"], during)
        share = flow(images)
        check("T2", "auf dem Bildschirm läuft Text ein", share >= 0.05, f"mindestens {share:.0%} der Fläche ändert sich in jedem Drittel")
        found = flashes(images)
        check("T2", "kein Flackern im Bildstrom", not found, found or f"{len(images)} Bilder, {len(images) / options.seconds:.0f} pro Sekunde")
        stop = client.call("session.stop")
        check("T2", "nach session.stop kein Videostrom", video_nodes() == [], {**start, **stop})

        on_bus = accessibility_bus()
        joined = (on_bus - on_bus_before) & set(app_pids(options.app))
        check("T6", "Programm kam nicht neu auf den Accessibility-Bus", not joined, joined or f"{len(on_bus)} Programme sind dort")
        check("T6", "Daemon nicht auf dem Accessibility-Bus", daemon.pid not in on_bus)

        client.call("session.start", capture=True, input=not options.capture_only)
        kill = Client().call("safety.kill")
        check("T7", "Not-Aus schließt die Sitzung", kill["closed"] and video_nodes() == [], kill)

        used = cpu_seconds(daemon.pid)
        time.sleep(10)
        check("T8", "10 s später: kein Videostrom", video_nodes() == [], video_nodes() or "")
        check("T8", "10 s später: keine CPU", cpu_seconds(daemon.pid) == used)
        check("T8", "Barrierefreiheit unverändert", accessibility() == before)
    finally:
        daemon.terminate()
    path = ROOT / f"results/ab-{datetime.now():%Y-%m-%dT%H-%M-%S}.json"
    path.write_text(json.dumps(results, ensure_ascii=False, indent=1))
    print(f"{'Es gibt Fehler' if failed else 'Technisch in Ordnung'}, Ergebnis in {path}")
    raise SystemExit(bool(failed))


if __name__ == "__main__":
    main()
