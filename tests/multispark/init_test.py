"""Test der Einrichtung mit `omega-proxy init` und `omega-agent init`.

Ohne Terminal mit --set und --yes für jeden Einsatz (Heimnetz, HTTPS mit Mail, LDAP, Team) und
interaktiv über ein Pseudo-Terminal mit Fehleingaben, verdeckten Passwörtern, Testmail und
Verbindungstest zum Verzeichnis. Engines und Agenten sind kleine Attrappen auf eigenen Ports
(OMEGA_TEST_*), mehrere Grafikkarten kommen von einem falschen nvidia-smi. Geprüft wird jeweils,
dass die erzeugte Konfiguration vom Proxy bzw. Agenten geladen wird.

Braucht weder start.sh noch die Engines; läuft in run/init.
"""

import json
import os
import pty
import re
import select
import shutil
import socket
import stat
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

BIN_DIR = os.environ.get("OMEGA_BIN_DIR", "../../target/debug")
failures = []


def check(ok, text):
    print(f"   {'OK ' if ok else 'FEHLER'} {text}")
    if not ok:
        failures.append(text)


PROXY = os.path.abspath(f"{BIN_DIR}/omega-proxy")
AGENT = os.path.abspath(f"{BIN_DIR}/omega-agent")
D = os.path.abspath("run/init")
TOOLS = os.path.abspath("../../tools")
OLLAMA, LLAMA, AGENT_PORT, REMOTE, SMTP, LDAP = 19434, 19081, 19100, 19200, 19025, 19389
HOST = socket.gethostname().split(".")[0].lower()

shutil.rmtree(D, ignore_errors=True)
os.makedirs(f"{D}/bin")


# ---------- Attrappen ----------

class Fake(BaseHTTPRequestHandler):
    """Antwortet je nach Port wie Ollama, llama-server oder ein Agent mit zwei Karten"""

    def log_message(self, *args):
        pass

    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        port = self.server.server_address[1]
        if port == OLLAMA and self.path == "/api/tags":
            return self.reply(200, {"models": [{"name": "a"}, {"name": "b"}]})
        if port == LLAMA and self.path == "/models":
            return self.reply(200, {"data": [{"id": "x"}]})
        if port in (AGENT_PORT, REMOTE) and self.path == "/v1/memory":
            if self.headers.get("Authorization") != "Bearer geheim-token":
                return self.reply(401, {"error": "token"})
            return self.reply(200, {"total_mb": 49152, "gpus": [
                {"index": 0, "name": "Karte A", "total_mb": 24576},
                {"index": 1, "name": "Karte B", "total_mb": 24576}]})
        self.reply(404, {})


servers = {}


def serve(port):
    srv = ThreadingHTTPServer(("127.0.0.1", port), Fake)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    servers[port] = srv


def stop(port):
    servers.pop(port).shutdown()


for port in (OLLAMA, LLAMA, AGENT_PORT, REMOTE):
    serve(port)

# nvidia-smi mit zwei Karten für omega-agent init
with open(f"{D}/bin/nvidia-smi", "w") as f:
    f.write("#!/bin/sh\necho '0, Karte A, 24576, 100'\necho '1, Karte B, 24576, 200'\n")
os.chmod(f"{D}/bin/nvidia-smi", 0o755)
with open(f"{D}/agent.env", "w") as f:
    f.write('OMEGA_AGENT_TOKEN="geheim-token"\n')
with open(f"{D}/agent.toml", "w") as f:
    f.write('listen = "0.0.0.0:9100"\nlog_dir = "/var/log/omega-agent"\n')

ENV = {**os.environ, "LC_ALL": "de_DE.UTF-8",
       "OMEGA_TEST_OLLAMA_URL": f"http://127.0.0.1:{OLLAMA}",
       "OMEGA_TEST_LLAMACPP_URL": f"http://127.0.0.1:{LLAMA}",
       "OMEGA_TEST_AGENT_URL": f"http://127.0.0.1:{AGENT_PORT}",
       "OMEGA_TEST_AGENT_ENV": f"{D}/agent.env",
       "OMEGA_TEST_AGENT_TOML": f"{D}/agent.toml"}
for k in [k for k in ENV if k.startswith("OMEGA_INIT_")]:
    del ENV[k]


