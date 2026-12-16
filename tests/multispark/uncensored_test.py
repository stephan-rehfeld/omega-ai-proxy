"""Test der uncensored Modelle über die Verwaltungs-API und die Endpunkte der Engines.

Markieren durch Administratoren, Erlaubnis für Lecturer, uncensored Kontingente mit Zweck,
Sichtbarkeit der Modelle, Bestätigung uncensored Keys mit der Authenticator-App, Mail und
Audit-Log, die Trennung zwischen normalen und uncensored Keys bei Anfragen und Modelllisten,
Super-Keys, der Entzug der Erlaubnis und der öffentliche Zeitplan.

Läuft gegen eine frische Datenbank (stop.sh, start.sh). Ohne Umgebung wie die übrigen Tests:
Proxy auf :8000 mit proxy.toml, Modelle smollm2:135m (uncensored) und qwen3:0.6b in Ollama.
"""

import base64
import hashlib
import hmac
import json
import os
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from passkey import SoftPasskey  # noqa: E402

# Die Tests prüfen deutsche Meldungen; die Kommandozeile spricht die Sprache des Systems
os.environ["LC_ALL"] = "de_DE.UTF-8"
P = os.environ.get("OMEGA_URL", "http://127.0.0.1:8000")
CONFIG = os.environ.get("OMEGA_CONFIG", "proxy.toml")
BIN = os.environ.get("OMEGA_BIN", os.environ.get("OMEGA_BIN_DIR", "../../target/debug") + "/omega-proxy")
API = P + "/omega/api"
UNC = os.environ.get("OMEGA_UNCENSORED_MODEL", "smollm2:135m")
# Herkunft für Passkeys: ui.public_url des Proxys
PUBLIC_URL = os.environ.get("OMEGA_PUBLIC_URL", "http://localhost:8000")
NORMAL = os.environ.get("OMEGA_NORMAL_MODEL", "qwen3:0.6b")
PURPOSE = "Red Team im abgesprochenen Penetrationstest des Praktikums IT-Sicherheit"

failures = []


def check(ok, text):
    print(f"   {'OK ' if ok else 'FEHLER'} {text}")
    if not ok:
        failures.append(text)


class Session:
    """Angemeldet über das Cookie der Oberfläche"""

    def __init__(self):
        self.cookie = None

    def call(self, method, path, body=None, base=API, key=None):
        data = json.dumps(body).encode() if body is not None else None
        headers = {"Content-Type": "application/json", "X-Omega-CSRF": "1"}
        if self.cookie:
            headers["Cookie"] = self.cookie
        if key:
            headers["Authorization"] = f"Bearer {key}"
        req = urllib.request.Request(base + path, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=240) as r:
                content, status, cookie = r.read(), r.status, r.headers.get("Set-Cookie")
        except urllib.error.HTTPError as e:
            content, status, cookie = e.read(), e.code, e.headers.get("Set-Cookie")
        if cookie:
            self.cookie = cookie.split(";")[0]
        try:
            return status, json.loads(content) if content else None
        except json.JSONDecodeError:
            return status, content


def totp(secret, step):
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    mac = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    off = mac[-1] & 15
    return "%06d" % ((struct.unpack(">I", mac[off:off + 4])[0] & 0x7FFFFFFF) % 1_000_000)


