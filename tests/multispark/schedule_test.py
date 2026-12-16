"""Test von exklusiver Nutzung, Modellzeitfenstern und Super-Keys über drei simulierte Sparks."""

import datetime
import json
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import BIN_DIR, KEY, P, ask, check, failures, http  # noqa: E402

BIN = f"{BIN_DIR}/omega-proxy"


def cli(*args):
    r = subprocess.run([BIN, "-c", "proxy.toml", *args], capture_output=True, text=True)
    out = (r.stdout + r.stderr).strip().splitlines()
    return r.returncode, out[-1] if out else ""


def new_key(name, *flags):
    code, out = cli("key", "create", name, *flags)
    assert code == 0, out
    key_id = int(out.split()[1])
    return key_id, out.split()[-1]


def message(body):
    try:
        e = json.loads(body)["error"]
        return e["message"] if isinstance(e, dict) else e
    except Exception:
        return body.decode(errors="replace")


def reload():
    # Der Proxy liest den Zeitplan alle 5 s.
    time.sleep(6)


# Alle Einträge der Schritte 1 und 2 enden zum selben Zeitpunkt.
END = (datetime.datetime.now() + datetime.timedelta(seconds=45)).strftime("%Y-%m-%d %H:%M:%S")
exam_id, EXAM = new_key("pruefung")
super_id, SUPER = new_key("admin", "--super")
print(f"Keys: 1 = test, {exam_id} = pruefung, {super_id} = admin (Super-Key)")

print("1) Exklusive Nutzung für den Prüfungs-Key, jetzt bis END")
code, out = cli("schedule", "exclusive", "--keys", str(exam_id), "--until", END, "--note", "Klausur KI")
print(f"      {out}")
t0 = time.time()
check(code == 0, "angelegt")
reload()
st, _, b = ask("ollama", "smollm2:135m")
print(f"      test-Key: [{st}] {message(b)}")
check(st == 403 and "exklusiv reserviert" in message(b) and "Klausur KI" in message(b),
      "anderer Key wird mit Ende und Anlass abgewiesen")
st, _, _ = ask("ollama", "smollm2:135m", key=EXAM)
check(st == 200, "Prüfungs-Key darf")
st, _, _ = ask("ollama", "smollm2:135m", key=SUPER)
check(st == 200, "Super-Key darf trotz Exklusivität")
st, _ = http(f"{P}/api/tags", headers={"Authorization": f"Bearer {KEY}"})
check(st == 200, "Modellliste bleibt für alle abrufbar")
code, out = cli("schedule", "exclusive", "--keys", "1", "--from", "+10s", "--until", "+60s")
print(f"      {out}")
check(code != 0 and "überschneiden sich" in out, "überschneidende exklusive Nutzung abgelehnt")

print("2) Modellzeitfenster: nur ollama/smollm2:135m und vllm/qwen2.5-0.5b, jetzt bis END")
code, out = cli("schedule", "window", "--models", "ollama/smollm2:135m,vllm/qwen2.5-0.5b", "--until", END)
print(f"      {out}")
check(code == 0, "angelegt (darf die exklusive Nutzung überschneiden)")
reload()
st, _, b = ask("ollama", "qwen3:0.6b", key=EXAM)
print(f"      pruefung, ollama:qwen3:0.6b: [{st}] {message(b)}")
check(st == 403 and "nur diese Modelle" in message(b), "nicht freigegebenes Modell abgewiesen")
st, _, _ = ask("vllm", "qwen2.5-0.5b", key=EXAM)
check(st == 200, "freigegebenes Modell erlaubt")
st, _, _ = ask("ollama", "qwen3:0.6b", key=SUPER)
check(st == 200, "Super-Key darf auch andere Modelle")
code, out = cli("schedule", "pin", "llamacpp/qwen3-0.6b")
print(f"      {out}")
check(code != 0 and "im Modellzeitfenster" in out, "Pin eines im Fenster nicht verfügbaren Modells abgelehnt")
code, out = cli("schedule", "pin", "vllm/qwen2.5-0.5b", "--node", "spark2", "--until", END)
print(f"      {out}")
check(code == 0, "Pin eines im Fenster verfügbaren Modells angelegt")
code, out = cli("schedule", "window", "--models", "ollama/qwen3:0.6b", "--from", "+20s", "--until", "+90s")
print(f"      {out}")
check(code != 0 and "überschneiden sich" in out, "überschneidendes Modellzeitfenster abgelehnt")

print("3) Nach dem Ende gilt beides nicht mehr")
time.sleep(max(0, 46 - (time.time() - t0)) + 6)
st, _, b = ask("ollama", "qwen3:0.6b")
print(f"      test-Key, ollama:qwen3:0.6b: [{st}] {message(b)[:80] if st != 200 else ''}")
check(st == 200, f"test-Key darf wieder alle Modelle ({time.time() - t0:.0f} s)")

print("4) Wöchentliches Modellzeitfenster über Mitternacht, das gerade läuft")
now = datetime.datetime.now()
day = ["mo", "di", "mi", "do", "fr", "sa", "so"][now.weekday()]
start = (now - datetime.timedelta(minutes=5)).strftime("%H:%M")
end = (now - datetime.timedelta(minutes=10)).strftime("%H:%M")
code, out = cli("schedule", "window", "--models", "ollama/smollm2:135m", "--weekly", day, "--time", f"{start}-{end}")
print(f"      {out}")
check(code == 0, f"{day} {start}-{end} angelegt (Ende vor Beginn: reicht bis morgen)")
reload()
st, _, b = ask("ollama", "qwen3:0.6b")
tomorrow = (now + datetime.timedelta(days=1)).strftime("%d.%m.")
print(f"      [{st}] {message(b)}")
check(st == 403 and f"bis {tomorrow} {end}" in message(b), f"aktiv, endet morgen um {end}")
for line in subprocess.run([BIN, "-c", "proxy.toml", "schedule", "list"], capture_output=True, text=True).stdout.splitlines():
    print("      " + line)
    cli("schedule", "remove", line.split()[0])
reload()
st, _, _ = ask("ollama", "qwen3:0.6b")
check(st == 200, "nach dem Entfernen wieder frei")

print("ERGEBNIS:", "alles bestanden" if not failures else f"{len(failures)} Fehler: {failures}")