def run(binary, out, *sets, yes=True, env=None, cwd=D):
    args = [binary, "init"] + (["--yes"] if yes else []) + (["--output", out] if out else [])
    for s in sets:
        args += ["--set", s]
    r = subprocess.run(args, capture_output=True, text=True, env=env or ENV, cwd=cwd,
                       stdin=subprocess.DEVNULL)
    return r.returncode, r.stdout + r.stderr


def interact(binary, out, steps, env=None, extra=()):
    """Im Pseudo-Terminal: steps ist eine Liste aus (Muster, Antwort); gibt (Code, Ausgabe)"""
    master, slave = pty.openpty()
    args = [binary, "init"] + (["--output", out] if out else []) + list(extra)
    p = subprocess.Popen(args, stdin=slave, stdout=slave, stderr=slave, env=env or ENV, cwd=D,
                         close_fds=True)
    os.close(slave)
    text, pos = "", 0

    def read(wait):
        nonlocal text
        r, _, _ = select.select([master], [], [], wait)
        if not r:
            return False
        try:
            chunk = os.read(master, 65536)
        except OSError:
            return None
        if not chunk:
            return None
        text += chunk.decode(errors="replace")
        return True

    for pattern, answer in steps:
        end = time.time() + 20
        while not (m := re.search(pattern, text[pos:])):
            if time.time() > end or read(0.5) is None:
                p.kill()
                print(f"      wartet vergeblich auf {pattern!r}; zuletzt:\n{text[pos:][-600:]}")
                return -1, text
        pos += m.end()
        os.write(master, (answer + "\n").encode())
    end = time.time() + 30
    while time.time() < end and read(0.5) is not None:
        pass
    try:
        p.wait(timeout=10)
    except subprocess.TimeoutExpired:
        p.kill()
        print(f"      hängt nach den Antworten; zuletzt:\n{text[-600:]}")
        p.wait()
    os.close(master)
    return p.returncode, text


def loads(config, admin):
    """Der Proxy lädt die erzeugte Konfiguration (eigene Datenbank, eigener Befehl)"""
    r = subprocess.run([PROXY, "-c", config, "--as", admin, "outbox", "list"],
                       capture_output=True, text=True, env=ENV, cwd=os.path.dirname(config))
    return r.returncode == 0, (r.stdout + r.stderr).strip()


def mode(path):
    return stat.S_IMODE(os.stat(path).st_mode)


def read(path):
    with open(path) as f:
        return f.read()


