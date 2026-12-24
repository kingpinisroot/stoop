"""Gemeinsames für die Testskripte: Socket-Client und Blick auf PipeWire und Barrierefreiheit."""

import json
import os
import re
import socket
import subprocess
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BINARY = ROOT / "daemon/target/release/stoopd"


class RpcError(Exception):
    def __init__(self, error):
        super().__init__(f"{error['code']}: {error['message']}")
        self.code = error["code"]


class Client:
    def __init__(self):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.connect(f"{os.environ['XDG_RUNTIME_DIR']}/stoopd/daemon.sock")
        self.lines = self.socket.makefile("r", encoding="utf-8")
        self.next = 0

    def send(self, method, **params):
        self.next += 1
        request = {"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}
        self.socket.sendall(json.dumps(request).encode() + b"\n")
        return self.next

    def result(self):
        answer = json.loads(self.lines.readline())
        if "error" in answer:
            raise RpcError(answer["error"])
        return answer["result"]

    def call(self, method, **params):
        self.send(method, **params)
        return self.result()

    def close(self):
        self.lines.close()
        self.socket.close()


def start_daemon(log):
    """Startet den Daemon und wartet, bis er antwortet. Läuft schon einer, bricht er selbst ab."""
    process = subprocess.Popen([BINARY], stderr=open(log, "w"))
    for _ in range(100):
        if process.poll() is not None:
            raise SystemExit(f"stoopd startet nicht, siehe {log}:\n{Path(log).read_text()}")
        try:
            client = Client()
            client.call("daemon.hello")
            return process, client
        except OSError:
            time.sleep(0.02)
    raise SystemExit("stoopd antwortet nicht")


def video_nodes():
    """Alle PipeWire-Nodes, die Bild liefern oder empfangen. Im Leerlauf muss die Liste leer sein."""
    nodes = []
    for item in json.loads(subprocess.check_output(["pw-dump"])):
        props = (item.get("info") or {}).get("props") or {}
        if item["type"].endswith(":Node") and "Video" in props.get("media.class", ""):
            nodes.append(f"{props.get('node.name')} ({props['media.class']})")
    return nodes


def accessibility():
    """Zustand der Barrierefreiheit in der Sitzung. Der Daemon darf ihn nie ändern."""
    out = subprocess.check_output(
        ["busctl", "--user", "get-property", "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status", "IsEnabled", "ScreenReaderEnabled"], text=True
    )
    return re.findall(r"b (\w+)", out)


def cpu_seconds(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
