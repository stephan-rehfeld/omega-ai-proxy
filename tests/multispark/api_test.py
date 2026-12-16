"""Test der Verwaltungs-API, der Modelllisten je Key, der Dashboard-Daten und der Einstellungen
der Engines über drei simulierte Sparks.

Erwartet in proxy.toml: [dashboard] sample_secs = 2; Ollama auf spark3 ohne OLLAMA_KEEP_ALIVE.
"""

import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import BIN_DIR, KEY, P, ask, check, failures  # noqa: E402

BIN = f"{BIN_DIR}/omega-proxy"
API = P + "/omega/api"


def cli(*args, user=None):
    cmd = [BIN, "-c", "proxy.toml"] + (["--as", user] if user else []) + list(args)
    r = subprocess.run(cmd, capture_output=True, text=True)
    return r.returncode, (r.stdout + r.stderr).strip().splitlines()


def ok(*args, user=None):
    code, out = cli(*args, user=user)
    assert code == 0, (args, out)
    return out


def call(method, path, token=None, body=None, base=API, raw=False):
    data = json.dumps(body).encode() if body is not None else None
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(base + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            content = r.read()
            status = r.status
    except urllib.error.HTTPError as e:
        content, status = e.read(), e.code
    if raw:
        return status, content
    try:
        return status, json.loads(content) if content else None
    except json.JSONDecodeError:
        return status, content.decode(errors="replace")


def session(user):
    return ok("session", "create", "--note", "Test", user=user)[-1].split()[-1]


def names(token_or_key, path, field):
    st, v = call("GET", path, token_or_key, base=P)
    return st, sorted((m.get("name") or m.get("id")) for m in (v or {}).get(field, []))


print("1) Anmeldung an der Verwaltungs-API mit Sitzungen")
for name, role in [("dozent", "lecturer"), ("dozent2", "lecturer"), ("anna", "user")]:
    ok("user", "add", name, "--role", role, user="admin")
ADMIN, DOZENT, DOZENT2, ANNA = session("admin"), session("dozent"), session("dozent2"), session("anna")
code, out = cli("session", "create")
check(code != 0, f"ohne --as keine Sitzung ({out[-1][:70]})")
check(call("GET", "/me")[0] == 401, "ohne Anmeldung: 401")
check(call("GET", "/me", KEY)[0] == 401, "ein API-Key ist keine Sitzung: 401")
st, me = call("GET", "/me", ANNA)
check(st == 200 and me["user"]["username"] == "anna" and me["managed"] is None and me["system"] is None,
      "anna sieht ihr eigenes Dashboard, ohne Verwaltung und System")
check(call("GET", "/public/dashboard")[0] == 200, "öffentliches Dashboard ohne Anmeldung")
check(call("GET", "/gibtsnicht", ANNA)[0] == 404, "unbekannter Endpunkt: 404")

print("2) Gruppe, Kontingent und Key über die API")
check(call("POST", "/groups", DOZENT, {"name": "ki-2026"})[0] == 201, "dozent legt Gruppe an")
# Mit Verzeichnis (ldap.local.toml) lässt sich ohne Konto nur aufnehmen, wer dort steht; carla fehlt
if os.path.exists("ldap.local.toml"):
    st, err = call("POST", "/groups/ki-2026/members", DOZENT, {"usernames": ["anna", "carla"]})
    check(st == 400 and "carla" in err["error"], f"carla fehlt im Verzeichnis, niemand aufgenommen: {st}")
st, added = call("POST", "/groups/ki-2026/members", DOZENT, {"usernames": ["anna"]})
print(f"      {added}")
check(st == 200 and [a["result"] for a in added] == ["New"], "anna aufgenommen")
st, q = call("POST", "/quotas", DOZENT, {"name": "praktikum", "group": "ki-2026", "tokens": {"day": 100000},
                                         "requests": {"hour": 100}, "models": ["ollama/smollm2:135m"], "note": "KI"})
print(f"      {st} {q.get('describe') if isinstance(q, dict) else q}")
check(st == 201 and q["target"] == "Gruppe ki-2026" and q["tokens"]["day"] == 100000, "Kontingent für die Gruppe angelegt")
qid = q["id"]
check(call("POST", "/groups", ANNA, {"name": "meine"})[0] == 403, "anna darf keine Gruppe anlegen: 403")
check(call("POST", "/groups/ki-2026/members", DOZENT2, {"usernames": ["x"]})[0] == 403, "dozent2 verwaltet ki-2026 nicht: 403")
check(call("GET", "/users", ANNA)[0] == 403, "anna sieht keine Benutzerliste: 403")
check(call("PATCH", "/users/niemand", ADMIN, {"role": "user"})[0] == 404, "unbekannter Benutzer: 404")
check(call("POST", "/quotas", DOZENT, {"name": "x", "foo": 1})[0] in (400, 422), "unbekanntes Feld wird abgelehnt")
st, quotas = call("GET", "/quotas", ANNA)
check(st == 200 and [x["name"] for x in quotas] == ["praktikum"], "anna sieht das Kontingent ihrer Gruppe")
st, k = call("POST", "/keys", ANNA, {"name": "laptop", "quota_id": qid})
check(st == 201 and k["key"].startswith("omega-"), "anna legt einen Key an")
ANNA_KEY = k["key"]
codes = [ask("ollama", "smollm2:135m", key=ANNA_KEY)[0] for _ in range(2)]
check(codes == [200, 200], "anna nutzt ihr Modell zweimal")
check(call("POST", "/keys", ANNA, {"name": "frei"})[0] == 403, "ohne Kontingent nur ab Lecturer: 403")
check(call("POST", "/keys", ANNA, {"name": "s", "is_super": True})[0] == 403, "Super-Key nur für Administratoren: 403")

print("3) Modelllisten zeigen nur, was der Key gerade nutzen darf")
st, tags = names(ANNA_KEY, "/api/tags", "models")
print(f"      anna /api/tags: {tags}")
check(st == 200 and tags == ["smollm2:135m"], "Kontingent mit einem Modell: nur dieses")
check(names(ANNA_KEY, "/llamacpp/v1/models", "data")[1] == [], "llama.cpp: nichts freigegeben")
check(names(ANNA_KEY, "/vllm/v1/models", "data")[1] == [], "vLLM: nichts freigegeben")
check(names(ANNA_KEY, "/v1/models", "data")[1] == ["smollm2:135m"], "Ollamas OpenAI-Liste ebenso")
st, _, _ = ask("ollama", "qwen3:0.6b", key=ANNA_KEY)
check(st == 403, "nicht freigegebenes Modell: 403")
st, body = call("POST", "/api/show", ANNA_KEY, {"model": "qwen3:0.6b"}, base=P)
check(st == 403, "auch /api/show nur für freigegebene Modelle")
SUPER = ok("key", "create", "admin-super", "--super")[-1].split()[-1]
st, all_tags = names(SUPER, "/api/tags", "models")
# Alles heißt: was die Ollama-Instanzen selbst melden. Sie teilen sich das Modellverzeichnis des
# Rechners, auf dem der Test läuft, und können mehr als die beiden Testmodelle haben.
direct = set()
for port in (11441, 11442, 11443):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/tags", timeout=5) as r:
        direct |= {m["name"] for m in json.load(r)["models"]}
check(st == 200 and all_tags == sorted(direct) and {"qwen3:0.6b", "smollm2:135m"} <= direct,
      f"Super-Key sieht alles: {all_tags}")
st, e = call("POST", "/schedule", ADMIN, {"kind": "window", "models": ["ollama/qwen3:0.6b"], "until": "+60s"})
check(st == 201, "Modellzeitfenster über die API angelegt")
time.sleep(6)
check(names(KEY, "/api/tags", "models")[1] == ["qwen3:0.6b"], "Admin-Key ohne Kontingent: nur das Modell des Fensters")
check(names(ANNA_KEY, "/api/tags", "models")[1] == [], "anna: Fenster und Kontingent schließen sich aus, nichts")
check(names(SUPER, "/api/tags", "models")[1] == all_tags, "Super-Key weiterhin alles")
check(call("DELETE", f"/schedule/{e['id']}", ADMIN)[0] == 204, "Eintrag entfernt")
st, e = call("POST", "/schedule", ADMIN, {"kind": "exclusive", "groups": ["ki-2026"], "until": "+60s"})
time.sleep(6)
check(names(KEY, "/api/tags", "models")[1] == [], "exklusiv für ki-2026: der Admin-Key sieht nichts")
check(names(ANNA_KEY, "/api/tags", "models")[1] == ["smollm2:135m"], "anna (Mitglied) sieht ihr Modell")
call("DELETE", f"/schedule/{e['id']}", ADMIN)
check(call("POST", "/schedule", DOZENT, {"kind": "window", "models": ["ollama/qwen3:0.6b"]})[0] == 403,
      "Zeitplan nur für Administratoren: 403")

print("4) Aufzeichnung über die API, Download löscht")
time.sleep(5)
st, k2 = call("POST", "/keys", ANNA, {"name": "debug", "quota_id": qid})
st, r = call("POST", "/recordings", ANNA, {"key_id": k2["id"], "count": 1})
check(st == 201 and "zeichnet auf" in r["state"], f"Aufzeichnung gestartet: {r['state']}")
check(call("POST", "/recordings", ADMIN, {"key_id": k2["id"], "count": 1})[0] == 403, "admin nicht für fremde Keys: 403")
ask("ollama", "smollm2:135m", key=k2["key"])
st, recs = call("GET", "/recordings", ANNA)
check(recs[0]["state"].startswith("bereit"), f"nach einer Anfrage bereit: {recs[0]['state']}")
check(call("GET", f"/recordings/{r['id']}/download", DOZENT)[0] == 403, "andere dürfen nicht herunterladen")
st, content = call("GET", f"/recordings/{r['id']}/download", ANNA, raw=True)
lines = content.decode().splitlines()
check(st == 200 and len(lines) == 1 and json.loads(lines[0])["model"] == "smollm2:135m", "eine Zeile JSONL")
time.sleep(0.5)
check(call("GET", f"/recordings/{r['id']}/download", ANNA, raw=True)[0] == 200,
      "nach dem Download noch zehn Minuten abrufbar, falls er nicht ankam")

print("5) Dashboards")
time.sleep(3)
st, pub = call("GET", "/public/dashboard")
nodes = sorted({s["node"] for s in pub["samples"]})
requests_now = pub["hourly"][-1]["requests"]
print(f"      {len(pub['samples'])} Proben von {nodes}; diese Stunde {requests_now} Anfragen, {pub['hourly'][-1]['tokens']} Token")
check(nodes == ["spark1", "spark2", "spark3"] and any(s["loaded"] > 0 for s in pub["samples"]), "Proben aller Sparks")
live = {n["name"]: n["models"] for n in pub["nodes"]}
check(sorted(live) == nodes and any(live.values())
      and all(m["usage"] in ("busy", "recent", "idle", "loading", "unloading") for ms in live.values() for m in ms),
      "geladene Modelle je Spark mit Ampel")
check(requests_now >= 3 and "anna" not in json.dumps(pub), "Anfragen je Stunde, ohne Personenbezug")
st, e = call("POST", "/schedule", ADMIN, {"kind": "exclusive", "groups": ["ki-2026"], "users": ["anna"],
                                          "note": "Sprechstunde mit anna", "until": "+600s"})
check(st == 201, "exklusive Nutzung für anna und ki-2026 angelegt")
st, plan = call("GET", "/public/schedule")
line = json.dumps(plan, ensure_ascii=False)
print(f"      öffentlicher Plan: {[(x['subject'], x['describe']) for x in plan]}")
check(st == 200 and any(x["subject"] == "Exklusiv für einen Benutzer; Gruppe ki-2026" for x in plan),
      f"öffentlicher Zeitplan mit Gruppe, aber ohne Person: {line[:140]}")
check("anna" not in line and "Sprechstunde" not in line, "weder Personenname noch Anmerkung im öffentlichen Plan")
check(all(not x["kind"].get(k) for x in plan for k in ("users", "keys", "groups")),
      f"keine IDs von Personen, Schlüsseln oder Gruppen: {line[:140]}")
call("DELETE", f"/schedule/{e['id']}", ADMIN)
st, d = call("GET", "/me", DOZENT)
anna_usage = [p for q in d["managed"]["quotas"] for p in q["usage"] if p["user"] == "anna"]
check(st == 200 and anna_usage and anna_usage[0]["usage"]["day"]["requests"] >= 3, "dozent sieht annas Verbrauch")
st, d = call("GET", "/me", ADMIN)
check(d["system"]["usage"]["total"]["requests"] >= 3 and d["system"]["users"] >= 4, "admin sieht das ganze System")
st, d = call("GET", "/me", ANNA)
check(len(d["keys"]) == 2 and d["quotas"][0]["usage"][0]["usage"]["day"]["requests"] >= 3, "anna sieht Keys und Kontingent")

print("6) Engines: empfohlene Einstellungen, Prüfung und Korrektur")
st, status = call("GET", "/status", ADMIN)
spark1 = next(n for n in status["nodes"] if n["name"] == "spark1")
settings = [s for e in spark1["engines"] for s in e["settings"]]
print("      " + "\n      ".join(settings))
check(any(s.startswith("OLLAMA_MAX_LOADED_MODELS=") for s in settings)
      and any("--no-models-autoload --models-max" in s for s in settings), "Einstellungen je Spark berechnet")
check(not spark1["issues"], f"spark1 richtig eingestellt: {spark1['issues']}")
check(call("GET", "/status", DOZENT)[0] == 403, "Status nur für Administratoren")
# Ein Modell auf spark3, das Ollama nur befristet hält (wie ohne OLLAMA_KEEP_ALIVE=-1)
call("POST", "/api/generate", None, {"model": "smollm2:135m", "keep_alive": "5m", "prompt": ""}, base="http://127.0.0.1:11443")
st, ps = call("GET", "/api/ps", base="http://127.0.0.1:11443")
before = [m["expires_at"][:4] for m in ps["models"]]
time.sleep(7)
st, ps = call("GET", "/api/ps", base="http://127.0.0.1:11443")
after = [m["expires_at"][:4] for m in ps["models"]]
st, status = call("GET", "/status", ADMIN)
spark3 = next(n for n in status["nodes"] if n["name"] == "spark3")
print(f"      Ablaufjahr vorher {before}, nachher {after}; {spark3['issues']}")
check(before and int(before[0]) < 2200 and int(after[0]) > 2200, "Proxy hat keep_alive auf unbefristet zurückgesetzt")
check(any("OLLAMA_KEEP_ALIVE=-1" in i for i in spark3["issues"]), "und meldet die fehlende Einstellung")
out = ok("engines", user="admin")
check(any("OLLAMA_MAX_LOADED_MODELS" in line for line in out), "auch über die Kommandozeile")

print("7) Sitzungen widerrufen, Sperren")
st, sessions = call("GET", "/sessions", ANNA)
check(call("DELETE", f"/sessions/{sessions[0]['id']}", ANNA)[0] == 204, "anna widerruft ihre Sitzung")
check(call("GET", "/me", ANNA)[0] == 401, "danach: 401")
ANNA = session("anna")
check(call("PATCH", "/users/anna", ADMIN, {"blocked": True})[0] == 200, "admin sperrt anna über die API")
check(call("GET", "/me", ANNA)[0] == 401, "Sitzung einer gesperrten Person: 401")
call("PATCH", "/users/anna", ADMIN, {"blocked": False})
st, log = call("GET", "/audit?limit=200", ADMIN)
check(any(e["action"] == "session.create" for e in log) and any(e["actor"] == "dozent" for e in log), "Audit-Log über die API")

print("8) Aufräumen: Keys, Mitglieder, Kontingente, Gruppen, Aufzeichnung stoppen, Auskunft")
st, k3 = call("POST", "/keys", ANNA, {"name": "umhaengen", "quota_id": qid})
check(call("PUT", f"/keys/{k3['id']}/quota", ANNA, {"quota_id": None})[0] == 403, "ohne Kontingent nur ab Lecturer")
check(call("PUT", f"/keys/{k3['id']}/quota", ANNA, {"quota_id": qid})[0] == 204, "Key einem Kontingent zuordnen")
st, r = call("POST", "/recordings", ANNA, {"key_id": k3["id"], "count": 5})
st, stopped = call("POST", "/recordings/stop", ANNA, {"key_id": k3["id"]})
check(st == 200, f"Aufzeichnung gestoppt ({stopped})")
check(call("POST", "/recordings/stop", ANNA, {"key_id": k3["id"]})[0] >= 400, "nichts mehr zu stoppen")
check(call("GET", "/gdpr/anna", ADMIN)[0] == 200, "Vorschau der Auskunft für Administratoren")
st, report = call("GET", "/gdpr/anna/report", ADMIN, raw=True)
check(st == 200 and b"anna" in report, "Auskunft als Seite")
check(call("GET", "/gdpr/anna", DOZENT)[0] == 403, "Auskunft nur für Administratoren")
check(call("GET", "/gdpr/niemand/report", ADMIN)[0] == 404, "Auskunft über unbekannte Person: 404")
st, report = call("GET", "/me/gdpr/report", ANNA, raw=True)
check(st == 200 and b"anna" in report, "eigene Auskunft")
check(call("DELETE", "/groups/ki-2026/members/anna", DOZENT2)[0] == 403, "fremde Gruppe: 403")
check(call("DELETE", "/groups/ki-2026/members/anna", DOZENT)[0] == 204, "anna aus der Gruppe entfernt")
check(call("DELETE", "/groups/ki-2026/members/anna", DOZENT)[0] == 404, "nicht (mehr) Mitglied: 404")
check(call("DELETE", f"/quotas/{qid}", ANNA)[0] == 403, "anna entfernt kein Kontingent")
st, err = call("DELETE", "/groups/ki-2026", DOZENT)
check(st == 400 and "ki-2026" in json.dumps(err, ensure_ascii=False), f"Gruppe mit Kontingent bleibt ({err})")
st, err = call("DELETE", f"/quotas/{qid}", DOZENT)
check(st == 400, f"Kontingent mit Keys bleibt ({err})")
for key in call("GET", "/keys", ANNA)[1]:
    if key.get("quota_id") == qid:
        call("DELETE", f"/keys/{key['id']}", ANNA)
check(call("DELETE", f"/quotas/{qid}", DOZENT)[0] == 204, "ohne Keys: Kontingent entfernt")
check(call("DELETE", f"/quotas/{qid}", DOZENT)[0] == 404, "schon entfernt: 404")
check(call("DELETE", "/groups/ki-2026", DOZENT2)[0] == 403, "fremde Gruppe löschen: 403")
check(call("DELETE", "/groups/ki-2026", DOZENT)[0] == 204, "Gruppe gelöscht")
check(call("DELETE", "/groups/ki-2026", DOZENT)[0] == 404, "schon gelöscht: 404")
st, months = call("GET", "/usage/months", ADMIN)
check(st == 200 and months == [], "noch kein abgelaufener Monat")
check(call("GET", "/usage/months/2001-01", ADMIN)[0] == 404, "Monat ohne Daten: 404")
check(call("GET", "/usage/months/kein-monat", ADMIN)[0] == 404, "kein Monat: 404")

print("ERGEBNIS:", "alles bestanden" if not failures else f"{len(failures)} Fehler: {failures}")
sys.exit(1 if failures else 0)
