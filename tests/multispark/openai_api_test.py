"""Test der OpenAI-API über alle Engines unter /openai-api/v1 mit drei simulierten Rechnern:
Modellliste, Auswahl der Engine mit und ohne Präfix, Streaming mit Token-Zählung, Fehler im
Format der OpenAI-API und Kontingente mit Modellbeschränkung."""

import json
import urllib.error
import urllib.request
import os
import sqlite3
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import BIN_DIR, KEY, P, check, failures, http  # noqa: E402

BIN = f"{BIN_DIR}/omega-proxy"
API = f"{P}/openai-api/v1"
AUTH = {"Authorization": f"Bearer {KEY}"}


def cli(*args):
    r = subprocess.run([BIN, "-c", "proxy.toml", *args], capture_output=True, text=True)
    out = (r.stdout + r.stderr).strip().splitlines()
    assert r.returncode == 0, out
    return out


def chat(model, key=KEY, stream=False, tokens=3):
    body = {"model": model, "max_tokens": tokens, "stream": stream,
            "messages": [{"role": "user", "content": "hi"}]}
    if model.startswith("ollama/") or ":" in model:
        body["reasoning_effort"] = "none"
    return http(f"{API}/chat/completions", body, {"Authorization": f"Bearer {key}"})


def openai_error(body):
    """Meldung, wenn die Antwort ein Fehler im Format der OpenAI-API ist"""
    try:
        e = json.loads(body)["error"]
    except (ValueError, KeyError, TypeError):
        return None
    return e.get("message") if isinstance(e, dict) else None


def usage_rows(since):
    db = sqlite3.connect("run/test.db")
    rows = db.execute("SELECT engine, model, path, status, prompt_tokens, completion_tokens FROM usage "
                      "WHERE id > ? ORDER BY id", (since,)).fetchall()
    db.close()
    return rows


def last_usage_id():
    db = sqlite3.connect("run/test.db")
    (i,) = db.execute("SELECT coalesce(max(id), 0) FROM usage").fetchone()
    db.close()
    return i


print("1) Modellliste über alle Engines")
st, b = http(f"{API}/models", headers=AUTH)
ids = [m["id"] for m in json.loads(b)["data"]] if st == 200 else []
print(f"      {ids}")
for wanted in ["ollama/smollm2:135m", "ollama/qwen3:0.6b", "llamacpp/qwen3-0.6b", "vllm/qwen2.5-0.5b"]:
    check(wanted in ids, f"{wanted} in der Liste")
check(all(m["object"] == "model" and m["owned_by"] == m["id"].split("/")[0] for m in json.loads(b)["data"]),
      "Einträge mit object und owned_by")
st, b = http(f"{API}/models/vllm/qwen2.5-0.5b", headers=AUTH)
check(st == 200 and json.loads(b)["id"] == "vllm/qwen2.5-0.5b", f"einzelnes Modell mit Präfix: {st}")
st, b = http(f"{API}/models/qwen3-0.6b", headers=AUTH)
check(st == 200 and json.loads(b)["id"] == "llamacpp/qwen3-0.6b", f"einzelnes Modell ohne Präfix: {st}")
st, b = http(f"{API}/models", headers={})
check(st == 401 and openai_error(b), f"ohne Key 401 im Format der OpenAI-API: {st} {b[:80]!r}")

print("2) Anfragen an jede Engine, gezählt wie an ihren eigenen Endpunkten")
since = last_usage_id()
for model, engine, name in [("ollama/smollm2:135m", "ollama", "smollm2:135m"),
                            ("llamacpp/qwen3-0.6b", "llamacpp", "qwen3-0.6b"),
                            ("vllm/qwen2.5-0.5b", "vllm", "qwen2.5-0.5b")]:
    st, b = chat(model)
    ok = st == 200 and json.loads(b)["choices"][0]["message"] is not None
    check(ok, f"{model}: {st} {'' if ok else b[:120]!r}")
rows = usage_rows(since)
print(f"      usage: {rows}")
for engine, name in [("ollama", "smollm2:135m"), ("llamacpp", "qwen3-0.6b"), ("vllm", "qwen2.5-0.5b")]:
    check(any(r[0] == engine and r[1] == name and r[2] == "/v1/chat/completions" and r[3] == 200
              and (r[5] or 0) > 0 for r in rows),
          f"{engine}/{name} mit Ausgabetoken verbucht")

