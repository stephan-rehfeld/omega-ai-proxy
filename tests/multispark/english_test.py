"""Test der englischen Ausgaben: Proxy mit language = "en", Kommandozeile mit englischer Locale und
ein eigener Agent auf Englisch. Die übrigen Tests laufen auf Deutsch; die Software ist zweisprachig,
deshalb laufen hier die wichtigsten Abläufe einmal auf Englisch: Start und Ende, Laden und
Verdrängen, die Befehle der Kommandozeile mit ihren Fehlermeldungen, Gruppen, Kontingente, Keys,
Sitzungen, Zeitplan, Pool, Aufzeichnung, Auskunft.

Startet einen eigenen Proxy auf :8030 (eigene Datenbank) und einen Agenten auf :9230 mit einer
vLLM-Attrappe; Ollama und llama-server kommen aus start.sh. Der Proxy aus start.sh wird vorher
beendet, damit nur einer die Engines steuert.
"""

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import BIN_DIR, PIDS, check, failures  # noqa: E402

PROXY = f"{BIN_DIR}/omega-proxy"
AGENT = f"{BIN_DIR}/omega-agent"
D = "run/en"
CONFIG = f"{D}/proxy.toml"
URL = "http://127.0.0.1:8030"
ENV = {**os.environ, "LC_ALL": "en_US.UTF-8", "LANG": "en_US.UTF-8"}
GERMAN = re.compile(r"\b(der|die|das|nicht|und|für|Kontingent|Gruppe|angelegt|gelöscht|Sitzung)\b")

shutil.rmtree(D, ignore_errors=True)
os.makedirs(f"{D}/logs")
with open(CONFIG, "w") as f:
    f.write(f"""listen = "127.0.0.1:8030"
database = "{D}/test.db"
first_admin = "admin"
language = "en"
profile = "university"

[auth]
methods = ["password", "totp"]
registration = "local"
min_password_length = 4

[recording]
key_file = "{D}/recording.key"

[scheduler]
min_resident_secs = 1
max_wait_secs = 30
reconcile_secs = 2

[[nodes]]
name = "spark3"
memory_total_mb = 800
ollama = {{ url = "http://127.0.0.1:11443" }}

[[nodes]]
name = "en-agent"
memory_total_mb = 1000
agent = {{ url = "http://127.0.0.1:9230", token = "t-en" }}
llamacpp = {{ url = "http://127.0.0.1:8181" }}

[nodes.model_memory_mb]
"llamacpp/qwen3-0.6b" = 600
"llamacpp/smollm2-135m" = 300
""")
with open(f"{D}/agent.toml", "w") as f:
    f.write(f"""listen = "127.0.0.1:9230"
token = "t-en"
log_dir = "{D}/logs"

[memory]
source = "meminfo"

[[vllm]]
name = "en-model"
port = 8130
memory_mb = 300
command = ["python3", "-I", "../../tools/fake_vllm.py", "--model", "{{name}}", "--port", "{{port}}", "--startup-secs", "2"]
""")


def cli(*args, user="admin", stdin=None):
    cmd = [PROXY, "-c", CONFIG] + (["--as", user] if user else []) + list(args)
    r = subprocess.run(cmd, capture_output=True, text=True, env=ENV, input=stdin)
    return r.returncode, (r.stdout + r.stderr).strip()


def ok(*args, **kw):
    code, out = cli(*args, **kw)
    if code != 0:
        print(f"      {' '.join(args)}: {out}")
    return out if code == 0 else None


def english(out, what):
    """Ausgabe vorhanden und ohne deutsche Wörter"""
    german = GERMAN.findall(out or "")
    check(out is not None and not german, f"{what} auf Englisch{f' (deutsch: {german})' if german else ''}")


