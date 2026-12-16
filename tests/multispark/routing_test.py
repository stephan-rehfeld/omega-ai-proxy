"""Test der Schutzregeln beim Weiterleiten an die Engines über drei simulierte Sparks.

Gesperrte Verwaltungs- und Ladeendpunkte (auch kodiert), verdächtige Pfade, Methoden, Feldnamen
in anderer Schreibung, fehlendes Modell, Ladeoptionen und Slots, die der Proxy entfernt, Modelle
einzeln über /v1/models/…, vLLM ohne Modell und Listen, wenn eine Engine fehlt.
"""

import http.client
import json
import os
import signal
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import KEY, PIDS, check, failures  # noqa: E402


def raw(method, path, body=None, key=KEY, headers=None):
    """Schickt den Pfad genau so, wie er dasteht"""
    conn = http.client.HTTPConnection("127.0.0.1", 8000, timeout=120)
    data = json.dumps(body).encode() if isinstance(body, (dict, list)) else body
    hdrs = {"Content-Type": "application/json", **(headers or {})}
    if key:
        hdrs["Authorization"] = f"Bearer {key}"
    conn.putrequest(method, path, skip_accept_encoding=True)
    for k, v in hdrs.items():
        conn.putheader(k, v)
    if data is not None:
        conn.putheader("Content-Length", str(len(data)))
    conn.endheaders(data)
    r = conn.getresponse()
    content = r.read()
    conn.close()
    try:
        return r.status, json.loads(content) if content else None
    except json.JSONDecodeError:
        return r.status, content.decode(errors="replace")


def text(v):
    return json.dumps(v, ensure_ascii=False)


print("1) Gesperrte Endpunkte und verdächtige Pfade")
for path in ["/ollama/api/pull", "/ollama/api/delete", "/ollama/api/blobs/sha256:00"]:
    st, v = raw("POST", path, {"model": "smollm2:135m"})
    check(st == 403 and "Modelle" in text(v), f"{path}: Modelle verwaltet der Betreiber ({st})")
st, v = raw("POST", "/ollama/api/signout", {})
check(st == 403 and "/api/signout" in text(v), "unbekannter Ollama-Endpunkt: 403")
st, v = raw("POST", "/ollama/%61pi/pull", {"model": "x"})
check(st == 403, "auch kodiert (%61pi)")
for path in ["/ollama/api/../api/pull", "/ollama/api/%2e%2e/api/pull", "/ollama//api/tags", "/ollama/api\\tags"]:
    st, v = raw("GET", path)
    check(st == 400, f"{path}: 400 ({st})")
for path in ["/llamacpp/models/load", "/llamacpp/slots", "/llamacpp/lora", "/llamacpp/%73lots"]:
    st, v = raw("POST", path, {"model": "smollm2-135m"})
    check(st == 403, f"{path}: Laden verwaltet der Proxy ({st})")
st, v = raw("POST", "/llamacpp/props", {})
check(st == 403, "POST /props: 403")
st, v = raw("GET", "/llamacpp/props")
check(st != 403, f"GET /props bleibt erlaubt ({st})")
for path in ["/vllm/sleep", "/vllm/collective_rpc", "/vllm/v1/load_lora_adapter"]:
    st, v = raw("POST", path, {"model": "qwen2.5-0.5b"})
    check(st == 403, f"{path}: 403")

print("2) Methoden, Feldnamen, Modell")
st, v = raw("DELETE", "/ollama/api/chat", {"model": "smollm2:135m"})
check(st == 405, f"DELETE: 405 ({st})")
st, v = raw("POST", "/ollama/api/chat", {"Model": "qwen3:0.6b", "model": "smollm2:135m", "messages": []})
check(st == 400, "Feldname in anderer Schreibung: 400")
st, v = raw("POST", "/ollama/api/chat", {"messages": [{"role": "user", "content": "hi"}]})
check(st == 400, "ohne Modell: 400")
st, v = raw("GET", "/llamacpp/v1/models?model=qwen3-0.6b")
check(st == 400 or st == 200, f"GET mit ?model bei Listen beantwortet der Proxy selbst ({st})")
st, v = raw("GET", "/llamacpp/props?autoload=true")
check(st == 400, "llama-server: ?autoload abgelehnt")
st, v = raw("GET", "/llamacpp/props?%4dodel=qwen3-0.6b")
check(st == 400, "llama-server: ?model auch kodiert abgelehnt")
st, v = raw("POST", "/llamacpp/tokenize", {"content": "Hallo"})
# Der Proxy lässt /tokenize ohne Modell durch; llama-server im Router-Modus will trotzdem eines
check(st == 200 or "model name is missing" in text(v), f"llama-server /tokenize ohne Modell weitergeleitet ({st})")
st, v = raw("POST", "/llamacpp/completion", {"model": "smollm2-135m", "prompt": "Hi", "n_predict": 2, "id_slot": 3})
check(st == 200, f"Slot-Angabe entfernt, Anfrage läuft ({st} {str(v)[:80]})")
st, v = raw("POST", "/ollama/api/generate", {"model": "smollm2:135m", "prompt": "Hi", "stream": False,
                                            "options": {"num_predict": 2, "num_ctx": 99999, "num_gpu": 0}})
check(st == 200, f"Ladeoptionen entfernt, Anfrage läuft ({st})")
st, v = raw("POST", "/vllm/v1/chat/completions", {"messages": []})
check(st == 400, "vLLM ohne Modell: 400")
st, v = raw("GET", "/vllm/health")
check(st == 200, "vLLM /health ohne Modell beantwortet der Proxy")

print("3) Einzelne Modelle und Listen")
st, v = raw("GET", "/ollama/v1/models/smollm2:135m")
check(st == 200 and v["id"] == "smollm2:135m", "bekanntes Modell")
st, v = raw("GET", "/ollama/v1/models/gibt-es-nicht")
check(st == 404, "unbekanntes Modell: 404")
st, v = raw("GET", "/ollama/api/tags")
before = sorted(m["name"] for m in v["models"])
# spark3 fällt aus: die Liste kommt aus den übrigen Rechnern
os.kill(int(PIDS["ollama3"]), signal.SIGSTOP)
try:
    st, v = raw("GET", "/ollama/api/tags")
    check(st == 200 and sorted(m["name"] for m in v["models"]) == before, "Liste ohne spark3 (dieselben Modelle)")
finally:
    os.kill(int(PIDS["ollama3"]), signal.SIGCONT)
st, v = raw("GET", "/ollama/api/tags", key="omega-falsch")
check(st == 401, "unbekannter Key: 401")
st, v = raw("GET", "/ollama/api/tags", key=None)
check(st == 401, "ohne Key: 401")

print(f"\nERGEBNIS: {'alles bestanden' if not failures else f'{len(failures)} Fehler: {failures}'}")
sys.exit(1 if failures else 0)