class Person:
    """Meldet sich mit Passwort an und richtet die Authenticator-App ein. Jeder Code gilt nur
    einmal, der Proxy nimmt aber den des nächsten Zeitschritts schon an: `code()` liefert
    jeweils den nächsten unverbrauchten und wartet, wenn nötig."""

    def __init__(self, name):
        self.name = name
        self.s = Session()
        st, _ = self.s.call("POST", "/login", {"username": name, "password": "1234"})
        assert st == 200, (name, st)
        st, setup = self.s.call("POST", "/me/totp")
        assert st == 200, (name, st, setup)
        self.secret = setup["secret"]
        self.used = int(time.time()) // 30 - 1
        st, b = self.s.call("POST", "/me/totp/confirm", {"code": self.code()})
        assert st == 204, (name, st, b)
        self.s.call("POST", "/me/recovery-codes")
        st, b = self.s.call("POST", "/me/enroll/finish")
        assert st == 204, (name, st, b)

    def code(self):
        while self.used + 1 > int(time.time()) // 30 + 1:
            time.sleep(1)
        self.used = max(self.used + 1, int(time.time()) // 30 - 1)
        return totp(self.secret, self.used)

    def call(self, *args, **kw):
        return self.s.call(*args, **kw)


def cli(*args):
    r = subprocess.run([BIN, "-c", CONFIG] + list(args), capture_output=True, text=True)
    assert r.returncode == 0, (args, r.stdout, r.stderr)


def ask(key, model):
    st, b = Session().call("POST", "/api/generate", {"model": model, "prompt": "hi", "stream": False,
                                                     "think": False, "options": {"num_predict": 2}},
                           base=P, key=key)
    return st, b


def tags(key):
    st, b = Session().call("GET", "/api/tags", base=P, key=key)
    return [m["name"] for m in b["models"]] if st == 200 else st


def full(model):
    return "ollama/" + (model if ":" in model else model + ":latest")


def main():
    print("== Vorbereitung")
    for name, role in [("admin", None), ("unc-lehre", "lecturer"), ("unc-stud", "user")]:
        if role:
            cli("user", "add", name, "--role", role, "--email", f"{name}@example.org")
        cli("user", "password", name, "1234")
    admin, dozent, student = Person("admin"), Person("unc-lehre"), Person("unc-stud")
    st, _ = dozent.call("POST", "/groups", {"name": "unc-pentest"})
    check(st in (200, 201), "Lecturer legt eine Gruppe an")
    dozent.call("POST", "/groups/unc-pentest/members", {"usernames": ["unc-stud"]})
    st, q = dozent.call("POST", "/quotas", {"name": "unc-normal", "group": "unc-pentest", "tokens": {"day": 100000}})
    check(st == 201, "normales Kontingent")
    normal_quota = q["id"]
    st, k = student.call("POST", "/keys", {"name": "normal", "quota_id": normal_quota})
    check(st == 201, "normaler Key des Studenten")
    student_normal = k["key"]

    print("== Markieren und Sichtbarkeit")
    st, _ = dozent.call("PUT", "/uncensored/models", {"model": full(UNC), "uncensored": True})
    check(st == 403, "nur Administratoren markieren Modelle")
    st, _ = admin.call("PUT", "/uncensored/models", {"model": "ollama/" + UNC, "uncensored": True})
    check(st == 204, f"Administrator markiert {UNC}")
    _, overview = admin.call("GET", "/uncensored")
    check(overview["models"] == [full(UNC)], f"Markierung normalisiert: {overview['models']}")
    _, models = admin.call("GET", "/models")
    check(any(m["id"] == full(UNC) and m["uncensored"] for m in models), "Administratoren sehen das Modell mit Label")
    for who, p in [("Student", student), ("Lecturer ohne Erlaubnis", dozent)]:
        _, models = p.call("GET", "/models")
        check(not any(m["id"] == full(UNC) for m in models), f"{who} sieht das uncensored Modell nicht")
        _, me = p.call("GET", "/me")
        check(me["uncensored"]["sees"] is False and me["uncensored"]["models"] == [], f"{who}: /me ohne uncensored Modelle")

    print("== Kontingente")
    body = {"name": "unc-pentest", "group": "unc-pentest", "tokens": {"day": 100000}, "uncensored": True,
            "purpose": PURPOSE}
    st, _ = dozent.call("POST", "/quotas", body)
    check(st == 403, "ohne Erlaubnis kein uncensored Kontingent")
    st, _ = admin.call("PUT", "/uncensored/lecturers/unc-stud", {"uncensored": True})
    check(st == 400, "die Erlaubnis gibt es nur für Lecturer")
    st, _ = admin.call("PUT", "/uncensored/lecturers/unc-lehre", {"uncensored": True})
    check(st == 204, "Administrator erteilt die Erlaubnis")
    st, _ = dozent.call("POST", "/quotas", {**body, "purpose": "kurz"})
    check(st == 400, "ohne ausreichenden Zweck abgelehnt")
    st, _ = dozent.call("POST", "/quotas", {**body, "models": [full(NORMAL)]})
    check(st == 400, "uncensored Kontingent nur mit uncensored Modellen")
    st, _ = dozent.call("POST", "/quotas", {"name": "unc-falsch", "group": "unc-pentest", "models": [full(UNC)]})
    check(st == 400, "normales Kontingent ohne uncensored Modelle")
    st, q = dozent.call("POST", "/quotas", body)
    check(st == 201 and q["uncensored"] and "uncensored" in q["describe"], "uncensored Kontingent angelegt")
    unc_quota = q["id"]
    _, log = admin.call("GET", "/audit?limit=20")
    check(any(e["action"] == "quota.create.uncensored" and PURPOSE in e["detail"] for e in log), "Zweck im Audit-Log")
    _, models = student.call("GET", "/models")
    check(any(m["id"] == full(UNC) and m["uncensored"] for m in models), "Student sieht das Modell jetzt")

    print("== Keys des Studenten")
    st, _ = student.call("POST", "/keys", {"name": "falsch", "quota_id": unc_quota})
    check(st == 400, "gegen ein uncensored Kontingent kein normaler Key")
    key = {"name": "pentest", "quota_id": unc_quota, "uncensored": True}
    st, _ = student.call("POST", "/keys", key)
    check(st == 403, "ohne Bestätigung abgelehnt")
    st, _ = student.call("POST", "/keys", {**key, "confirm": {"code": "000000"}})
    check(st == 400, "falscher Code abgelehnt")
    st, k = student.call("POST", "/keys", {**key, "confirm": {"code": student.code()}})
    check(st == 201, f"mit Code bestätigt: {st} {k}")
    student_unc = k["key"]
    _, outbox = admin.call("GET", "/outbox")
    mail = [m for m in outbox if m["to"] == "unc-stud@example.org" and "uncensored" in m["subject"]]
    check(len(mail) == 1 and "dienstliche Zwecke" in mail[0]["body"] and PURPOSE in mail[0]["body"],
          "Mail mit Hinweis und Zweck des Kontingents")
    _, keys = student.call("GET", "/keys")
    check([k["uncensored"] for k in keys if k["name"] == "pentest"] == [True], "Key in der Liste als uncensored")
    # Bestätigung mit Passkey (Software-Authenticator aus passkey.py)
    passkey = SoftPasskey(PUBLIC_URL)
    st, reg = student.call("POST", "/me/passkeys/start", {"name": "Laptop"})
    st, _ = student.call("POST", "/me/passkeys/finish", {"id": reg["id"], "credential": passkey.create(reg["options"])})
    check(st == 204, "Student richtet einen Passkey ein")
    st, c = student.call("POST", "/me/confirm/passkey")
    st, _ = student.call("POST", "/keys", {**key, "name": "pk", "confirm": {
        "id": c["id"], "credential": passkey.get(c["options"], tamper=True)}})
    check(st == 400, "verfälschte Bestätigung mit Passkey abgelehnt")
    st, c = student.call("POST", "/me/confirm/passkey")
    st, k = student.call("POST", "/keys", {**key, "name": "pk", "confirm": {
        "id": c["id"], "credential": passkey.get(c["options"])}})
    check(st == 201, f"mit Passkey bestätigt: {st}")
    st, _ = student.call("POST", "/keys", {**key, "name": "pk2", "confirm": {"etwas": "anderes"}})
    check(st == 400, "Bestätigung in unbekannter Form abgelehnt")

    print("== Anfragen")
    check(tags(student_unc) == [UNC], f"uncensored Key sieht nur {UNC}: {tags(student_unc)}")
    check(UNC not in tags(student_normal), "normaler Key sieht das uncensored Modell nicht")
    st, _ = ask(student_unc, UNC)
    check(st == 200, f"uncensored Key erreicht {UNC} ({st})")
    st, b = ask(student_unc, NORMAL)
    check(st == 403, f"uncensored Key erreicht {NORMAL} nicht ({st})")
    st, b = ask(student_normal, UNC)
    check(st == 403 and b"nicht verf" in json.dumps(b).encode(), f"normaler Key erreicht {UNC} nicht ({st} {b})")
    st, _ = Session().call("POST", "/api/show", {"model": UNC}, base=P, key=student_normal)
    check(st == 403, "auch keine Metadaten über /api/show")
    st, k = admin.call("POST", "/keys", {"name": "super", "is_super": True})
    st, _ = ask(k["key"], UNC)
    check(st == 200, "Super-Keys dürfen alles")

    print("== Eigene Keys von Lecturer und Administrator")
    st, _ = admin.call("POST", "/keys", {"name": "a-unc", "uncensored": True})
    check(st == 400, "eigener Key nur mit Zweck")
    st, k = admin.call("POST", "/keys", {"name": "a-unc", "uncensored": True, "purpose": PURPOSE})
    check(st == 201, "Administrator ohne Bestätigung")
    admin_unc = k["key"]
    own = {"name": "d-unc", "uncensored": True, "purpose": PURPOSE}
    st, _ = dozent.call("POST", "/keys", own)
    check(st == 403, "Lecturer muss bestätigen")
    st, k = dozent.call("POST", "/keys", {**own, "confirm": {"code": dozent.code()}})
    check(st == 201, "Lecturer mit Bestätigung")
    dozent_unc = k["key"]
    check(tags(dozent_unc) == [UNC], "Key des Lecturers sieht nur uncensored Modelle")

    print("== Erlaubnis entziehen")
    admin.call("PUT", "/uncensored/lecturers/unc-lehre", {"uncensored": False})
    check(tags(dozent_unc) == 401, "eigener Key des Lecturers gilt nicht mehr")
    check(tags(student_unc) == [UNC], "das Kontingent des Studenten gilt weiter")
    st, _ = dozent.call("POST", "/quotas", {**body, "name": "unc-neu"})
    check(st == 403, "keine neuen uncensored Kontingente")
    check(tags(admin_unc) == [UNC], "Administratoren behalten ihre Keys")

    print("== Öffentlicher Zeitplan")
    st, e = admin.call("POST", "/schedule", {"kind": "window", "models": [full(UNC), full(NORMAL)], "until": "+2m"})
    check(st in (200, 201), f"Zeitfenster mit beiden Modellen ({st} {e})")
    _, public = Session().call("GET", "/public/schedule")
    windows = [x for x in public if x["kind"]["kind"] == "window"]
    check(windows and all(full(UNC) not in x["kind"]["models"] and full(UNC) not in x["subject"] for x in windows),
          "öffentlich ohne das uncensored Modell")
    if st in (200, 201):
        admin.call("DELETE", f"/schedule/{e['entry']['id'] if 'entry' in e else e['id']}")

    print()
    if failures:
        print(f"{len(failures)} FEHLER:")
        for f in failures:
            print("  -", f)
        sys.exit(1)
    print("Alle Prüfungen bestanden.")


if __name__ == "__main__":
    main()
