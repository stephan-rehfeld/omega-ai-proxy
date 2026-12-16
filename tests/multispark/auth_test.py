"""Test der Anmeldung über die Verwaltungs-API mit einem eigenen Proxy auf :8020.

Teil 1 ohne Passwort-Anmeldung (methods = passkey, totp) und mit Bestätigung per Mail: Registrierung
mit Link, Pflicht zum Einrichten (App oder Passkey und Wiederherstellungscodes), Passkeys mit dem
Software-Authenticator aus passkey.py, Anmeldung mit App, Wiederherstellungscode und Passkey,
Entfernen, Zurücksetzen durch Administratoren, Sprache, Darstellung, Passwort, Sperre nach
Fehlversuchen.

Teil 2 mit Passwort-Anmeldung und Registrierung ohne Mail: Konto gleich nutzbar, Passwort ändern,
Anmeldung mit App ohne Passwort (auth.totp_password = false), nicht angebotene Verfahren.

Mails gehen an tools/fake_smtp.py. Die Engines kommen aus start.sh.
"""

import base64
import email
import hashlib
import hmac
import json
import os
import re
import shutil
import signal
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import BIN_DIR, check, failures  # noqa: E402
from passkey import SoftPasskey  # noqa: E402

BIN = f"{BIN_DIR}/omega-proxy"
D = "run/auth"
URL = "http://localhost:8020"
API = URL + "/omega/api"
SMTP = 12526
TOOLS = os.path.abspath("../../tools")


def config(methods, verify, extra=""):
    return f"""listen = "127.0.0.1:8020"
database = "{D}/test.db"
first_admin = "admin"

[ui]
public_url = "{URL}"

[auth]
methods = {json.dumps(methods)}
registration = "local"
verify_email = {str(verify).lower()}
min_password_length = 10
{extra}
[mail]
smtp_server = "127.0.0.1"
smtp_port = {SMTP}
encryption = "none"
from = "Omega <noreply@example.org>"
templates = "{D}/templates"

[[nodes]]
name = "spark3"
memory_total_mb = 800
ollama = {{ url = "http://127.0.0.1:11443" }}
"""


