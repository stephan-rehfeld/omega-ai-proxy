"""Test von Verzeichnis (LDAP) und Mailversand mit den Attrappen tools/fake_ldap.py und
tools/fake_smtp.py: Anmeldung und Registrierung über das Verzeichnis (StartTLS), Suche nach
Personen, Anmeldelink per Mail, Fehler des Verzeichnisses, Wiederholung beim Mailversand,
LDAPS und unverschlüsseltes LDAP auf der Kommandozeile und der Abgleich nach dem Start.

Startet einen eigenen Proxy auf :8010 mit eigener Datenbank; die Engines kommen aus start.sh.
Dauert gut eine Minute, weil die erste Runde des Abgleichs 60 s nach dem Start läuft.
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

BIN = f"{BIN_DIR}/omega-proxy"
D = "run/dir"
CONFIG = f"{D}/proxy.toml"
URL = "http://127.0.0.1:8010"
API = URL + "/omega/api"
LDAP_PORT, LDAPS_PORT, SMTP_PORT = 13389, 16636, 12525
TOOLS = os.path.abspath("../../tools")

shutil.rmtree(D, ignore_errors=True)
os.makedirs(f"{D}/mails")
subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                "-subj", "/CN=127.0.0.1", "-keyout", f"{D}/key.pem", "-out", f"{D}/cert.pem"],
               check=True, capture_output=True)

def person(uid, given, sn, password, mail=True):
    p = {"uid": uid, "givenName": given, "sn": sn, "displayName": f"{given} {sn}", "password": password}
    if mail:
        p["mail"] = f"{uid}@example.org"
    return p


PEOPLE = [
    person("anna", "Anna", "Muster", "anna-pw"),
    person("bert", "Bert", "Beispiel", "bert-pw"),
    person("carla", "Carla", "Probe", "carla-pw"),
    person("dora", "Dora", "Test", "dora-pw"),
    # zweimal derselbe Name: kein eindeutiger Eintrag
    person("doppelt", "Doppelt", "Eins", "x", mail=False),
    person("doppelt", "Doppelt", "Zwei", "y", mail=False),
]


def directory(people=PEOPLE, fail=None):
    data = {"service": {"dn": "cn=svc,dc=test", "password": "svc-pw"}, "people": people}
    if fail:
        data["fail"] = fail
    with open(f"{D}/ldap.json", "w") as f:
        json.dump(data, f)


def config(encryption="starttls", port=LDAP_PORT, bind_password="svc-pw"):
    return f"""listen = "127.0.0.1:8010"
database = "{D}/test.db"
first_admin = "admin"

[auth]
methods = ["passkey", "totp", "magic_link", "password"]
registration = "ldap"

[ldap]
server = "127.0.0.1"
port = {port}
encryption = "{encryption}"
base_dn = "dc=test"
bind_dn = "cn=svc,dc=test"
bind_password = "{bind_password}"
tls_verify = false
timeout_secs = 3

[mail]
smtp_server = "127.0.0.1"
smtp_port = {SMTP_PORT}
encryption = "none"
from = "Omega <noreply@example.org>"
templates = "{D}/templates"