try:
    print("1) Heimnetz ohne Terminal, alles gefunden, eine von zwei Karten")
    out = f"{D}/heim"
    code, text = run(PROXY, out, "pfade=lokal", "first_admin=anna", "karten=1", "metrics=j",
                     "llamacpp=n")
    check(code == 0, f"init läuft durch ({text.splitlines()[-1] if text else ''})")
    check(f"Ollama auf 127.0.0.1:{OLLAMA} (2 Modelle)" in text and "Karte 0: Karte A, 24576 MB" in text,
          "findet Ollama und den Agenten mit seinen Karten")
    check("Ohne HTTPS bieten Browser keine Passkeys an" in text, "Hinweis zu Passkeys ohne HTTPS")
    cfg = read(f"{out}/config.toml")
    check(f'public_url = "http://{HOST}:8000"' in cfg and 'methods = ["password", "totp"]' in cfg
          and "geheim-token" in cfg and "llamacpp" not in cfg, "config.toml mit Vorschlägen und Token")
    check(mode(f"{out}/config.toml") == 0o600 and mode(f"{out}/metrics-token") == 0o600,
          "Geheimnisse nur für den eigenen Benutzer")
    check("gpus = [1]" in read(f"{out}/agent.toml"), "agent.toml mit der gewählten Karte")
    check(f"-c {out}/config.toml serve" in text and "Startpasswort" not in text
          and "registrieren" in text, "nächste Schritte für den Betrieb aus dem Verzeichnis")
    ok, msg = loads(f"{out}/config.toml", "anna")
    check(ok, f"der Proxy lädt die Konfiguration ({msg[-80:]})")

    print("2) Dasselbe Verzeichnis noch einmal: ersetzen nur auf Nachfrage")
    code, text = run(PROXY, out, "pfade=lokal", "llamacpp=n")
    check(code != 0 and "nicht ersetzt; abgebrochen" in text, "ohne ersetzen=j: Abbruch")
    code, text = run(PROXY, out, "pfade=lokal", "llamacpp=n", "ersetzen=j", "tippfehler=1")
    check(code == 0 and "--set tippfehler was not needed" not in text
          and "tippfehler wurde nicht gebraucht" in text, "ersetzt, mit Hinweis auf unbenutzten Schlüssel")
    code, text = run(PROXY, out, "pfade=lokal", "schreiben=n")
    check(code == 0 and "Nichts geschrieben." in text, "schreiben=n: nichts geschrieben")
    # Agent mit [memory] in agent.toml: die Karte muss man selbst setzen
    with open(f"{D}/agent.toml", "a") as f:
        f.write("\n[memory]\ngpus = [0]\n")
    code, text = run(PROXY, f"{D}/heim2", "pfade=lokal", "karten=0")
    check(code == 0 and "hat schon einen Abschnitt [memory]" in text, "agent.toml mit [memory] bleibt")
    os.remove(f"{D}/agent.toml")
    code, text = run(PROXY, f"{D}/heim3", "pfade=lokal", "karten=0")
    check(code == 0 and "agent.toml nicht lesbar" in text, "ohne agent.toml: Hinweis")

    print("3) HTTPS mit Mail für das Debian-Paket, Token nicht lesbar, englische Schlüssel")
    os.chmod(f"{D}/agent.env", 0)
    out = f"{D}/https"
    code, text = run(PROXY, out, "deployment=https", "public_url=https://ai.example.org",
                     "paths=package", "smtp_server=mail.example.org", "smtp_encryption=starttls",
                     "smtp_user=ai@example.org", "smtp_password=pw", "first_admin=root-ersatz",
                     "metrics=n", "memory_mb=8000")
    os.chmod(f"{D}/agent.env", 0o600)
    check(code == 0, f"init läuft durch ({text.splitlines()[-1] if text else ''})")
    check("ist ohne Root-Rechte nicht lesbar" in text and "(Token nicht lesbar)" in text,
          "agent.env nicht lesbar: Platzhalter")
    cfg = read(f"{out}/config.toml")
    check('database = "/var/lib/omega/omega.db"' in cfg and "TOKEN-FROM-AGENT-ENV" in cfg
          and 'password_file = "/etc/omega/smtp-password"' in cfg and 'from = "Omega AI Proxy <ai@example.org>"' in cfg,
          "Pfade des Pakets, Platzhalter, Passwort in eigener Datei, Absender vorgeschlagen")
    check(read(f"{out}/smtp-password") == "pw\n", "smtp-password geschrieben")
    check("sudo install -o root -g omega -m 0640" in text and "sudo sed -i" in text
          and "HTTPS-Reverse-Proxy für ai.example.org" in text and "sudo systemctl enable --now omega-agent omega-proxy" in text,
          "nächste Schritte: install, Token einsetzen, Reverse-Proxy, Dienste")

    print("4) Verzeichnis (LDAP) und Team mit weiterem Rechner")
    out = f"{D}/ldap"
    code, text = run(PROXY, out, "einsatz=ldap", "public_url=http://localhost:8000", "pfade=lokal",
                     "ldap_server=ldap.example.org", "ldap_verschluesselung=starttls", "ldap_port=1389",
                     "base_dn=dc=example,dc=org", "bind_dn=cn=svc,dc=example,dc=org", "bind_passwort=x",
                     "mail=n", "first_admin=Anna.M")
    cfg = read(f"{out}/config.toml") if code == 0 else ""
    check(code == 0 and "port = 1389" in cfg and 'registration = "ldap"' in cfg and '"passkey"' in cfg
          and "magic_link" not in cfg and "anna.m" in cfg, f"LDAP ohne Mail, mit Port ({text.splitlines()[-1]})")
    check("mit dem Passwort aus dem Verzeichnis anmelden" in text, "nächster Schritt: anmelden")
    ok, msg = loads(f"{out}/config.toml", "anna.m")
    check(ok, f"der Proxy lädt die Konfiguration ({msg[-80:]})")
    out = f"{D}/team"
    code, text = run(PROXY, out, "einsatz=team", "public_url=https://ai.example.org", "pfade=lokal",
                     "weitere_rechner=j", "agent_url=http://127.0.0.1:%d" % REMOTE, "agent_token=geheim-token",
                     "ollama=n", "llamacpp=n", "agent=n", "speicher_mb=4000")
    cfg = read(f"{out}/config.toml") if code == 0 else ""
    check(code == 0 and "Agent antwortet: 49152 MB, 2 Karten" in text and 'name = "gpu2"' in cfg
          and 'registration = "none"' in cfg, f"Team mit zweitem Rechner ({text.splitlines()[-1]})")
    check("Startpasswort setzen: omega-proxy -c" in text, "nächster Schritt: Startpasswort")
    code, text = run(PROXY, f"{D}/team2", "einsatz=team", "public_url=https://ai.example.org", "pfade=lokal",
                     "weitere_rechner=j", "agent_url=http://127.0.0.1:%d" % REMOTE, "agent_token=falsch",
                     "speicher_mb=4000")
    check(code == 0 and "Agent antwortet mit 401" in text, "falsches Token des Agenten: Hinweis")
    code, text = run(PROXY, f"{D}/team3", "einsatz=team", "public_url=https://ai.example.org", "pfade=lokal",
                     "weitere_rechner=j", "agent_url=http://127.0.0.1:1", "agent_token=x", "speicher_mb=4000")
    check(code == 0 and "Agent nicht erreichbar" in text, "Agent nicht erreichbar: Hinweis")

    print("5) Fehler ohne Terminal")
    code, text = run(PROXY, f"{D}/f", yes=False)
    check(code != 0 and "ohne Terminal: Antwort mit --set pfade=" in text, "ohne Terminal und ohne --yes")
    code, text = run(PROXY, f"{D}/f", "einsatz=https", "pfade=lokal")
    check(code != 0 and "Angabe fehlt: --set public_url=" in text, "Pflichtangabe fehlt")
    code, text = run(PROXY, f"{D}/f", "ohne-gleich")
    check(code != 0 and "erwartet schlüssel=wert" in text, "--set ohne =")
    code, text = run(PROXY, f"{D}/f", "pfade=lokal", "public_url=ftp://x")
    check(code != 0 and "--set public_url:" in text, "ungültige Antwort")
    code, text = run(PROXY, f"{D}/f", "einsatz=https", "public_url=https://a.example.org", "pfade=lokal",
                     "smtp_server=m", "smtp_verschluesselung=tls", "smtp_benutzer=u")
    check(code != 0 and "Angabe fehlt: --set smtp_passwort=" in text, "Passwort fehlt")
    for port in (OLLAMA, LLAMA, AGENT_PORT):
        stop(port)
    code, text = run(PROXY, f"{D}/f", "pfade=lokal", "speicher_mb=1000")
    check(code != 0 and "läuft noch keine Engine" in text and "kein Rechner mit Engine" in text,
          "nichts gefunden und nichts gewählt: Abbruch")
    code, text = run(PROXY, None, "fortfahren=n")
    check(code == 0 and "ohne Root-Rechte" in text, "ohne --output und ohne Root: fortfahren=n")
    serve(AGENT_PORT)
    os.rename(f"{D}/agent.env", f"{D}/agent.env.weg")
    code, text = run(PROXY, f"{D}/f2", "pfade=lokal", "ollama=j", "speicher_mb=1000")
    check(code == 0 and "(Speicher nicht abrufbar)" in text and "fehlt; ohne Token geht es nicht" in text,
          "Agent läuft, aber ohne Token")
    os.rename(f"{D}/agent.env.weg", f"{D}/agent.env")
    for port in (OLLAMA, LLAMA):
        serve(port)

    print("6) Interaktiv: Fehleingaben, verdecktes Passwort, weiterer Rechner")
    code, text = interact(PROXY, f"{D}/pty1", [
        (r"Auswahl \[2\]: ", "x"), (r"1 bis 2 oder paket, lokal", "lokal"),
        (r"Auswahl \[1\]: ", "9"), (r"1 bis 4", "heimnetz"),
        (r"Adresse der Oberfläche im Browser \[.*\]: ", "ftp://x"), (r"http", ""),
        (r"lauscht \[0\.0\.0\.0:8000\]: ", ""),
        (r"ersten Administrators \[.*\]: ", "Kein Name!"), (r"Kleinbuchstaben", "admin"),
        (r"\(de, en\) \[de\]: ", "fr"), (r"de oder en", "de"),
        (r"/metrics einschalten\? \[j/N\]: ", "vielleicht"), (r"j oder n", "j"),
        (r"Name des Rechners \[.*\]: ", "mein rechner"), (r"Name des Rechners \[.*\]: ", "spark1"),
        (r"aufnehmen\? \[J/n\]: ", ""), (r"Adresse von Ollama \[.*\]: ", ""),
        (r"aufnehmen\? \[J/n\]: ", "n"),
        (r"nutzen \(Speicher, vLLM\)\? \[J/n\]: ", ""),
        (r"frei halten in MB .*\[2000\]: ", "abc"), (r"\[2000\]: ", "1000"),
        (r"Welche Karten zählen\?.*\[0,1\]: ", "5"), (r"Nummern aus 0, 1", "0,1"),
        (r"Weitere Rechner .*\[j/N\]: ", "j"),
        (r"Name des Rechners \[gpu2\]: ", ""),
        (r"Adresse des Agenten.*: ", f"http://127.0.0.1:{REMOTE}"),
        (r"\(wird nicht angezeigt\): ", ""), (r"\(wird nicht angezeigt\): ", "geheim-token"),
        (r"Ollama auf diesem Rechner aufnehmen\? \[J/n\]: ", "j"), (r"Adresse von Ollama \[.*\]: ", ""),
        (r"Weitere Rechner .*\[j/N\]: ", ""),
        (r"Konfiguration schreiben\? \[J/n\]: ", ""),
    ])
    check(code == 0 and "Agent antwortet: 49152 MB" in text and "darf nicht leer sein" in text
          and "geheim-token" not in text.split("Adresse des Agenten")[1].split("Agent antwortet")[0],
          "interaktiv durchgelaufen, Token nicht angezeigt")
    cfg = read(f"{D}/pty1/config.toml") if code == 0 else ""
    check('name = "spark1"' in cfg and 'name = "gpu2"' in cfg and "reserve_mb = 1000" in cfg,
          "beide Rechner in der Konfiguration")

    print("7) Interaktiv: HTTPS mit Testmail, LDAP mit Verbindungstest")
    smtp = subprocess.Popen([sys.executable, "-I", f"{TOOLS}/fake_smtp.py", "--port", str(SMTP),
                             "--dir", f"{D}/mails"], stdout=subprocess.DEVNULL)
    with open(f"{D}/ldap.json", "w") as f:
        json.dump({"people": [{"uid": "anna", "displayName": "Anna", "password": "pw"}]}, f)
    ldap = subprocess.Popen([sys.executable, "-I", f"{TOOLS}/fake_ldap.py", "--port", str(LDAP),
                             "--data", f"{D}/ldap.json"], stdout=subprocess.DEVNULL)
    time.sleep(1)
    try:
        code, text = interact(PROXY, f"{D}/pty2", [
            (r"Auswahl \[2\]: ", "2"), (r"Auswahl \[1\]: ", "2"),
            (r"Adresse der Oberfläche im Browser: ", "https://ai.example.org"),
            (r"lauscht \[127\.0\.0\.1:8000\]: ", ""), (r"Administrators \[.*\]: ", "admin"),
            (r"\[de\]: ", "en"),
            (r"SMTP-Server: ", "127.0.0.1"), (r"Auswahl \[1\]: ", "none"),
            (r"Port \(leer: Standard der Verschlüsselung\): ", "99999"), (r"Portnummer oder leer", str(SMTP)),
            (r"Absender, etwa .*: ", "kein absender"), (r"eine Adresse", "Omega <ai@example.org>"),
            (r"Testmail senden\? \[J/n\]: ", ""), (r"an: ", "test@example.org"),
            (r"/metrics einschalten\? \[j/N\]: ", ""),
            (r"Name des Rechners \[.*\]: ", ""),
            (r"Ollama auf .* aufnehmen\? \[J/n\]: ", ""), (r"Adresse von Ollama \[.*\]: ", ""),
            (r"llama-server auf .* aufnehmen\? \[J/n\]: ", "n"),
            (r"nutzen \(Speicher, vLLM\)\? \[J/n\]: ", "n"),
            (r"Speicher für Modelle in MB .*: ", "viel"), (r"Speicher für Modelle in MB .*: ", "8000"),
            (r"\[2000\]: ", ""), (r"Weitere Rechner .*\[j/N\]: ", ""),
            (r"Konfiguration schreiben\? \[J/n\]: ", "n"),
        ])
        check(code == 0 and "Testmail verschickt" in text and "Nichts geschrieben." in text,
              f"HTTPS mit Testmail ({text.strip().splitlines()[-1] if text.strip() else ''})")
        check(any("Testmail" in read(f"{D}/mails/{m}") for m in os.listdir(f"{D}/mails")),
              "Testmail angekommen")

        def ldap_steps(server, port, encryption, admin):
            return [
                (r"Auswahl \[2\]: ", "lokal"), (r"Auswahl \[1\]: ", "ldap"),
                (r"Adresse der Oberfläche im Browser: ", "http://localhost:8000"),
                (r"lauscht \[.*\]: ", ""), (r"Administrators \[.*\]: ", admin), (r"\[de\]: ", ""),
                (r"Server, etwa .*: ", server), (r"Auswahl \[1\]: ", encryption),
                (r"Port \(leer.*\): ", port), (r"Basis-DN.*: ", "dc=test"),
                (r"Suchfilter.*\[\(uid=\{username\}\)\]: ", "(uid=x)"), (r"muss \{username\} enthalten", ""),
                (r"Dienstkonto.*: ", ""),
                (r"suchen\? \[J/n\]: ", ""),
                (r"Link per Mail, Hinweise\)\? \[J/n\]: ", "j"), (r"SMTP-Server: ", "127.0.0.1"),
                (r"Auswahl \[1\]: ", "4"), (r"Port.*: ", str(SMTP)), (r"Absender.*: ", "ai@example.org"),
                (r"Testmail senden\? \[J/n\]: ", "n"),
                (r"/metrics einschalten\? \[j/N\]: ", ""), (r"Name des Rechners \[.*\]: ", ""),
                (r"Ollama auf .* aufnehmen\? \[J/n\]: ", ""), (r"Adresse von Ollama \[.*\]: ", ""),
                (r"llama-server auf .* aufnehmen\? \[J/n\]: ", "n"),
                (r"nutzen \(Speicher, vLLM\)\? \[J/n\]: ", "n"), (r"Speicher für Modelle .*: ", "8000"),
                (r"\[2000\]: ", ""), (r"Weitere Rechner .*\[j/N\]: ", ""),
                (r"Konfiguration schreiben\? \[J/n\]: ", "n"),
            ]
        code, text = interact(PROXY, f"{D}/pty3", ldap_steps("127.0.0.1", str(LDAP), "none", "anna"))
        check(code == 0 and "anna im Verzeichnis gefunden" in text, "LDAP: Person gefunden")
        code, text = interact(PROXY, f"{D}/pty3", ldap_steps("127.0.0.1", str(LDAP), "none", "berta"))
        check(code == 0 and "berta wurde nicht gefunden" in text, "LDAP: Person nicht gefunden")
        code, text = interact(PROXY, f"{D}/pty3", ldap_steps("127.0.0.1", "1", "starttls", "anna"))
        check(code == 0 and "Verzeichnis nicht erreichbar" in text, "LDAP: nicht erreichbar")
        code, text = interact(PROXY, f"{D}/pty2", [
            (r"Auswahl \[2\]: ", "2"), (r"Auswahl \[1\]: ", "https"),
            (r"Browser: ", "https://ai.example.org"), (r"lauscht.*: ", ""), (r"Administrators.*: ", ""),
            (r"\[de\]: ", ""), (r"SMTP-Server: ", "127.0.0.1"), (r"Auswahl \[1\]: ", "opportunistic"),
            (r"Port.*: ", "1"), (r"Absender.*: ", "ai@example.org"), (r"Testmail senden\? \[J/n\]: ", ""),
            (r"an: ", "x@example.org"), (r"/metrics.*: ", ""), (r"Name des Rechners.*: ", "\x04"),
        ])
        check("Testmail nicht verschickt" in text, "Testmail scheitert: Hinweis, Angaben bleiben")
        # Eingabe endet mitten in den Fragen
        code, text = interact(PROXY, f"{D}/pty4", [(r"Auswahl \[2\]: ", "\x04")])
        check(code != 0 and "Eingabe beendet" in text, "Ende der Eingabe: Abbruch")
    finally:
        smtp.terminate()
        ldap.terminate()

    print("8) Englisch")
    env = {**ENV, "LC_ALL": "en_US.UTF-8"}
    code, text = run(PROXY, f"{D}/en", "paths=local", "deployment=homelab", "llamacpp=n", env=env)
    check(code == 0 and "Omega AI Proxy – setup" in text and "Next steps:" in text, "Einrichtung auf Englisch")
    code, text = run(PROXY, f"{D}/en2", yes=False, env=env)
    check(code != 0 and "--set paths=" in text, "englische Schlüssel in Meldungen")

    print("9) omega-agent init")
    agent_env = {**ENV, "PATH": f"{D}/bin:{os.environ['PATH']}"}
    out = f"{D}/agent1"
    code, text = run(AGENT, out, "karten=1", "proxy_adresse=10.0.0.5", "name=gpu7", "adresse=gpu7.lan",
                     env=agent_env)
    check(code == 0 and "Speicher aus nvidia-smi: 49152 MB" in text and "Karte 1 (Karte B): 24576 MB" in text,
          f"Karten von nvidia-smi ({text.splitlines()[-1] if text else ''})")
    toml = read(f"{out}/agent.toml") if code == 0 else ""
    check('token = "geheim-token"' in toml and "gpus = [1]" in toml and 'listen = "0.0.0.0:9100"' in toml,
          "agent.toml mit vorhandenem Token und Karte")
    check(not os.path.exists(f"{out}/agent.env"), "ohne Paket keine agent.env")
    check('url = "http://gpu7.lan:9100"' in text and 'ollama = { url = "http://gpu7.lan:11434" }' in text
          and "sudo ufw allow from 10.0.0.5 to any port 9100" in text and "OLLAMA_HOST=0.0.0.0:11434" in text,
          "Abschnitt für den Proxy und Firewall-Regeln")
    r = subprocess.run([AGENT, "-c", f"{out}/agent.toml", "--help"], capture_output=True)
    check(r.returncode == 0, "omega-agent startet mit der Datei")
    code, text = run(AGENT, out, "karten=1", env=agent_env)
    check(code != 0 and "nicht ersetzt" in text, "vorhandene agent.toml: Abbruch")
    code, text = run(AGENT, out, "ersetzen=j", "schreiben=j", env=agent_env)
    check(code == 0 and "gpus" not in read(f"{out}/agent.toml"), "ersetzt, alle Karten")
    code, text = run(AGENT, out, "schreiben=n", env=agent_env)
    check(code == 0 and "Nichts geschrieben." in text, "schreiben=n")
    stop(OLLAMA)
    os.chmod(f"{D}/agent.env", 0)
    code, text = run(AGENT, f"{D}/agent2", "karten=0,1", "port=9300", env=agent_env)
    os.chmod(f"{D}/agent.env", 0o600)
    check(code == 0 and "Ollama läuft gerade nicht" not in text and "Platzhalter" in text
          and "…Token aus" in text and "11434" not in text.split("[[nodes]]")[1].split("Firewall")[0],
          "Token nicht lesbar, Ollama aus")
    os.rename(f"{D}/agent.env", f"{D}/agent.env.weg")
    code, text = run(AGENT, f"{D}/agent3", "karten=0", "port=x", env=agent_env)
    check(code != 0 and "Portnummer" in text, "ungültiger Port")
    code, text = run(AGENT, f"{D}/agent3", env={**agent_env, "PATH": "/usr/bin:/bin"})
    toml = read(f"{D}/agent3/agent.toml") if code == 0 else ""
    check(code == 0 and re.search(r'token = "[0-9a-f]{48}"', toml), "ohne agent.env: neues Token")
    os.rename(f"{D}/agent.env.weg", f"{D}/agent.env")
    code, text = run(AGENT, f"{D}/agent4", yes=False, env=agent_env)
    check(code != 0 and "ohne Terminal" in text, "ohne Terminal und ohne --yes")
    code, text = run(AGENT, f"{D}/agent4", "nur-name", env=agent_env)
    check(code != 0 and "erwartet schlüssel=wert" in text, "--set ohne =")
    code, text = run(AGENT, None, "fortfahren=n", env=agent_env)
    check(code == 0 and "ohne Root-Rechte" in text, "ohne Root: fortfahren=n")
    code, text = run(AGENT, f"{D}/agent5", "address=gpu 9", "cards=0", env={**agent_env, "LC_ALL": "en_US.UTF-8"})
    check(code != 0 and "--set address:" in text, "englische Schlüssel")
    # Mit installiertem Paket, aber ohne Root: agent.toml des Pakets anpassen, agent.env neu
    with open(f"{D}/paket.toml", "w") as f:
        f.write('# vom Paket\nlog_dir = "/var/log/omega-agent"\n\n[memory]\ngpus = [0]\n')
    os.rename(f"{D}/agent.env", f"{D}/agent.env.weg")
    paket = {**agent_env, "OMEGA_TEST_PACKAGE": "1", "OMEGA_TEST_AGENT_TOML": f"{D}/paket.toml"}
    code, text = run(AGENT, f"{D}/agent7", "karten=1", "port=9400", env=paket)
    os.rename(f"{D}/agent.env.weg", f"{D}/agent.env")
    toml = read(f"{D}/agent7/agent.toml") if code == 0 else ""
    check(code == 0 and toml.startswith('listen = "0.0.0.0:9400"\n# vom Paket') and "token" not in toml
          and "gpus = [0]" in toml and "hat schon einen Abschnitt [memory]" in text,
          f"Paket: listen ergänzt, [memory] bleibt ({text.splitlines()[-1] if text else ''})")
    check(re.fullmatch(r"OMEGA_AGENT_TOKEN=[0-9a-f]{48}\n", read(f"{D}/agent7/agent.env") if code == 0 else ""),
          "Paket: neues Token in agent.env")
    check("sudo install -o root -g omega-agent -m 0640" in text and "sudo systemctl enable --now omega-agent" in text,
          "Paket: Dateien an ihren Platz, Dienst starten")
    with open(f"{D}/paket.toml", "w") as f:
        f.write('listen = "127.0.0.1:9100"\nlog_dir = "/var/log/omega-agent"\n')
    code, text = run(AGENT, f"{D}/agent8", "karten=0", env=paket)
    toml = read(f"{D}/agent8/agent.toml") if code == 0 else ""
    check(code == 0 and toml.count("listen") == 1 and "gpus = [0]" in toml and not os.path.exists(f"{D}/agent8/agent.env"),
          "Paket: listen ersetzt, Karte gesetzt, vorhandenes Token bleibt")
    code, text = interact(AGENT, f"{D}/agent6", [
        (r"\[0,1\]: ", "7"), (r"Nummern aus", "1"),
        (r"Name des Rechners beim Proxy \[.*\]: ", "ungültig name"), (r"Buchstaben", "gpu9"),
        (r"erreicht der Proxy diesen Rechner\? \[.*\]: ", "http://x"), (r"ohne http", "gpu9.lan"),
        (r"Port des Agenten \[9100\]: ", ""), (r"Firewall-Regel.*: ", ""),
        (r"Trotzdem beim Proxy eintragen\? \[j/N\]: ", "x"), (r"j oder n", "j"),
        (r"Dateien schreiben\? \[J/n\]: ", ""),
    ], env=agent_env)
    check(code == 0 and "nur für die Adresse des Proxys öffnen" in text and "gpus = [1]" in read(f"{D}/agent6/agent.toml"),
          "interaktiv mit Fehleingaben")
finally:
    for port in list(servers):
        stop(port)

print(f"\nERGEBNIS: {'alles bestanden' if not failures else f'{len(failures)} Fehler: {failures}'}")
sys.exit(1 if failures else 0)