class Session:
    def __init__(self, cookie=None):
        self.cookie = cookie

    def call(self, method, path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        headers = {"Content-Type": "application/json"}
        if self.cookie:
            headers.update({"Cookie": self.cookie, "X-Omega-CSRF": "1"})
        req = urllib.request.Request(API + path, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=30) as r:
                content, status, cookie = r.read(), r.status, r.headers.get("Set-Cookie")
        except urllib.error.HTTPError as e:
            content, status, cookie = e.read(), e.code, e.headers.get("Set-Cookie")
        except urllib.error.URLError:
            return 0, None
        if cookie:
            self.cookie = cookie.split(";")[0] or None
        try:
            return status, json.loads(content) if content else None
        except json.JSONDecodeError:
            return status, content.decode(errors="replace")


def totp(secret, step=None):
    step = int(time.time()) // 30 if step is None else step
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    mac = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    off = mac[-1] & 15
    return "%06d" % ((struct.unpack(">I", mac[off:off + 4])[0] & 0x7FFFFFFF) % 1_000_000)


def mails(to):
    out = []
    for name in sorted(os.listdir(f"{D}/mails")):
        if name.endswith(".eml"):
            with open(f"{D}/mails/{name}") as f:
                m = email.message_from_string(f.read())
            if m["To"] == to:
                out.append(f"Subject: {m['Subject']}\n" + m.get_payload(decode=True).decode())
    return out


def wait_for(predicate, secs=20):
    end = time.time() + secs
    while time.time() < end:
        if predicate():
            return True
        time.sleep(0.3)
    return False


def cli(*args):
    r = subprocess.run([BIN, "-c", f"{D}/proxy.toml"] + list(args), capture_output=True, text=True)
    return r.returncode, (r.stdout + r.stderr).strip()


proxy = None


def start(text):
    global proxy
    stop()
    with open(f"{D}/proxy.toml", "w") as f:
        f.write(text)
    proxy = subprocess.Popen([BIN, "-c", f"{D}/proxy.toml", "serve"], stdout=open(f"{D}/proxy.log", "a"),
                             stderr=subprocess.STDOUT)
    assert wait_for(lambda: Session().call("GET", "/login")[0] == 200), "Proxy startet nicht"


def stop():
    global proxy
    if proxy:
        proxy.send_signal(signal.SIGTERM)
        proxy.wait(timeout=15)
        proxy = None


shutil.rmtree(D, ignore_errors=True)
os.makedirs(f"{D}/mails")
smtp = subprocess.Popen([sys.executable, "-I", f"{TOOLS}/fake_smtp.py", "--port", str(SMTP), "--dir", f"{D}/mails"],
                        stdout=subprocess.DEVNULL)
try:
    start(config(["passkey", "totp"], True))
    print("1) Registrierung mit Bestätigung per Mail")
    s = Session()
    st, v = s.call("GET", "/login")
    check(st == 200 and v["setup"] and v["verify_email"], "erst muss sich first_admin registrieren")
    st, v = s.call("POST", "/login/register", {"username": "anna", "email": "anna@example.org", "password": "lang-genug-1"})
    check(st == 403, f"vor first_admin: 403 ({v})")
    st, v = s.call("POST", "/login/register", {"username": "admin", "email": "admin@example.org", "password": "kurz"})
    check(st == 400, "zu kurzes Passwort")
    st, v = s.call("POST", "/login/register", {"username": "Admin!", "email": "admin@example.org", "password": "lang-genug-1"})
    check(st == 400, "ungültiger Name")
    st, v = s.call("POST", "/login/register", {"username": "admin", "email": "admin@example.org", "password": "lang-genug-1"})
    check(st == 200 and v == {"confirm": True}, "Registrierung wartet auf die Bestätigung")
    check(wait_for(lambda: any("#/confirm/" in m for m in mails("admin@example.org"))), "Mail mit Link")
    token = re.search(r"#/confirm/([A-Za-z0-9_-]+)", mails("admin@example.org")[-1]).group(1)
    st, _ = s.call("POST", "/login/confirm", {"token": token, "password": "falsch-falsch"})
    check(st == 401, "Bestätigung mit falschem Passwort: 401")
    st, _ = s.call("POST", "/login/confirm", {"token": "unsinn", "password": "lang-genug-1"})
    check(st == 401, "unbekannter Link: 401")
    st, v = s.call("POST", "/login/confirm", {"token": token, "password": "lang-genug-1"})
    check(st == 200 and v["enroll"] is True and s.cookie, "bestätigt; angemeldet, muss einrichten")

    print("2) Einrichten: App, Wiederherstellungscodes, Passkey")
    st, v = s.call("GET", "/keys")
    check(st == 403 and v.get("enroll"), "vor dem Einrichten nur die Einrichtung")
    check(s.call("GET", "/me")[0] == 200, "die eigenen Angaben gehen")
    st, v = s.call("POST", "/me/enroll/finish")
    check(st == 400, "fertig erst mit App oder Passkey")
    st, setup = s.call("POST", "/me/totp")
    check(st == 200 and setup["uri"].startswith("otpauth://") and "<svg" in setup["qr_svg"], "App: Schlüssel und QR-Code")
    check(s.call("POST", "/me/totp/confirm", {"code": "000000"})[0] == 400, "falscher Code")
    step = int(time.time()) // 30
    st, _ = s.call("POST", "/me/totp/confirm", {"code": totp(setup["secret"], step)})
    check(st == 204, "App bestätigt")
    st, v = s.call("POST", "/me/enroll/finish")
    check(st == 400, f"fertig erst mit Wiederherstellungscodes ({v})")
    st, codes = s.call("POST", "/me/recovery-codes")
    check(st == 200 and len(codes["codes"]) >= 8, "Wiederherstellungscodes")
    key = SoftPasskey(URL)
    st, v = s.call("POST", "/me/passkeys/start", {"name": "  "})
    check(st == 400, "Passkey ohne Namen")
    st, start_reg = s.call("POST", "/me/passkeys/start", {"name": "Laptop"})
    check(st == 200 and start_reg["options"]["publicKey"]["rp"]["id"] == "localhost", "Passkey: Optionen")
    st, v = s.call("POST", "/me/passkeys/finish", {"id": "abgelaufen", "credential": key.create(start_reg["options"])})
    check(st == 400, "unbekannter Vorgang")
    st, start_reg = s.call("POST", "/me/passkeys/start", {"name": "Laptop"})
    st, v = s.call("POST", "/me/passkeys/finish", {"id": start_reg["id"], "credential": key.create(start_reg["options"])})
    check(st == 204, f"Passkey angelegt ({v})")
    bad = SoftPasskey("http://evil.example.org")
    st, start_reg = s.call("POST", "/me/passkeys/start", {"name": "Fremd"})
    st, v = s.call("POST", "/me/passkeys/finish", {"id": start_reg["id"], "credential": bad.create(start_reg["options"])})
    check(st == 400, "Passkey von fremder Seite abgewiesen")
    st, v = s.call("POST", "/me/enroll/finish")
    check(st == 204, "Einrichtung abgeschlossen")
    st, me = s.call("GET", "/me")
    check(st == 200, "danach alles erlaubt")
    st, methods = s.call("GET", "/me/auth")
    check(methods["totp"] and [p["name"] for p in methods["passkeys"]] == ["Laptop"] and methods["recovery_codes"] >= 8,
          "eingerichtet: App, Passkey, Codes")
    check(wait_for(lambda: any("abgeschlossen" in m for m in mails("admin@example.org"))), "Mail zur Registrierung")

    print("3) Anmelden ohne Passwort-Verfahren")
    check(s.call("POST", "/logout")[0] == 204, "abgemeldet")
    a = Session()
    st, v = a.call("POST", "/login", {"username": "admin", "password": "lang-genug-1"})
    check(st == 401, "eingerichtet: das Passwort allein reicht nicht")
    st, v = a.call("POST", "/login/totp", {"username": "admin", "password": "lang-genug-1", "code": "123456"})
    check(st == 401, "falscher Code")
    # Der Proxy nimmt Codes bis einen Schritt in die Zukunft, jeden nur einmal, und verbraucht ihn
    # vor dem Passwort: für zwei weitere Codes muss der nächste Schritt begonnen haben
    while int(time.time()) // 30 < step + 1:
        time.sleep(1)
    st, v = a.call("POST", "/login/totp", {"username": "admin", "password": "falsch", "code": totp(setup["secret"], step + 1)})
    check(st == 401, "richtiger Code, falsches Passwort")
    code = totp(setup["secret"], step + 2)
    st, v = a.call("POST", "/login/totp", {"username": "admin", "password": "lang-genug-1", "code": code})
    check(st == 200 and a.cookie, f"App und Passwort ({v})")
    st, v = Session().call("POST", "/login/totp", {"username": "admin", "password": "lang-genug-1", "code": code})
    check(st == 401, "derselbe Code nur einmal")
    r = Session()
    st, _ = r.call("POST", "/login/recovery", {"username": "admin", "code": "AAAA-BBBB"})
    check(st == 401, "falscher Wiederherstellungscode")
    st, _ = r.call("POST", "/login/recovery", {"username": "admin", "code": codes["codes"][0]})
    check(st == 200, "mit Wiederherstellungscode")
    st, _ = Session().call("POST", "/login/recovery", {"username": "admin", "code": codes["codes"][0]})
    check(st == 401, "jeder Code nur einmal")
    p = Session()
    st, _ = p.call("POST", "/login/passkey/start", {"username": "niemand"})
    check(st == 401, "ohne Passkey: 401")
    st, opts = p.call("POST", "/login/passkey/start", {"username": "admin"})
    check(st == 200 and opts["options"]["publicKey"]["allowCredentials"], "Passkey-Anmeldung: Optionen")
    st, _ = p.call("POST", "/login/passkey/finish", {"id": opts["id"], "credential": key.get(opts["options"], tamper=True)})
    check(st == 401, "verfälschte Antwort: 401")
    st, _ = p.call("POST", "/login/passkey/finish", {"id": opts["id"], "credential": key.get(opts["options"])})
    check(st == 401, "jede Challenge nur einmal")
    st, opts = p.call("POST", "/login/passkey/start", {"username": "admin"})
    st, v = p.call("POST", "/login/passkey/finish", {"id": opts["id"], "credential": key.get(opts["options"])})
    check(st == 200 and v["enroll"] is False and p.cookie, "mit Passkey angemeldet")
    st, methods = p.call("GET", "/me/auth")
    check(methods["passkeys"][0]["last_used_at"], "zuletzt benutzt vermerkt")
    st, v = p.call("POST", "/login/magic", {"username": "admin"})
    check(st == 403, "Anmeldelink nicht angeboten")

    print("4) Eigene Einstellungen")
    check(p.call("PUT", "/me/theme", {"theme": "light"})[0] == 204, "helle Darstellung")
    check(p.call("PUT", "/me/theme", {"theme": "dark"})[0] == 204, "dunkle Darstellung")
    check(p.call("PUT", "/me/theme", {"theme": "lila"})[0] == 400, "unbekannte Darstellung")
    st, v = p.call("PUT", "/me/language", {"language": "en"})
    check(st == 200 and v["language"] == "en" and v["language_setting"] == "en", "Sprache Englisch")
    st, v = p.call("PUT", "/me/language", {"language": None})
    check(st == 200 and v["language_setting"] is None, "Sprache der Installation")
    check(p.call("PUT", "/me/language", {"language": "xx"})[0] == 400, "unbekannte Sprache")
    st, v = p.call("POST", "/me/password", {"password": "neues-passwort-1", "current": "falsch-falsch"})
    check(st >= 400, "Passwort ändern mit falschem bisherigen")
    st, v = p.call("POST", "/me/password", {"password": "kurz", "current": "lang-genug-1"})
    check(st == 400, "neues Passwort zu kurz")
    st, v = p.call("POST", "/me/password", {"password": "neues-passwort-1", "current": "lang-genug-1"})
    check(st == 204 and a.call("GET", "/me")[0] == 401, "Passwort geändert, andere Sitzungen beendet")
    st, report = p.call("GET", "/me/gdpr/report")
    check(st == 200, "eigene Datenauskunft")

    print("5) Weitere Personen, Entfernen und Zurücksetzen")
    b = Session()
    st, v = b.call("POST", "/login/register", {"username": "bert", "email": "bert@example.org", "password": "bert-passwort"})
    check(st == 200 and v == {"confirm": True}, "bert registriert sich")
    wait_for(lambda: any("#/confirm/" in m for m in mails("bert@example.org")))
    token = re.search(r"#/confirm/([A-Za-z0-9_-]+)", mails("bert@example.org")[-1]).group(1)
    st, v = b.call("POST", "/login/confirm", {"token": token, "password": "bert-passwort"})
    bkey = SoftPasskey(URL)
    st, reg = b.call("POST", "/me/passkeys/start", {"name": "Handy"})
    b.call("POST", "/me/passkeys/finish", {"id": reg["id"], "credential": bkey.create(reg["options"])})
    b.call("POST", "/me/recovery-codes")
    check(b.call("POST", "/me/enroll/finish")[0] == 204, "bert mit Passkey eingerichtet")
    st, v = b.call("POST", "/me/passkeys/finish", {"id": reg["id"], "credential": bkey.create(reg["options"])})
    check(st == 400, "derselbe Vorgang nur einmal")
    st, v = b.call("POST", "/me/confirm/passkey")
    check(st == 200 and v["options"], "Bestätigung mit Passkey: Optionen")
    st, methods = b.call("GET", "/me/auth")
    pid = methods["passkeys"][0]["id"]
    check(b.call("DELETE", "/me/passkeys/99999")[0] == 404, "fremder oder unbekannter Passkey: 404")
    check(p.call("DELETE", f"/me/passkeys/{pid}")[0] == 404, "Passkey einer anderen Person: 404")
    check(b.call("DELETE", f"/me/passkeys/{pid}")[0] == 204, "eigenen Passkey entfernt")
    st, v = b.call("POST", "/me/confirm/passkey")
    check(st == 400, "ohne Passkey keine Bestätigung damit")
    check(b.call("DELETE", "/me/totp")[0] == 204, "App entfernen, auch wenn keine eingerichtet ist")
    check(b.call("DELETE", "/users/admin/auth")[0] == 403, "nur Administratoren setzen zurück")
    check(p.call("DELETE", "/users/niemand/auth")[0] == 404, "unbekanntes Konto")
    check(p.call("DELETE", "/users/bert/auth")[0] == 204, "Administrator setzt bert zurück")
    check(wait_for(lambda: len(mails("bert@example.org")) >= 3), "bert bekommt Hinweise per Mail")
    st, v = Session().call("POST", "/login/passkey/start", {"username": "bert"})
    check(st == 401, "nach dem Zurücksetzen kein Passkey mehr")

    print("6) Sperre nach Fehlversuchen")
    t = Session()
    statuses = [t.call("POST", "/login/totp", {"username": "admin", "password": "x", "code": "000000"})[0]
                for _ in range(7)]
    check(statuses[-1] == 429, f"zu viele Versuche für ein Konto: 429 ({statuses})")
    # Über viele Konten verteilt sperrt die Adresse (25 Fehlversuche)
    statuses = [t.call("POST", "/login/recovery", {"username": f"name{i}", "code": "x"})[0] for i in range(30)]
    check(statuses[-1] == 429, "zu viele Versuche von einer Adresse: 429")
    st, v = t.call("POST", "/login/register", {"username": "carla", "email": "carla@example.org", "password": "carla-passwort"})
    check(st == 429, "auch die Registrierung von derselben Adresse")

    print("7) Mit Passwort-Anmeldung, ohne Bestätigung per Mail, App ohne Passwort")
    start(config(["passkey", "totp", "password"], False, "totp_password = false\n"))
    c = Session()
    st, v = c.call("POST", "/login/register", {"username": "dora", "email": "dora@example.org", "password": "dora-passwort"})
    check(st == 200 and v["enroll"] is False and c.cookie, "dora gleich angemeldet")
    check(c.call("GET", "/me")[0] == 200, "ohne Einrichten nutzbar")
    st, v = Session().call("POST", "/login/confirm", {"token": "x", "password": "y"})
    check(st == 401, "Bestätigungslink ohne Registrierung: 401")
    st, setup = c.call("POST", "/me/totp")
    step = int(time.time()) // 30
    c.call("POST", "/me/totp/confirm", {"code": totp(setup["secret"], step)})
    st, v = Session().call("POST", "/login/totp", {"username": "dora", "code": totp(setup["secret"], step + 1)})
    check(st == 200, "App ohne Passwort (totp_password = false)")
    st, v = Session().call("POST", "/login/totp", {"username": "dora", "code": "000000"})
    check(st == 401 and "Passwort" not in json.dumps(v, ensure_ascii=False), "Meldung ohne Passwort")
    st, v = Session().call("POST", "/login", {"username": "dora", "password": "dora-passwort"})
    check(st == 200, "mit Passwort trotz App")
    check(c.call("DELETE", "/me/totp")[0] == 204, "App entfernt")
    code, out = cli("--as", "admin", "user", "list")
    check("dora" in out, "Konto auf der Kommandozeile sichtbar")
    start(config(["passkey", "totp"], False).replace('registration = "local"', 'registration = "none"'))
    st, v = Session().call("POST", "/login/register", {"username": "emil", "email": "emil@example.org", "password": "emil-passwort"})
    check(st == 403, "ohne Registrierung: 403")
    st, v = Session().call("POST", "/login/confirm", {"token": "x", "password": "y"})
    check(st in (401, 403), "Bestätigung ohne Registrierung")
    start(config(["passkey", "password"], False))
    check(Session().call("POST", "/login/totp", {"username": "dora", "code": "1"})[0] == 403, "App nicht angeboten")
    start(config(["totp", "password"], False))
    check(Session().call("POST", "/login/passkey/start", {"username": "dora"})[0] == 403, "Passkey nicht angeboten")
    check(Session().call("POST", "/login/passkey/finish", {"id": "x", "credential": {}})[0] in (403, 422),
          "Passkey-Anmeldung nicht angeboten")
    c = Session()
    c.call("POST", "/login", {"username": "dora", "password": "dora-passwort"})
    check(c.call("POST", "/me/passkeys/start", {"name": "x"})[0] == 403, "Passkey einrichten nicht angeboten")
    start(config(["password"], False))
    check(Session().call("POST", "/login/recovery", {"username": "dora", "code": "x"})[0] == 403,
          "Wiederherstellungscodes nur mit zweitem Faktor")
    c = Session()
    c.call("POST", "/login", {"username": "dora", "password": "dora-passwort"})
    check(c.call("POST", "/me/totp")[0] == 403, "App einrichten nicht angeboten")
finally:
    stop()
    smtp.terminate()

print(f"\nERGEBNIS: {'alles bestanden' if not failures else f'{len(failures)} Fehler: {failures}'}")
sys.exit(1 if failures else 0)