[[nodes]]
name = "spark3"
memory_total_mb = 800
ollama = {{ url = "http://127.0.0.1:11443" }}
"""


def write(path, text):
    with open(path, "w") as f:
        f.write(text)


def cli(*args, user="admin", conf=CONFIG, stdin=None):
    cmd = [BIN, "-c", conf] + (["--as", user] if user else []) + list(args)
    r = subprocess.run(cmd, capture_output=True, text=True, input=stdin)
    return r.returncode, (r.stdout + r.stderr).strip()


LAST_COOKIE = {}


def call(method, path, token=None, body=None):
    """token: Sitzung von der Kommandozeile (Bearer) oder Cookie aus einer Anmeldung (name=wert)"""
    data = json.dumps(body).encode() if body is not None else None
    headers = {"Content-Type": "application/json"}
    if token and "=" in token:
        headers.update({"Cookie": token, "X-Omega-CSRF": "1"})
    elif token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(API + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            content, status, hdrs = r.read(), r.status, r.headers
    except urllib.error.HTTPError as e:
        content, status, hdrs = e.read(), e.code, e.headers
    except urllib.error.URLError:
        return 0, None
    LAST_COOKIE["value"] = (hdrs.get("Set-Cookie") or "").split(";")[0] or None
    try:
        return status, json.loads(content) if content else None
    except json.JSONDecodeError:
        return status, content.decode(errors="replace")


def login(username, password):
    """(Status, Antwort, Cookie der Sitzung)"""
    st, v = call("POST", "/login", body={"username": username, "password": password})
    return st, v, LAST_COOKIE["value"]


def mails():
    """Text der angekommenen Mails, dekodiert, mit Empfänger in der ersten Zeile"""
    out = []
    for name in sorted(os.listdir(f"{D}/mails")):
        if name.endswith(".eml"):
            with open(f"{D}/mails/{name}") as f:
                m = email.message_from_string(f.read())
            out.append(f"To: {m['To']}\nSubject: {m['Subject']}\n" + m.get_payload(decode=True).decode())
    return out


def totp(secret, step):
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    mac = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    off = mac[-1] & 15
    return "%06d" % ((struct.unpack(">I", mac[off:off + 4])[0] & 0x7FFFFFFF) % 1_000_000)


def wait_for(predicate, secs=20):
    end = time.time() + secs
    while time.time() < end:
        if predicate():
            return True
        time.sleep(0.3)
    return False


directory()
write(CONFIG, config())
procs = [
    subprocess.Popen([sys.executable, "-I", f"{TOOLS}/fake_ldap.py", "--port", str(LDAP_PORT),
                      "--tls-port", str(LDAPS_PORT), "--data", f"{D}/ldap.json",
                      "--cert", f"{D}/cert.pem", "--key", f"{D}/key.pem"], stdout=subprocess.DEVNULL),
    subprocess.Popen([sys.executable, "-I", f"{TOOLS}/fake_smtp.py", "--port", str(SMTP_PORT),
                      "--dir", f"{D}/mails"], stdout=subprocess.DEVNULL),
]
proxy = None
try:
    time.sleep(1)
    print("1) Verzeichnis auf der Kommandozeile (StartTLS)")
    code, out = cli("ldap", "find", "anna")
    check(code == 0 and "anna  Anna Muster  anna@example.org  (uid=anna,ou=people,dc=test)" in out
          and "starttls" in out, f"ldap find anna ({out.splitlines()[-1]})")
    code, out = cli("ldap", "find", "doppelt")
    check(code == 0 and "kein eindeutiger Eintrag" in out, "doppelt: kein eindeutiger Eintrag")
    code, out = cli("ldap", "find", "niemand")
    check(code == 0 and "kein eindeutiger Eintrag" in out, "unbekannt: kein eindeutiger Eintrag")
    code, out = cli("ldap", "search", "an", "mu")
    check(code == 0 and "anna" in out and "1 Treffer" in out, "ldap search: jedes Wort am Anfang eines Attributs")
    code, out = cli("ldap", "search", "d")
    check(code == 0 and "3 Treffer" in out and out.index("Doppelt Eins") < out.index("Doppelt Zwei") < out.index("Dora Test"),
          f"ldap search: nach Namen sortiert ({out})")
    write(f"{D}/limit.toml", config().replace("timeout_secs = 3", "timeout_secs = 3\nsearch_limit = 2"))
    code, out = cli("ldap", "search", "d", conf=f"{D}/limit.toml")
    check(code == 0 and "2 Treffer" in out, "mehr Treffer als search_limit: die ersten, ohne Fehler")
    code, out = cli("ldap", "search", " ")
    check(code == 0 and "0 Treffer" in out, "leere Suche: nichts")
    code, out = cli("ldap", "login", "anna", stdin="anna-pw\n")
    check(code == 0 and "Anmeldung erfolgreich" in out, "ldap login mit richtigem Passwort")
    code, out = cli("ldap", "login", "anna", stdin="falsch\n")
    check(code == 0 and "abgewiesen" in out, "ldap login mit falschem Passwort")
    code, out = cli("ldap", "login", "anna", stdin="\n")
    check(code == 0 and "abgewiesen" in out, "leeres Passwort wird nie zur anonymen Anmeldung")
    code, out = cli("ldap", "find", "anna", user="anna")
    check(code != 0, "nur Administratoren")
    write(f"{D}/noldap.toml", config().split("[ldap]")[0].replace('"magic_link", ', "").replace('"ldap"', '"local"') + "[[nodes]]\nname = \"spark3\"\nmemory_total_mb = 800\n"
          "ollama = { url = \"http://127.0.0.1:11443\" }\n")
    code, out = cli("ldap", "find", "anna", conf=f"{D}/noldap.toml")
    check(code != 0 and "[ldap]" in out, f"ohne [ldap]: {out.splitlines()[-1]}")

    print("2) LDAPS, unverschlüsselt und Fehler des Servers")
    write(f"{D}/ldaps.toml", config("ldaps", LDAPS_PORT))
    code, out = cli("ldap", "find", "bert", conf=f"{D}/ldaps.toml")
    check(code == 0 and "ldaps://127.0.0.1" in out and "Bert Beispiel" in out, "LDAPS")
    write(f"{D}/plain.toml", config("none"))
    code, out = cli("ldap", "find", "bert", conf=f"{D}/plain.toml")
    check(code == 0 and "Bert Beispiel" in out and "Klartext" in out, "unverschlüsselt, mit Warnung")
    write(f"{D}/badbind.toml", config(bind_password="falsch"))
    code, out = cli("ldap", "find", "bert", conf=f"{D}/badbind.toml")
    check(code != 0 and "Dienstkonto" in out, "falsches Passwort des Dienstkontos")
    write(f"{D}/down.toml", config(port=1))
    code, out = cli("ldap", "search", "bert", conf=f"{D}/down.toml")
    check(code != 0 and "Verbindung" in out, "Server nicht erreichbar")
    directory(fail="search")
    code, out = cli("ldap", "find", "bert")
    check(code != 0 and "Suche nach" in out, "Suche schlägt fehl")
    code, out = cli("ldap", "search", "bert")
    check(code != 0, "Personensuche schlägt fehl")
    directory(fail="bind")
    code, out = cli("ldap", "find", "bert", conf=f"{D}/plain.toml")
    check(code != 0, "Bind des Dienstkontos schlägt fehl")
    # Anmeldung mit einem Fehler beim Bind der Person: anonym suchen, dann scheitert der Bind
    write(f"{D}/anon.toml", config("none").replace('bind_dn = "cn=svc,dc=test"\nbind_password = "svc-pw"\n', ""))
    code, out = cli("ldap", "login", "anna", conf=f"{D}/anon.toml", stdin="anna-pw\n")
    check(code != 0 and "LDAP-Server" in out, f"Bind der Person schlägt fehl ({out.splitlines()[-1][:80]})")
    directory()
    code, out = cli("ldap", "login", "anna", conf=f"{D}/anon.toml", stdin="anna-pw\n")
    check(code == 0 and "erfolgreich" in out, "anonyme Suche, dann Bind der Person")

    print("3) Anmeldung am Proxy über das Verzeichnis")
    log = open(f"{D}/proxy.log", "w")
    started = time.time()
    # Mit Debug-Log, damit auch diese Zeilen einmal laufen
    proxy = subprocess.Popen([BIN, "-c", CONFIG, "serve"], stdout=log, stderr=subprocess.STDOUT,
                             env={**os.environ, "RUST_LOG": "omega_proxy=debug"})
    check(wait_for(lambda: call("GET", "/login")[0] == 200), "Proxy läuft")
    check(sorted(os.listdir(f"{D}/templates")) == ["de", "en"], "Vorlagen der Mails angelegt")
    st, v, ANNA = login("anna", "anna-pw")
    check(st == 200 and ANNA, f"anna meldet sich mit dem Passwort aus dem Verzeichnis an ({st})")
    st, me = call("GET", "/me", ANNA)
    check(st == 200 and me["user"]["email"] == "anna@example.org", "Konto mit Adresse aus dem Verzeichnis angelegt")
    check(login("anna", "falsch")[0] == 401, "falsches Passwort: 401")
    check(login("niemand", "x")[0] == 401, "nicht im Verzeichnis: 401")
    st, v, BERT = login("bert", "bert-pw")
    check(st == 200, "bert meldet sich an")
    login("carla", "carla-pw")
    directory(fail="search")
    st, v, _ = login("dora", "dora-pw")
    check(st == 503 and "Verzeichnis" in json.dumps(v, ensure_ascii=False), f"Verzeichnis gestört: 503 ({v})")
    directory()

    print("4) Suche nach Personen in der Oberfläche")
    code, out = cli("session", "create", user="admin")
    ADMIN = out.split()[-1]
    st, v = call("GET", "/directory?q=be", ADMIN)
    check(st == 200 and [p["username"] for p in v] == ["bert"], f"Suche nach be ({v})")
    st, v = call("GET", "/directory?q=b", ADMIN)
    check(st == 200 and v == [], "unter zwei Zeichen: keine Suche")
    check(call("GET", "/directory?q=be", ANNA)[0] == 403, "User dürfen nicht suchen")
    directory(fail="search")
    check(call("GET", "/directory?q=be", ADMIN)[0] >= 500, "Verzeichnis gestört")
    directory()

    print("4b) Konten, Gruppen und Kontingente mit dem Verzeichnis")
    st, v = call("POST", "/users", ADMIN, {"username": "DORA", "role": "user"})
    check(st == 201 and v["username"] == "dora" and v["email"] == "dora@example.org",
          f"Konto in der Schreibweise und mit Adresse aus dem Verzeichnis ({v})")
    st, v = call("POST", "/users", ADMIN, {"username": "niemand", "role": "user"})
    check(st == 400 and "niemand" in json.dumps(v), "nicht im Verzeichnis: kein Konto")
    check(call("POST", "/groups", ADMIN, {"name": "kurs"})[0] == 201, "Gruppe angelegt")
    st, v = call("POST", "/groups/kurs/members", ADMIN, {"usernames": ["carla", "niemand", "keiner"]})
    check(st == 400 and "niemand, keiner" in json.dumps(v), f"Unbekannte abgewiesen ({v})")
    st, v = call("POST", "/groups/kurs/members", ADMIN, {"usernames": ["Carla", " ", "dora"]})
    check(st == 200 and sorted(x["username"].lower() for x in v) == ["carla", "dora"], f"Mitglieder aus dem Verzeichnis ({v})")
    _, out = cli("group", "show", "kurs")
    check("carla" in out and "Carla" not in out, "gespeichert in der Schreibweise des Kontos")
    # Ein Kontingent für eine Person ohne Konto legt das Konto an
    st, v = call("POST", "/quotas", ADMIN, {"name": "privat", "user": "doppelt"})
    check(st == 400, "kein eindeutiger Eintrag: kein Kontingent")
    directory(PEOPLE + [person("emil", "Emil", "Neu", "emil-pw")])
    st, v = call("POST", "/quotas", ADMIN, {"name": "privat", "user": "emil"})
    check(st == 201 and "emil" in json.dumps(v), f"Kontingent für emil, Konto angelegt ({st})")
    _, out = cli("user", "list")
    check(" emil " in out, "emil hat jetzt ein Konto")
    directory()

    print("4c) Authenticator-App mit dem Passwort aus dem Verzeichnis")
    st, setup = call("POST", "/me/totp", ANNA)
    step = int(time.time()) // 30
    check(call("POST", "/me/totp/confirm", ANNA, {"code": totp(setup["secret"], step)})[0] == 204, "anna richtet die App ein")
    st, v = call("POST", "/login/totp", None, {"username": "anna", "password": "anna-pw", "code": totp(setup["secret"], step + 1)})
    check(st == 200, f"App und Passwort aus dem Verzeichnis ({v})")
    while int(time.time()) // 30 < step + 1:
        time.sleep(1)
    directory(fail="bind")
    st, v = call("POST", "/login/totp", None, {"username": "anna", "password": "anna-pw", "code": totp(setup["secret"], step + 2)})
    check(st == 503, f"Verzeichnis gestört: 503 ({st})")
    directory()

    print("5) Anmeldelink per Mail")
    st, _ = call("POST", "/login/magic", body={"username": "anna"})
    check(st == 204, "Link angefordert")
    check(wait_for(lambda: any("anna@example.org" in m and "#/magic/" in m for m in mails())),
          "Mail mit Link an anna zugestellt")
    body = [m for m in mails() if "anna@example.org" in m and "#/magic/" in m][-1]
    token = re.search(r"#/magic/([A-Za-z0-9_-]+)", body)
    check(token is not None, "Mail enthält den Link")
    st, v = call("POST", "/login/magic/finish", body={"token": token.group(1)})
    check(st == 200 and LAST_COOKIE["value"], f"mit dem Link angemeldet ({st})")
    check(call("POST", "/login/magic/finish", body={"token": token.group(1)})[0] == 401, "Link nur einmal")
    st, out = cli("outbox", "list")
    check(st == 0 and "anna@example.org" not in out, "versandte Mails sind nicht mehr im Postausgang")

    print("6) Mailversand schlägt fehl und wird wiederholt")
    write(f"{D}/mails/fail", "")
    count = len(mails())
    call("POST", "/login/magic", body={"username": "bert"})

    def failed():
        _, out = cli("outbox", "list")
        return "451" in out
    check(wait_for(failed), "Fehler des Servers steht im Postausgang")
    check(len(mails()) == count, "keine Mail angekommen")
    # Eine Mail ohne Anmeldelink zeigt der Postausgang mit Text
    call("POST", "/groups/kurs/members", ADMIN, {"usernames": ["anna"]})
    check(wait_for(lambda: "kurs" in cli("outbox", "list")[1] and "Hallo anna" in cli("outbox", "list")[1]),
          "Postausgang zeigt den Text einer Mail ohne Link")
    code, out = cli("mail", "test", "test@example.org")
    check(code != 0 and "451" in out, f"mail test: Fehler des Servers ({out.splitlines()[-1]})")
    os.remove(f"{D}/mails/fail")
    code, out = cli("mail", "test", "test@example.org")
    check(code == 0 and wait_for(lambda: any("Testmail" in m for m in mails())), "mail test: verschickt")
    code, out = cli("mail", "templates")
    check(code == 0 and "templates" in out, f"mail templates zeigt das Verzeichnis ({out.splitlines()[-1]})")

    print("7) Abgleich mit dem Verzeichnis nach dem Start")
    directory([p for p in PEOPLE if p["uid"] != "bert"])
    time.sleep(max(0, started + 66 - time.time()))

    def bert_inactive():
        _, out = cli("user", "list")
        line = [x for x in out.splitlines() if x.split()[1:2] == ["bert"]]
        return bool(line) and "deaktiviert" in line[0]
    check(wait_for(bert_inactive, 15), "bert fehlt im Verzeichnis und ist deaktiviert")
    check(call("GET", "/me", BERT)[0] == 401, "Sitzung von bert gilt nicht mehr")
    check(call("GET", "/me", ANNA)[0] == 200, "anna bleibt")
    with open(f"{D}/proxy.log") as f:
        log_text = f.read()
    check("LDAP-Abgleich: 1 Konten deaktiviert" in log_text, "Abgleich im Log")

    print("8) Abgleich von Hand")
    directory()
    code, out = cli("ldap", "reconcile")
    check(code == 0 and "0 Konten deaktiviert, 1 wieder aktiviert" in out, f"bert ist zurück ({out.splitlines()[-1]})")
    check(not bert_inactive(), "bert wieder aktiv")
    code, out = cli("ldap", "reconcile")
    check(code == 0 and "0 Konten deaktiviert, 0 wieder aktiviert" in out, "alle im Verzeichnis")
    # anna, bert und carla fehlen auf einmal: eher ein Fehler im Verzeichnis als ein Massenabgang
    directory([p for p in PEOPLE if p["uid"] not in ("anna", "bert", "carla")])
    code, out = cli("ldap", "reconcile")
    check(code != 0 and re.search(r"3 von [345] Konten nicht im Verzeichnis", out) and not bert_inactive(),
          "unplausible Antwort: nichts deaktiviert")
    directory(fail="search")
    code, out = cli("ldap", "reconcile")
    check(code != 0 and not bert_inactive(), "Verzeichnis gestört: nichts geändert")
    directory()
finally:
    if proxy:
        proxy.send_signal(signal.SIGTERM)
        proxy.wait(timeout=15)
    for p in procs:
        p.terminate()

print(f"\nERGEBNIS: {'alles bestanden' if not failures else f'{len(failures)} Fehler: {failures}'}")
sys.exit(1 if failures else 0)
