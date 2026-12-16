"""Test der Weboberfläche ohne Browser: Auslieferung, keine externen Quellen, Anmeldung mit
Passwort, Cookie, Schutz gegen CSRF, Abmelden. Erwartet "password" in auth.methods (proxy.toml) und demo.sh."""

import http.client
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import check, failures  # noqa: E402


def request(method, path, body=None, headers=None):
    conn = http.client.HTTPConnection("127.0.0.1", 8000, timeout=30)
    data = json.dumps(body).encode() if body is not None else None
    hdrs = {"Content-Type": "application/json", **(headers or {})}
    conn.request(method, path, body=data, headers=hdrs)
    r = conn.getresponse()
    content = r.read()
    result = (r.status, {k.lower(): v for k, v in r.getheaders()}, content)
    conn.close()
    return result


print("1) Browser und Ollama-Clients auf der Wurzel")
st, hdrs, _ = request("GET", "/", headers={"Accept": "text/html,application/xhtml+xml"})
check(st in (302, 307) and hdrs.get("location") == "/omega/", f"Browser wird nach /omega/ umgeleitet ({st})")
st, _, body = request("GET", "/")
check(st == 200 and b"Ollama is running" in body, "Ollama-Clients bekommen weiter die Ollama-Antwort")

st, _, body = request("GET", "/ollama")
check(st == 200 and b"Ollama is running" in body, "Ollama-API auch unter /ollama")
st, _, body = request("GET", "/ollama/api/tags")
check(st == 401, "/ollama/api/tags braucht einen Key")

print("2) Oberfläche ohne externe Quellen")
st, hdrs, index = request("GET", "/omega/")
csp = hdrs.get("content-security-policy", "")
check(st == 200 and "default-src 'none'" in csp and "font-src 'self'" in csp and "connect-src 'self'" in csp,
      "Content-Security-Policy erlaubt nur den Proxy selbst")
assets = re.findall(rb'(?:href|src)="(/omega/assets/[^"]+)"', index)
css = request("GET", "/omega/assets/app.css")[2]
fonts = re.findall(rb"url\((/omega/assets/[^)]+)\)", css)
files = {p.decode(): request("GET", p.decode()) for p in assets + fonts}
print(f"      {len(files)} Dateien: {', '.join(os.path.basename(p) for p in files)}")
check(len(fonts) == 6 and all(r[0] == 200 for r in files.values()), "alle Dateien und sechs Schriften werden ausgeliefert")
check(all(r[2][:4] == b"wOF2" and r[1]["content-type"] == "font/woff2" for p, r in files.items() if p.endswith(".woff2")),
      "Schriften als WOFF2")
# Erlaubt sind Adressen, die nur als Text vorkommen und nie geladen werden: der SVG-Namensraum
# und das $schema in der Konfiguration für opencode, die die Seite „Anwendungen“ erzeugt
TEXT_ONLY = rb"https?://(?!www\.w3\.org/2000/svg|opencode\.ai/config\.json)"
external = [p for p, r in list(files.items()) + [("/omega/", (st, hdrs, index))]
            if not p.endswith(".woff2") and re.search(TEXT_ONLY, r[2])]
check(not external, f"keine externen Adressen in HTML, CSS oder JavaScript {external}")
check(request("GET", "/omega/assets/gibtsnicht.js")[0] == 404, "unbekannte Datei: 404")

print("3) Anmeldung mit Passwort")
st, _, body = request("POST", "/omega/api/login", {"username": "student", "password": "falsch"})
check(st == 401, f"falsches Passwort: {st} {body[:60]!r}")
st, _, _ = request("POST", "/omega/api/login", {"username": "niemand", "password": "1234"})
check(st == 401, "unbekannter Benutzer: 401")
cookies = {}
for user in ["admin", "dozent", "student"]:
    st, hdrs, body = request("POST", "/omega/api/login", {"username": user, "password": "1234"})
    cookie = hdrs.get("set-cookie", "")
    cookies[user] = cookie.split(";")[0]
    check(st == 200 and json.loads(body)["user"]["username"] == user, f"{user} meldet sich mit 1234 an")
check(all(a in cookie for a in ["HttpOnly", "SameSite=Strict", "Path=/omega"]), f"Cookie: {cookie.split(';', 1)[1].strip()}")
st, _, body = request("GET", "/omega/api/me", headers={"Cookie": cookies["dozent"]})
me = json.loads(body)
check(st == 200 and me["user"]["role"] == "lecturer" and me["managed"] is not None, "Cookie genügt zum Lesen")
st, _, body = request("POST", "/omega/api/groups", {"name": "ohne-header"}, headers={"Cookie": cookies["dozent"]})
check(st == 403 and b"CSRF" in body, "Ändern nur mit Kopfzeile X-Omega-CSRF")
st, _, _ = request("POST", "/omega/api/groups", {"name": "mit-header"}, headers={"Cookie": cookies["dozent"], "X-Omega-CSRF": "1"})
check(st == 201, "mit Kopfzeile: angelegt")
st, _, body = request("GET", "/omega/api/me", headers={"Cookie": cookies["student"]})
me = json.loads(body)
# student hat zwei Kontingente (ki-praktikum mit Nutzung, das uncensored pentest-praktikum ohne)
used = [u["usage"]["day"]["requests"] for q in me["quotas"] for u in q["usage"]]
# demo.sh schickt mit dem Key von student zwei Anfragen
check(me["keys"] and me["quotas"] and max(used, default=0) >= 2,
      "student sieht Key und Kontingent aus demo.sh")

print("4) Monatsübersicht aus dem Verlauf von demo.sh")
st, _, body = request("GET", "/omega/api/usage/months", headers={"Cookie": cookies["admin"]})
months = json.loads(body)
check(st == 200 and len(months) >= 6, f"abgelaufene Monate: {len(months)}")
if months:
    month = months[0]["month"] if isinstance(months[0], dict) else months[0]
    st, _, body = request("GET", f"/omega/api/usage/months/{month}", headers={"Cookie": cookies["admin"]})
    detail = json.loads(body)
    check(st == 200 and detail["days"] and "top" in detail, f"Übersicht für {month}")
st, _, _ = request("GET", "/omega/api/usage/months", headers={"Cookie": cookies["dozent"]})
check(st == 403, "nur für Administratoren")

print("5) Abmelden")
st, hdrs, _ = request("POST", "/omega/api/logout", headers={"Cookie": cookies["student"], "X-Omega-CSRF": "1"})
check(st == 204 and "Max-Age=0" in hdrs.get("set-cookie", ""), "Abmelden löscht das Cookie")
check(request("GET", "/omega/api/me", headers={"Cookie": cookies["student"]})[0] == 401, "die Sitzung ist widerrufen")

print("ERGEBNIS:", "alles bestanden" if not failures else f"{len(failures)} Fehler: {failures}")
sys.exit(1 if failures else 0)
