"""Test: Datenauskunft und Löschung nach DSGVO. Die Auskunft enthält nichts über andere Personen,
die Löschung entfernt die Person vollständig und lässt die Daten anderer unberührt."""

import json
import os
import re
import sqlite3
import subprocess
import sys
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import BIN_DIR, P, ask, check, failures, http  # noqa: E402

BIN = f"{BIN_DIR}/omega-proxy"
DB = "run/test.db"


def cli(*args):
    r = subprocess.run([BIN, "-c", "proxy.toml", *args], capture_output=True, text=True)
    return r.returncode, r.stdout, r.stderr.strip()


def last(*args):
    code, out, err = cli(*args)
    assert code == 0, (args, err)
    return out.strip().splitlines()[-1]


def login(user, password="1234"):
    req = urllib.request.Request(f"{P}/omega/api/login", json.dumps({"username": user, "password": password}).encode(),
                                 {"Content-Type": "application/json"})
    with urllib.request.urlopen(req) as r:
        return {"Cookie": r.headers["Set-Cookie"].split(";")[0], "X-Omega-CSRF": "1"}


def sql(query, *args):
    db = sqlite3.connect(DB)
    rows = db.execute(query, args).fetchall()
    db.close()
    return rows


def word(text, w):
    return re.search(r"(?<![\w-])" + re.escape(w) + r"(?![\w-])", text) is not None


print("1) Personen, die miteinander zu tun haben")
for name, role in [("lena", "lecturer"), ("anna", "user"), ("bert", "user")]:
    last("user", "add", name, "--role", role, "--email", f"{name}@th-beispiel.de")
for name in ["admin", "lena", "anna", "bert"]:
    last("user", "password", name, "1234")
last("--as", "lena", "group", "create", "kurs")
last("--as", "lena", "group", "add", "kurs", "anna", "bert")
qid = last("--as", "lena", "quota", "create", "kurs-quota", "--group", "kurs", "--requests-day", "50").split()[1].rstrip(":")
anna_key = last("--as", "anna", "key", "create", "annas-laptop", "--quota", qid).split()[-1]
bert_key = last("--as", "bert", "key", "create", "berts-rechner", "--quota", qid).split()[-1]
for k in (anna_key, anna_key, bert_key):
    st, _, _ = ask("ollama", "smollm2:135m", key=k)
check(st == 200, "Anfragen von anna und bert")
anna_key_id = sql("SELECT k.id FROM api_keys k JOIN users u ON u.id = k.user_id WHERE u.username = 'anna'")[0][0]
last("--as", "anna", "recording", "start", str(anna_key_id), "--count", "1")
ask("ollama", "smollm2:135m", key=anna_key)
last("--as", "admin", "schedule", "exclusive", "--users", "anna,bert", "--from", "2027-05-04 08:00", "--until", "2027-05-04 10:00", "--note", "Prüfung")
admin = login("admin")
anna_id = sql("SELECT id FROM users WHERE username = 'anna'")[0][0]

print("2) Datenauskunft: alles über anna, nichts über andere")
st, body = http(f"{P}/omega/api/gdpr/anna/report", headers=admin)
html = body.decode()
check(st == 200 and html.startswith("<!doctype html>"), f"Bericht als HTML ({st}, {len(html)} Zeichen)")
for item in ["anna@th-beispiel.de", "annas-laptop", "kurs-quota", "über die Gruppe kurs", "Einzelne Anfragen (3)", "1 von 1"]:
    check(item in html, f"enthält {item!r}")
for other in ["bert", "lena", "berts-rechner", "bert@th-beispiel.de", "lena@th-beispiel.de", "admin"]:
    check(not word(html, other), f"nichts über andere: {other!r} fehlt")
check("Prüfung" not in html, "Notiz eines fremden Zeitplaneintrags fehlt")
check("[andere Person]" in html, "fremde Namen im Audit-Log geschwärzt")
st, _ = http(f"{P}/omega/api/gdpr/anna/report", headers=login("lena"))
check(st == 403, f"Lecturer bekommen keine Auskunft ({st})")
code, out, _ = cli("--as", "admin", "gdpr", "report", "anna")
check(code == 0 and "annas-laptop" in out and not word(out, "bert"), "Auskunft auch über die Kommandozeile")
check(sql("SELECT count(*) FROM audit_log WHERE action = 'gdpr.report'")[0][0] >= 2, "Auskunft im Audit-Log vermerkt")

print("2b) Selbstauskunft: jede Person über sich selbst, und nur über sich")
st, body = http(f"{P}/omega/api/me/gdpr/report", headers=login("bert"))
html = body.decode()
check(st == 200 and "berts-rechner" in html and "bert@th-beispiel.de" in html, f"bert bekommt seine Auskunft ({st})")
for other in ["anna", "lena", "annas-laptop", "anna@th-beispiel.de", "admin"]:
    check(not word(html, other), f"Selbstauskunft ohne {other!r}")