print("3) Ohne Präfix, wenn nur eine Engine das Modell anbietet")
st, b = chat("qwen2.5-0.5b")
check(st == 200, f"qwen2.5-0.5b geht an vLLM: {st}")
st, b = chat("smollm2:135m")
check(st == 200, f"smollm2:135m geht an Ollama: {st}")

print("4) Streaming: Token werden auch ohne include_usage des Clients gezählt")
since = last_usage_id()
st, b = chat("ollama/qwen3:0.6b", stream=True, tokens=5)
lines = [line for line in b.decode().splitlines() if line.startswith("data: ")]
check(st == 200 and lines and lines[-1] == "data: [DONE]", f"SSE-Strom mit [DONE]: {st}, {len(lines)} Zeilen")
check(any('"usage"' in line and '"completion_tokens"' in line for line in lines), "letzter Chunk mit usage")
rows = usage_rows(since)
check(any(r[0] == "ollama" and (r[5] or 0) > 0 for r in rows), f"gestreamte Anfrage verbucht: {rows}")

print("5) Fehler im Format der OpenAI-API")
st, b = chat("gibt-es-nicht")
check(st == 404 and "gibt-es-nicht" in (openai_error(b) or ""), f"unbekanntes Modell: {st} {openai_error(b)}")
st, b = chat("ollama/gibt-es-nicht:1b")
check(st >= 400 and openai_error(b), f"unbekanntes Modell mit Präfix: {st} {openai_error(b)}")
st, b = http(f"{API}/chat/completions", {"messages": []}, AUTH)
check(st == 400 and openai_error(b), f"ohne model: {st} {openai_error(b)}")
st, b = http(f"{API}/audio/speech", {"model": "vllm/qwen2.5-0.5b"}, AUTH)
check(st == 404 and openai_error(b), f"Endpunkt, den nicht alle Engines haben: {st}")
st, b = http(f"{P}/openai-api/api/pull", {"model": "x"}, AUTH)
check(st == 404 and openai_error(b), f"Verwaltung der Engines nicht erreichbar: {st}")

st, b = http(f"{API}/models/gibt-es-nicht", headers=AUTH)
check(st == 404 and openai_error(b), "einzelnes unbekanntes Modell: 404")
st, b = http(f"{API}/models/ollama/gibt-es-nicht:1b", headers=AUTH)
check(st == 404 and openai_error(b), "einzelnes unbekanntes Modell mit Präfix: 404")
req = urllib.request.Request(f"{API}/chat/completions", data=b"kein json", headers={**AUTH, "Content-Type": "application/json"})
try:
    urllib.request.urlopen(req, timeout=30)
    st = 200
except urllib.error.HTTPError as e:
    st, b = e.code, e.read()
check(st == 400 and openai_error(b), "Body ohne JSON: 400")
st, b = http(f"{API}/chat/completions", [1, 2], AUTH)
check(st == 400 and openai_error(b), "JSON, aber kein Objekt: 400")

print("6) Kontingent mit Modellbeschränkung")
out = cli("quota", "create", "openai-test", "--requests-hour", "50", "--models", "vllm/qwen2.5-0.5b")
qid = out[-1].split()[1].rstrip(":")
k = cli("key", "create", "openai-student", "--quota", qid)[-1].split()[-1]
st, b = http(f"{API}/models", headers={"Authorization": f"Bearer {k}"})
ids = [m["id"] for m in json.loads(b)["data"]] if st == 200 else []
check(ids == ["vllm/qwen2.5-0.5b"], f"Liste nur mit dem freigegebenen Modell: {ids}")
st, b = chat("vllm/qwen2.5-0.5b", key=k)
check(st == 200, f"freigegebenes Modell: {st}")
st, b = chat("ollama/smollm2:135m", key=k)
check(st == 403 and openai_error(b), f"anderes Modell: {st} {openai_error(b)}")
st, b = http(f"{API}/models/ollama/smollm2:135m", headers={"Authorization": f"Bearer {k}"})
check(st == 404, "einzeln: nicht freigegebenes Modell gibt es für diesen Key nicht")
st, b = http(f"{API}/models/qwen2.5-0.5b", headers={"Authorization": f"Bearer {k}"})
check(st == 200 and json.loads(b)["id"] == "vllm/qwen2.5-0.5b", "einzeln: freigegebenes Modell ohne Präfix")

print()
print("ERGEBNIS:", "alles bestanden" if not failures else f"{len(failures)} Fehler: {failures}")
sys.exit(1 if failures else 0)
