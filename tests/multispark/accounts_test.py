"""Test von Benutzern, Gruppen und Rollen über drei simulierte Sparks."""

import json
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import BIN_DIR, KEY, P, ask, check, failures, http  # noqa: E402

BIN = f"{BIN_DIR}/omega-proxy"


def cli(*args, user=None):
    cmd = [BIN, "-c", "proxy.toml"] + (["--as", user] if user else []) + list(args)
    r = subprocess.run(cmd, capture_output=True, text=True)
    out = (r.stdout + r.stderr).strip().splitlines()
    return r.returncode, out


def ok(*args, user=None):
    code, out = cli(*args, user=user)
    assert code == 0, (args, user, out)
    return out


def denied(text, *args, user=None):
    code, out = cli(*args, user=user)
    msg = " ".join(out)
    check(code != 0 and text in msg, f"{user or 'system'}: {' '.join(args)} abgelehnt ({msg[:110]})")


def key(name, *args, user=None):
    out = ok("key", "create", name, *args, user=user)
    return int(out[-1].split()[1]), out[-1].split()[-1]


def message(body):
    try:
        e = json.loads(body)["error"]
        return e["message"] if isinstance(e, dict) else e
    except Exception:
        return body.decode(errors="replace")[:100]


print("1) Benutzer und Rollen: der erste Administrator kommt aus der Konfiguration")
for name, role in [("dozent", "lecturer"), ("dozent2", "lecturer"), ("anna", "user"), ("ben", "user"),
                   ("admin2", "admin")]:
    ok("user", "add", name, "--role", role, "--email", f"{name}@example.org", user="admin")
print("      " + "\n      ".join(ok("user", "list", user="admin")))
denied("Rolle Administrator nötig", "user", "list", user="anna")
denied("Rolle Administrator nötig", "user", "role", "anna", "lecturer", user="dozent")

print("2) Gruppen: Lecturer legen sie an und nehmen Personen auf, auch ohne Konto")
ok("group", "create", "ki-2026", user="dozent")
for line in ok("group", "add", "ki-2026", "anna", "ben", "carla", user="dozent"):
    print(f"      {line}")
denied("Rolle Lecturer nötig", "group", "create", "meine", user="anna")
denied("verwaltet dozent2 nicht", "group", "add", "ki-2026", "dozent2", user="dozent2")
print("      " + "\n      ".join(ok("group", "show", "ki-2026", user="dozent")))

print("3) Gruppenkontingent: 2 Anfragen je Stunde, je Mitglied")
out = ok("quota", "create", "ki-praktikum", "--group", "ki-2026", "--requests-hour", "2", user="dozent")
print(f"      {out[-1]}")
q = out[-1].split()[1].rstrip(":")
denied("verwaltet dozent2 nicht", "quota", "create", "fremd", "--group", "ki-2026", user="dozent2")
check(any("ki-praktikum" in line for line in ok("quota", "list", user="anna")), "anna sieht das Kontingent ihrer Gruppe")
check(not any("ki-praktikum" in line for line in ok("quota", "list", user="dozent2")), "dozent2 sieht es nicht")
anna_id, ANNA = key("anna-laptop", "--quota", q, user="anna")
ben_id, BEN = key("ben-laptop", "--quota", q, user="ben")
denied("nur Lecturer und Administratoren", "key", "create", "unbegrenzt", user="anna")
denied("nur Administratoren", "key", "create", "super", "--super", user="dozent")
denied("nicht zugeteilt", "key", "create", "x", "--quota", q, user="dozent2")
codes = [ask("ollama", "smollm2:135m", key=ANNA)[0] for _ in range(3)]
ben_code = ask("ollama", "smollm2:135m", key=BEN)[0]
print(f"      anna: {codes}, ben: {ben_code}")
check(codes == [200, 200, 429] and ben_code == 200, "anna ist erschöpft, ben hat sein eigenes Kontingent")
out = ok("quota", "show", q, user="dozent")
print("      " + "\n      ".join(line for line in out if "hour" in line or "Person" in line or "verwaltet" in line))
check(any(line.startswith("anna") and " hour " in line and " 2 " in line for line in out)
      and any(line.startswith("ben") and " hour " in line for line in out), "dozent sieht den Verbrauch je Person")
out = ok("quota", "show", q, user="ben")
check(not any(line.startswith("anna") for line in out), "ben sieht nur seinen eigenen Verbrauch")

