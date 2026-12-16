"""Test des Pinnens über drei simulierte Sparks (pin_preload_secs = 15, max_wait_secs = 30)."""

import datetime
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import BIN_DIR, Monitor, ask, check, failures, show_status, status  # noqa: E402

BIN = f"{BIN_DIR}/omega-proxy"


def pin(*args):
    r = subprocess.run([BIN, "-c", "proxy.toml", "schedule", *args], capture_output=True, text=True)
    out = (r.stdout + r.stderr).strip().splitlines()
    return r.returncode, out[-1] if out else ""


def slot(node, engine, model):
    for n in status():
        if n["name"] == node:
            for m in n["models"]:
                if m["engine"] == engine and m["model"] == model:
                    return m
    return None


def pinned(node):
    return next(n["pinned"] for n in status() if n["name"] == node)


def wait_for(cond, secs):
    end = time.time() + secs
    while time.time() < end:
        if cond():
            return True
        time.sleep(0.5)
    return False


monitor = Monitor()
monitor.start()

print("1) Prüfung beim Anlegen")
code, out = pin("pin", "ollama/gibtsnicht")
print(f"      {out}")
check(code != 0 and "auf keinem Rechner" in out, "unbekanntes Modell abgelehnt")
code, out = pin("pin", "ollama/qwen3:0.6b")
print(f"      {out}")
check(code != 0 and "--node" in out, "Modell auf mehreren Sparks braucht --node")

print("2) Dauerhafter Pin und wöchentlicher Pin, der gerade läuft, werden ohne Anfrage geladen")
code, out = pin("pin", "vllm/smollm2-360m", "--note", "Dienst X")
print(f"      {out}")
check(code == 0, "dauerhafter Pin angelegt (Rechner automatisch, nur spark1 bietet das Modell an)")
now = datetime.datetime.now()
day = ["mo", "di", "mi", "do", "fr", "sa", "so"][now.weekday()]
start = max(now - datetime.timedelta(hours=1), now.replace(hour=0, minute=0)).strftime("%H:%M")
end = min(now + datetime.timedelta(hours=1), now.replace(hour=23, minute=59)).strftime("%H:%M")
code, out = pin("pin", "llamacpp/qwen3-0.6b", "--weekly", day, "--time", f"{start}-{end}",
                "--from", "2026-10-01", "--until", "2027-02-15", "--note", "Vorlesung KI")
print(f"      {out}")
check(code == 0, f"wöchentlicher Pin {day} {start}-{end} im Semester angelegt")
code, out = pin("pin", "vllm/qwen2.5-0.5b", "--node", "spark1")
print(f"      {out}")
check(code != 0 and "1600 MB gepinnt" in out, "dritter Pin auf spark1 abgelehnt: 400 + 600 + 600 > 1200 MB")
t0 = time.time()
loaded = wait_for(lambda: all(
    (s := slot("spark1", e, m)) and s["state"] == "loaded" and s["pinned"]
    for e, m in [("vllm", "smollm2-360m"), ("llamacpp", "qwen3-0.6b")]), 30)
check(loaded, f"beide auf spark1 geladen und gepinnt, ohne Anfrage ({time.time() - t0:.0f} s)")
print("      " + "\n      ".join(l for l in subprocess.run([BIN, "-c", "proxy.toml", "schedule", "list"],
                                                         capture_output=True, text=True).stdout.splitlines()))
show_status()

print("3) Gepinnte Modelle werden nicht verdrängt")
time.sleep(6)  # Mindestverweildauer vorbei: ohne Pin wären beide jetzt verdrängbar
st, dt, _ = ask("llamacpp", "smollm2-135m")
print(f"      llamacpp:smollm2-135m (nur auf spark1, 300 MB) -> [{st}, {dt:.0f} s]")
check(st == 503, "Anfrage wartet und erhält nach max_wait einen Fehler, statt Gepinntes zu verdrängen")
check(slot("spark1", "vllm", "smollm2-360m") and slot("spark1", "llamacpp", "qwen3-0.6b"),
      "beide gepinnten Modelle noch geladen")

print("4) Pin für einen Zeitraum: +30 s bis +55 s auf spark2, Vorlauf 15 s")
code, out = pin("pin", "vllm/qwen2.5-0.5b", "--node", "spark2", "--from", "+30s", "--until", "+55s")
print(f"      {out}")
t0 = time.time()
check(code == 0, "Pin angelegt")
time.sleep(10)
check(slot("spark2", "vllm", "qwen2.5-0.5b") is None, f"nach {time.time() - t0:.0f} s noch nicht geladen")
ok = wait_for(lambda: (s := slot("spark2", "vllm", "qwen2.5-0.5b")) and s["state"] == "loaded", 21)
check(ok and time.time() - t0 < 30, f"vor Beginn geladen (nach {time.time() - t0:.0f} s)")
st, dt, _ = ask("ollama", "qwen3:0.6b")
nodes = [n["name"] for n in status() for m in n["models"] if m["model"] == "qwen3:0.6b"]
print(f"      ollama:qwen3:0.6b (787 MB) -> {nodes} [{st}, {dt:.1f} s]")
check(st == 200 and nodes == ["spark3"], "weicht auf spark3 aus, statt auf spark2 den Pin zu verdrängen")
show_status()
time.sleep(max(0, 56 - (time.time() - t0)) + 6)
check("vllm/qwen2.5-0.5b" not in pinned("spark2"), f"nach dem Ende nicht mehr gepinnt ({time.time() - t0:.0f} s)")
s = slot("spark2", "vllm", "qwen2.5-0.5b")
check(s is not None and not s["pinned"], "bleibt geladen, ist aber wieder verdrängbar")

print("5) Pins entfernen: die Modelle werden wieder verdrängbar")
for line in subprocess.run([BIN, "-c", "proxy.toml", "schedule", "list"], capture_output=True, text=True).stdout.splitlines():
    pid = line.split()[0]
    code, out = pin("remove", pid)
    print(f"      {out}")
time.sleep(6)
check(pinned("spark1") == [], "spark1 hat keine Pins mehr")
st, dt, _ = ask("llamacpp", "smollm2-135m")
print(f"      llamacpp:smollm2-135m -> [{st}, {dt:.1f} s]")
check(st == 200, "Anfrage wird jetzt bedient, ein ehemals gepinntes Modell wurde verdrängt")
show_status()

monitor.running = False
monitor.join()
for n, mx in monitor.max_used.items():
    print(f"      {n}: höchstens {mx} MB belegt")
check(not monitor.violations, f"Budget nie überschritten ({len(monitor.violations)} Messungen darüber)")
print("ERGEBNIS:", "alles bestanden" if not failures else f"{len(failures)} Fehler: {failures}")