st, _ = http(f"{P}/omega/api/me/gdpr/report")
check(st == 401, f"ohne Anmeldung keine Auskunft ({st})")
check(sql("SELECT count(*) FROM audit_log WHERE action = 'gdpr.report' AND actor = 'bert'")[0][0] == 1, "Selbstauskunft im Audit-Log")

print("3) Löschung nur mit Bestätigung und nie für Administratoren")
st, body = http(f"{P}/omega/api/gdpr/anna/delete", {"confirm": "ja"}, admin)
check(st == 400, f"falsches Bestätigungswort abgelehnt ({st})")
st, body = http(f"{P}/omega/api/gdpr/admin/delete", {"confirm": "LÖSCHEN"}, admin)
check(st == 403 and "Administratoren" in body.decode(), f"Administratoren werden nicht gelöscht ({st})")
st, body = http(f"{P}/omega/api/gdpr/anna/delete", {"confirm": "LÖSCHEN"}, login("lena"))
check(st == 403, f"Lecturer dürfen nicht löschen ({st})")

print("4) anna löschen")
st, body = http(f"{P}/omega/api/gdpr/anna/delete", {"confirm": "LÖSCHEN"}, admin)
print(f"      {body.decode()}")
check(st == 200, "gelöscht")
st, _, _ = ask("ollama", "smollm2:135m", key=anna_key)
check(st == 401, f"annas Key gilt nicht mehr ({st})")
check(not sql("SELECT 1 FROM users WHERE username = 'anna'"), "Konto weg")
for table, cond in [("api_keys", "user_id = ?"), ("sessions", "user_id = ?"), ("recordings", "user_id = ?"),
                    ("usage", "user_id = ? OR key_id = " + str(anna_key_id)),
                    ("usage_summary", "user_id = ? OR key_id = " + str(anna_key_id)), ("usage_counters", "scope = 'quota' AND user_id = ?")]:
    n = sql(f"SELECT count(*) FROM {table} WHERE {cond}", anna_id)[0][0]
    check(n == 0, f"{table}: nichts mehr von anna ({n})")
check(not sql("SELECT 1 FROM group_members WHERE username = 'anna'"), "Gruppenmitgliedschaft weg")
leftovers = [r for r in sql("SELECT actor, detail FROM audit_log") if word(r[0] + " " + r[1], "anna") or "anna@" in r[1]]
check(not leftovers, f"Audit-Log ohne anna: {leftovers[:2]}")
subjects = sql("SELECT subjects FROM schedule WHERE kind = 'exklusiv'")
bert_id = sql("SELECT id FROM users WHERE username = 'bert'")[0][0]
check(subjects and json.loads(subjects[0][0])["users"] == [bert_id], f"exklusiver Eintrag nur noch mit bert: {subjects}")
st, _, _ = ask("ollama", "smollm2:135m", key=bert_key)
check(st == 200, "berts Key geht weiter")
check(sql("SELECT count(*) FROM usage u JOIN api_keys k ON k.id = u.key_id WHERE k.name = 'berts-rechner'")[0][0] == 2,
      "berts Anfragen bleiben gespeichert")

print("5) Eine Lecturerin löschen: ihre Gruppe und ihr Kontingent gehen an den löschenden Admin")
code, out, err = cli("--as", "admin", "gdpr", "delete", "lena", "--confirm", "LÖSCHEN")
check(code == 0, f"lena gelöscht: {out.strip() or err}")
admin_id = sql("SELECT id FROM users WHERE username = 'admin'")[0][0]
check(sql("SELECT owner_id FROM groups WHERE name = 'kurs'") == [(admin_id,)], "Gruppe kurs gehört jetzt admin")
check(sql("SELECT owner_id FROM quotas WHERE name = 'kurs-quota'") == [(admin_id,)], "Kontingent gehört jetzt admin")
check(sql("SELECT count(*) FROM group_members WHERE username = 'bert'")[0][0] == 1, "bert bleibt Mitglied")
st, _, _ = ask("ollama", "smollm2:135m", key=bert_key)
check(st == 200, "berts Key geht auch danach")
st, body = http(f"{P}/omega/api/gdpr/lena", headers=admin)
check(st == 404, f"lena gibt es nicht mehr ({st})")
row = sql("SELECT detail FROM audit_log WHERE action = 'gdpr.delete' ORDER BY id DESC LIMIT 1")[0][0]
check(not word(row, "lena"), f"Audit-Eintrag der Löschung ohne Namen: {row}")

print("ERGEBNIS:", "alles bestanden" if not failures else f"{len(failures)} Fehler: {failures}")