print("4) Mitgliedschaft: wer die Gruppe verlässt, verliert das Kontingent; wer sich registriert, bekommt es")
ok("group", "remove", "ki-2026", "ben", user="dozent")
st, _, b = ask("ollama", "smollm2:135m", key=BEN)
check(st == 403 and "nicht mehr zugeteilt" in message(b), f"bens Key: [{st}] {message(b)}")
ok("user", "add", "carla", user="admin")
carla_id, CARLA = key("carla-pc", "--quota", q, user="carla")
check(ask("ollama", "smollm2:135m", key=CARLA)[0] == 200, "carla war vor ihrer Registrierung eingetragen und darf")

print("5) Keys sehen und widerrufen")
anna_keys = [line for line in ok("key", "list", user="anna")[1:]]
check(len(anna_keys) == 1 and "anna-laptop" in anna_keys[0], "anna sieht nur ihren eigenen Key")
denied("nicht widerrufen", "key", "revoke", str(carla_id), user="anna")
denied("nicht widerrufen", "key", "revoke", str(carla_id), user="dozent2")
anna2_id, _ = key("anna-handy", "--quota", q, user="anna")
ok("key", "revoke", str(anna2_id), user="dozent")
check(True, "dozent widerruft einen Key, der gegen sein Kontingent läuft")
dozent_id, DOZENT = key("dozent-unbegrenzt", user="dozent")
ok("key", "revoke", str(dozent_id), user="admin")
check(True, "admin widerruft den Key eines Lecturers")
admin2_id, ADMIN2 = key("admin2-key", user="admin2")
denied("nicht widerrufen", "key", "revoke", str(admin2_id), user="admin")
dozent_id, DOZENT = key("dozent-2", user="dozent")

print("6) Statusseite nur für Administratoren")
st, _ = http(f"{P}/omega/status", headers={"Authorization": f"Bearer {ANNA}"})
check(st == 403, f"anna: {st}")
st, _ = http(f"{P}/omega/status", headers={"Authorization": f"Bearer {KEY}"})
check(st == 200, f"admin: {st}")

print("7) Sperren und Deaktivieren")
ok("user", "block", "carla", user="admin")
st, _, b = ask("ollama", "smollm2:135m", key=CARLA)
check(st == 401 and "gesperrt" in message(b), f"Key einer gesperrten Person: [{st}] {message(b)}")
denied("gesperrt", "key", "list", user="carla")
ok("user", "unblock", "carla", user="admin")
check(ask("ollama", "smollm2:135m", key=CARLA)[0] == 200, "nach dem Entsperren wieder 200")
ok("user", "deactivate", "carla", user="admin")
st, _, b = ask("ollama", "smollm2:135m", key=CARLA)
check(st == 401 and "deaktiviert" in message(b), f"Key eines deaktivierten Kontos: [{st}] {message(b)}")
ok("user", "activate", "carla", user="admin")
denied("selbst sperren", "user", "block", "admin", user="admin")

print("8) Exklusive Nutzung für eine Gruppe")
# Ein unbegrenzter Key eines Gruppenmitglieds, damit kein Kontingent die Prüfung verdeckt
ok("group", "add", "ki-2026", "dozent2", user="dozent")
_, MEMBER = key("dozent2-unbegrenzt", user="dozent2")
denied("Administratoren", "schedule", "exclusive", "--groups", "ki-2026", "--until", "+30s", user="dozent")
out = ok("schedule", "exclusive", "--groups", "ki-2026", "--until", "+60s", "--note", "Praktikum", user="admin")
print(f"      {out[-1]}")
import time  # noqa: E402
time.sleep(6)
st, _, b = ask("ollama", "smollm2:135m", key=MEMBER)
check(st == 200, f"Gruppenmitglied dozent2 darf: [{st}] {message(b)[:80] if st != 200 else ''}")
st, _, b = ask("ollama", "smollm2:135m", key=DOZENT)
check(st == 403 and "exklusiv" in message(b), f"dozent (nicht in der Gruppe): [{st}] {message(b)}")
for line in ok("schedule", "list", user="admin"):
    ok("schedule", "remove", line.split()[0], user="admin")

print("9) Audit-Log mit Handelnden, nur für Administratoren")
log = ok("audit", "list", "--limit", "200", user="admin")
for action, who in [("group.create", "dozent"), ("quota.create", "dozent"), ("key.revoke", "dozent"),
                    ("user.block", "admin"), ("key.create", "anna"), ("schedule.add", "admin")]:
    check(any(action in line and f" {who} " in line for line in log), f"{action} von {who} verzeichnet")
denied("Rolle Administrator nötig", "audit", "list", user="dozent")
ok("user", "role", "admin2", "user", user="admin")
denied("first_admin", "user", "role", "admin", "lecturer", user="admin")

print("ERGEBNIS:", "alles bestanden" if not failures else f"{len(failures)} Fehler: {failures}")