def ask(model, path="/ollama/api/generate", body=None):
    body = body or {"model": model, "prompt": "Hi", "stream": False, "options": {"num_predict": 2}}
    req = urllib.request.Request(URL + path, data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json", "Authorization": f"Bearer {KEY}"})
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


# Nur ein Proxy soll die Engines steuern
try:
    os.kill(int(PIDS["proxy"]), signal.SIGTERM)
    time.sleep(2)
except (KeyError, ProcessLookupError):
    pass

agent = subprocess.Popen([AGENT, "-c", f"{D}/agent.toml"], stdout=open(f"{D}/agent.log", "w"),
                         stderr=subprocess.STDOUT, env=ENV)
proxy = None
try:
    print("1) Kommandozeile vor dem Start")
    english(ok("user", "add", "lena", "--role", "lecturer", "--email", "lena@example.org"), "user add")
    english(ok("user", "add", "max", "--email", "max@example.org"), "user add (User)")
    english(ok("user", "password", "max", stdin="geheim\n"), "user password von stdin")
    english(ok("user", "password", "lena", "geheim"), "user password")
    english(ok("user", "role", "max", "user"), "user role")
    english(ok("user", "block", "max"), "user block")
    out = ok("user", "list")
    english(out, "user list")
    check(out and "blocked" in out, "gesperrt als blocked")
    code, out = cli("key", "list", user="max")
    check(code != 0 and "max is blocked" in out, f"gesperrt: Fehlermeldung ({out})")
    english(ok("user", "unblock", "max"), "user unblock")
    english(ok("user", "deactivate", "max"), "user deactivate")
    code, out = cli("key", "list", user="max")
    check(code != 0 and "deactivated" in out, "deaktiviert: Fehlermeldung")
    english(ok("user", "activate", "max"), "user activate")
    code, out = cli("key", "list", user="niemand")
    check(code != 0 and "no user niemand" in out, "unbekannter Benutzer")

    english(ok("group", "create", "course", user="lena"), "group create")
    english(ok("group", "add", "course", "max", "newbie", user="lena"), "group add")
    english(ok("group", "add", "course", "max", user="lena"), "group add (schon Mitglied)")
    out = ok("group", "list", user="lena")
    english(out, "group list")
    check(out and "course" in out and "managed by lena" in out, "Gruppe mit Leitung")
    english(ok("quota", "create", "lab", "--group", "course", "--requests-hour", "50", user="lena"), "quota create")
    out = ok("quota", "list", user="lena")
    qid = re.search(r"#?(\d+)", out or "").group(1) if out else "1"
    english(out, "quota list")
    english(ok("quota", "show", qid, user="lena"), "quota show")
    out = ok("group", "show", "course", user="lena")
    english(out, "group show")
    check(out and "quota #" in out, "Gruppe zeigt ihr Kontingent")
    english(ok("group", "remove", "course", "newbie", user="lena"), "group remove")
    code, out = cli("group", "delete", "course", user="lena")
    check(code != 0 and "quota" in out, f"Gruppe mit Kontingent bleibt ({out})")

    out = ok("key", "create", "laptop", "--quota", qid, user="max")
    english(out, "key create")
    MAX_KEY = out.split()[-1] if out else ""
    out = ok("key", "create", "admin-key", "--super")
    KEY = out.split()[-1] if out else ""
    out = ok("key", "list", user="max")
    english(out, "key list")
    kid = re.search(r"^\s*(\d+)", out, re.M).group(1) if out else "1"
    english(ok("key", "quota", kid, qid, user="lena"), "key quota")
    code, out = cli("key", "quota", kid, "viele", user="lena")
    check(code != 0 and "ID or \"none\"" in out, "key quota: ungültige Angabe")
    code, out = cli("key", "quota", kid, "none", user="max")
    check(code != 0 and "unlimited keys only from lecturer upwards" in out, "unbegrenzt erst ab Lecturer")
    english(ok("key", "quota", kid, "none", user=None), "key quota none")
    english(ok("recording", "start", kid, "--count", "2", user="max"), "recording start")
    english(ok("recording", "list", user="max"), "recording list")
    english(ok("recording", "stop", kid, user="max"), "recording stop")
    english(ok("key", "revoke", kid, user="max"), "key revoke")
    out = ok("key", "list", user="max")
    check(out and "revoked" in out, "widerrufener Key als revoked")
    english(ok("quota", "remove", qid, user="lena"), "quota remove")
    english(ok("group", "delete", "course", user="lena"), "group delete")

    out = ok("session", "create", "--note", "script", user="lena")
    english(out, "session create")
    out = ok("session", "list", user="lena")
    english(out, "session list")
    sid = re.search(r"^\s*(\d+)", out, re.M).group(1) if out else "1"
    english(ok("session", "revoke", sid, user="lena"), "session revoke")
    out = ok("session", "list", user="lena")
    check(out and "revoked" in out, "widerrufene Sitzung als revoked")

    english(ok("schedule", "pin", "ollama/smollm2:135m", "--node", "spark3", "--until", "+1h"), "schedule pin")
    english(ok("schedule", "exclusive", "--users", "lena", "--from", "+2h", "--until", "+3h", "--note", "exam"),
            "schedule exclusive")
    out = ok("schedule", "list")
    english(out, "schedule list")
    for line in (out or "").splitlines():
        if m := re.match(r"\s*(\d+)\s", line):
            english(ok("schedule", "remove", m.group(1)), f"schedule remove {m.group(1)}")
    english(ok("audit", "list", "--limit", "20"), "audit list")
    english(ok("usage", "prune", "--older-than-days", "400"), "usage prune")
    english(ok("outbox", "list"), "outbox list")
    code, out = cli("mail", "templates")
    check(code != 0 and "no mail sending set up" in out, "mail templates ohne [mail]")
    code, out = cli("mail", "test", "x@example.org")
    check(code != 0 and "[mail]" in out, "mail test ohne [mail]")
    code, out = cli("ldap", "find", "x")
    check(code != 0 and "[ldap] is missing" in out, "ldap ohne [ldap]")
    out = subprocess.run([PROXY, "-c", CONFIG, "gdpr", "report", "max"], capture_output=True, text=True, env=ENV)
    check(out.returncode == 0 and "<html" in out.stdout.lower(), "gdpr report")

    print("2) Proxy auf Englisch: Start, Laden, Verdrängen, Pool, Ende")
    log = open(f"{D}/proxy.log", "w")
    proxy = subprocess.Popen([PROXY, "-c", CONFIG, "serve"], stdout=log, stderr=subprocess.STDOUT, env=ENV)
    for _ in range(60):
        try:
            urllib.request.urlopen(URL + "/omega/status", timeout=2)
            break
        except (urllib.error.URLError, ConnectionError):
            time.sleep(0.5)
    st, _ = ask("smollm2:135m")
    check(st == 200, f"Ollama-Modell geladen ({st})")
    st, _ = ask("qwen3:0.6b")
    check(st == 200, "zweites Modell; das erste muss weichen")
    st, _ = ask("en-model", "/vllm/v1/chat/completions",
                {"model": "en-model", "messages": [{"role": "user", "content": "hi"}], "max_tokens": 2})
    check(st == 200, f"vLLM-Attrappe über den englischen Agenten ({st})")
    st, _ = ask("qwen3-0.6b", "/llamacpp/v1/chat/completions",
                {"model": "qwen3-0.6b", "messages": [{"role": "user", "content": "hi"}], "max_tokens": 2})
    check(st == 200, f"llama-server ({st})")
    english(ok("pool", "out", "spark3", "--reason", "maintenance"), "pool out")
    english(ok("pool", "list"), "pool list")
    english(ok("pool", "in", "spark3"), "pool in")
    english(ok("engines"), "engines")
    time.sleep(3)
    proxy.send_signal(signal.SIGTERM)
    proxy.wait(timeout=90)
    proxy = None
    with open(f"{D}/proxy.log") as f:
        text = f.read()
    for needle in ["listening on", "shutting down", "loaded"]:
        check(needle in text, f"Log enthält „{needle}“")
    lines = [re.sub(r"\x1b\[[0-9;]*m", "", line) for line in text.splitlines()]
    german = [line for line in lines if GERMAN.search(line.split(":", 3)[-1])]
    check(not german, f"Log ohne deutsche Meldungen ({german[:3]})")
finally:
    if proxy:
        proxy.send_signal(signal.SIGTERM)
        proxy.wait(timeout=90)
    agent.send_signal(signal.SIGTERM)
    agent.wait(timeout=30)
with open(f"{D}/agent.log") as f:
    text = re.sub(r"\x1b\[[0-9;]*m", "", f.read())
check("en-model" in text and not GERMAN.search(text), "Log des Agenten auf Englisch")

print(f"\nERGEBNIS: {'alles bestanden' if not failures else f'{len(failures)} Fehler: {failures}'}")
sys.exit(1 if failures else 0)
