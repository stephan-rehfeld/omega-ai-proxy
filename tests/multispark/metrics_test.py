"""Test der Metriken unter /metrics: Token, Textformat von Prometheus, Rechner und Modelle,
Zähler für Anfragen, Token und Laden, keine Personen oder Keys in der Ausgabe."""

import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import KEY, P, ask, check, failures, http  # noqa: E402

TOKEN = "metrics-test-token-0123456789"
SAMPLE = re.compile(r'^[a-zA-Z_:][a-zA-Z0-9_:]*(\{[a-z_]+="(?:[^"\\]|\\.)*"(,[a-z_]+="(?:[^"\\]|\\.)*")*\})? '
                    r'(-?[0-9.]+(e[+-]?[0-9]+)?|\+Inf|NaN)$')


def metrics(token=TOKEN):
    st, b = http(f"{P}/metrics", headers={"Authorization": f"Bearer {token}"} if token else {})
    return st, b.decode()


def value(text, name, **labels):
    """Summe der Werte einer Metrik, deren Labels passen"""
    total = 0.0
    for line in text.splitlines():
        if not line.startswith(name + "{") and not line.startswith(name + " "):
            continue
        if all(f'{k}="{v}"' in line for k, v in labels.items()):
            total += float(line.rsplit(" ", 1)[1])
    return total


print("1) Zugang nur mit dem Token aus [metrics]")
st, _ = metrics(None)
check(st == 401, f"ohne Token 401: {st}")
st, _ = metrics("falsch")
check(st == 401, f"falsches Token 401: {st}")
st, _ = metrics(KEY)
check(st == 401, f"ein API-Key genügt nicht: {st}")
st, text = metrics()
check(st == 200, f"mit Token 200: {st}")

print("2) Textformat von Prometheus")
bad = [line for line in text.splitlines() if line and not line.startswith("#") and not SAMPLE.match(line)]
check(not bad, f"alle Zeilen gültig ({len(text.splitlines())} Zeilen){'' if not bad else ': ' + repr(bad[:3])}")
typed = set(re.findall(r"^# TYPE (\S+) ", text, re.M))
for name in ["omega_build_info", "omega_node_in_pool", "omega_requests_total", "omega_model_loads_total",
             "omega_request_duration_seconds", "omega_mail_outbox", "omega_users"]:
    check(name in typed, f"{name} mit TYPE")

print("3) Rechner")
for node in ["spark1", "spark2", "spark3"]:
    check(value(text, "omega_node_in_pool", node=node) == 1, f"{node} im Pool")
check(value(text, "omega_node_budget_bytes", node="spark1") == 1200 * 1024 * 1024, "Budget von spark1 aus der Konfiguration")

print("4) Anfragen, Token und Laden werden gezählt")
before = value(text, "omega_requests_total", engine="ollama", model="smollm2:135m", status="200")
tokens_before = value(text, "omega_tokens_total", engine="ollama", model="smollm2:135m", kind="completion")
for _ in range(2):
    st, _, b = ask("ollama", "smollm2:135m")
    check(st == 200, f"Anfrage an ollama/smollm2:135m: {st}")
_, text = metrics()
after = value(text, "omega_requests_total", engine="ollama", model="smollm2:135m", status="200")
check(after - before == 2, f"omega_requests_total +2: {before} → {after}")
check(value(text, "omega_tokens_total", engine="ollama", model="smollm2:135m", kind="completion") > tokens_before,
      "omega_tokens_total (completion) gestiegen")
check(value(text, "omega_request_duration_seconds_count", engine="ollama", model="smollm2:135m") >= 2,
      "Histogramm der Dauer gefüllt")
check(value(text, "omega_model_loaded", engine="ollama", model="smollm2:135m", state="loaded") >= 1,
      "Modell als geladen gemeldet")
check(value(text, "omega_model_loads_total", engine="ollama", model="smollm2:135m", result="ok") >= 1,
      "Ladevorgang gezählt")
st, _, _ = ask("ollama", "gibt-es-nicht:1b")
_, text = metrics()
check(value(text, "omega_requests_total", engine="ollama", model="gibt-es-nicht:1b") == 0
      or st != 200, f"abgelehnte Anfrage ohne Modell an der Engine: {st}")

print("5) Keine Personen und Keys")
for secret in [KEY, KEY[:22], "admin", "dozent", "student", "@"]:
    check(secret not in text, f"{secret[:14]!r} kommt nicht vor")

print()
print("ERGEBNIS:", "alles bestanden" if not failures else f"{len(failures)} Fehler: {failures}")
sys.exit(1 if failures else 0)
