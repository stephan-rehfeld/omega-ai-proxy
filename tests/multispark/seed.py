#!/usr/bin/env python3
"""Nutzung der letzten gut zwölf Monate für die Oberfläche (aus demo.sh, vor dem Neustart des Proxys).

Schreibt direkt in die Datenbank: weitere Benutzer mit Keys, Anfragen mit Zählern des Systems
und der Keys, Proben der geladenen Modelle (Ladezeiten), Auslastung der letzten 24 Stunden und
gemessenen Speicher je Rechner. Das uncensored Modell smollm2-360m nutzen nur zwei uncensored Keys
am Kontingent pentest-praktikum (aus demo.sh). Die Monatsübersichten fasst der Proxy beim Start selbst zusammen.

    python3 seed.py run/test.db            # Verlauf schreiben
    python3 seed.py run/test.db --prune    # danach: Anfrage-Metadaten vor vier Monaten löschen
"""

import hashlib
import math
import random
import sqlite3
import sys
from collections import defaultdict
from datetime import date, datetime, timedelta

random.seed(7)
NOW = datetime.now()
TODAY = NOW.date()


def month_back(d, n):
    """Der Erste des Monats n Monate vor d"""
    y, m = d.year, d.month - n
    while m <= 0:
        y, m = y - 1, m + 12
    return date(y, m, 1)


START = month_back(TODAY, 13)
# Anfrage-Metadaten davor werden mit --prune gelöscht: dort fehlt dann die Top-Liste
PRUNE_BEFORE = month_back(TODAY, 4)

USERS = [
    ("bauerjo", "user"), ("fischerle", "user"), ("hoffmannti", "user"), ("kochmi", "user"),
    ("krausean", "user"), ("lehmannfe", "user"), ("meyerso", "user"), ("neumannja", "user"),
    ("richterlu", "user"), ("schmidtpa", "user"), ("schulzem", "user"), ("wagnerda", "user"),
    ("webersa", "user"), ("wolfni", "user"), ("zimmerjo", "user"), ("braunka", "lecturer"),
    ("hartmannst", "lecturer"), ("langech", "user"),
]

# (Engine, Modell, Gewicht, von, bis): welche Modelle wann angeboten wurden
MODELS = [
    ("ollama", "gpt-oss:120b", 30, None, None),
    ("ollama", "llama3.3:70b", 18, None, month_back(TODAY, 7)),
    ("ollama", "gemma3:27b", 10, None, None),
    ("ollama", "qwen3-coder:30b", 16, month_back(TODAY, 6), None),
    ("ollama", "mistral-small3.2", 6, None, None),  # ohne Tag: zählt als :latest
    ("ollama", "qwen3:0.6b", 5, None, None),
    ("ollama", "smollm2:135m", 3, None, None),
    ("vllm", "qwen2.5-0.5b", 8, month_back(TODAY, 3), None),
    ("vllm", "smollm2-360m", 2, month_back(TODAY, 3), None),  # uncensored
    ("llamacpp", "qwen3-0.6b", 4, month_back(TODAY, 2), None),
    ("llamacpp", "smollm2-135m", 1, month_back(TODAY, 2), None),
]
UNCENSORED = ("vllm", "smollm2-360m")
UNCENSORED_SINCE = month_back(TODAY, 3)
NODES = {"spark1": 1200, "spark2": 1000, "spark3": 800}
PATHS = {
    "ollama": ["/api/chat", "/api/chat", "/api/generate", "/v1/chat/completions"],
    "vllm": ["/v1/chat/completions", "/v1/completions"],
    "llamacpp": ["/v1/chat/completions", "/completion"],
}


def offered(d):
    return [(e, m, w) for e, m, w, a, b in MODELS if (a is None or d >= a) and (b is None or d < b)]


def semester_factor(d):
    """Vorlesungszeit viel, Prüfungen am meisten, Ferien wenig; mit der Zeit mehr Nutzung"""
    md = (d.month, d.day)
    if (3, 15) <= md < (4, 1) or (8, 15) <= md < (10, 1):
        f = 0.25
    elif (2, 1) <= md < (2, 15) or (7, 10) <= md < (7, 25):
        f = 1.5
    elif (2, 15) <= md < (3, 15) or (7, 25) <= md < (8, 15):
        f = 0.4
    elif (12, 23) <= md or md < (1, 7):
        f = 0.15
    else:
        f = 1.0
    if d.weekday() >= 5:
        f *= 0.3
    growth = 1 + (d - START).days / 365 * 0.8
    return f * growth


HOUR_WEIGHTS = [1, 0.5, 0.3, 0.2, 0.2, 0.3, 1, 3, 7, 10, 11, 10, 8, 9, 11, 11, 10, 8, 6, 5, 5, 4, 3, 2]


def periods(t):
    iso = t.isocalendar()
    return [t.strftime("hour:%Y-%m-%dT%H"), t.strftime("day:%Y-%m-%d"),
            f"week:{iso[0]}-W{iso[1]:02d}", t.strftime("month:%Y-%m"), "total"]


def seed(db):
    con = sqlite3.connect(db)
    cur = con.cursor()
    start_ts = int(datetime.combine(START, datetime.min.time()).timestamp())

    # Benutzer und Keys; Keys hier ohne bekannten Klartext, sie dienen nur dem Verlauf
    owners = []  # (user_id, key_id, Aktivität)
    for name, role in USERS:
        cur.execute(
            "INSERT INTO users (username, email, role, created_at, registered_at) VALUES (?, ?, ?, ?, ?)",
            (name, f"{name}@example.org", role, start_ts, start_ts))
        owners.append((cur.lastrowid, name))
    for name in ("student", "dozent"):
        uid = cur.execute("SELECT id FROM users WHERE username = ?", (name,)).fetchone()[0]
        owners.append((uid, name))
    keys = []
    for uid, name in owners:
        for kname in random.sample(["laptop", "notebook", "jupyter", "praktikum", "bachelorarbeit", "cluster"], 2):
            raw = f"omega-seed-{name}-{kname}"
            cur.execute(
                "INSERT INTO api_keys (name, key_hash, prefix, created_at, is_super, user_id) VALUES (?, ?, ?, ?, 0, ?)",
                (kname, hashlib.sha256(raw.encode()).hexdigest(), raw[:14], start_ts, uid))
            # wenige nutzen viel, viele wenig
            keys.append((cur.lastrowid, uid, random.paretovariate(1.3)))
    # einen alten Key von student widerrufen
    cur.execute("UPDATE api_keys SET revoked_at = ? WHERE id = ?",
                (int((NOW - timedelta(days=40)).timestamp()), keys[-4][0]))
    weights = [k[2] for k in keys]

    # Uncensored Keys zweier Mitglieder von pentest-praktikum, seit es das Modell gibt
    quota = cur.execute("SELECT id FROM quotas WHERE name = 'pentest-praktikum' AND uncensored = 1").fetchone()[0]
    since = int(datetime.combine(UNCENSORED_SINCE, datetime.min.time()).timestamp())
    unc_keys = []
    for name in ("krausean", "wagnerda"):
        uid = cur.execute("SELECT id FROM users WHERE username = ?", (name,)).fetchone()[0]
        raw = f"omega-seed-{name}-pentest"
        cur.execute(
            """INSERT INTO api_keys (name, key_hash, prefix, created_at, is_super, user_id, quota_id, uncensored)
               VALUES ('pentest', ?, ?, ?, 0, ?, ?, 1)""",
            (hashlib.sha256(raw.encode()).hexdigest(), raw[:14], since, uid, quota))
        unc_keys.append((cur.lastrowid, uid, 1.0))

    usage, counters = [], defaultdict(lambda: [0, 0, 0])
    d = START
    end = NOW - timedelta(minutes=5)
    while d <= TODAY:
        models = offered(d)
        mweights = [w for _, _, w in models]
        n = int(random.gauss(220, 30) * semester_factor(d))
        for _ in range(max(n, 0)):
            hour = random.choices(range(24), HOUR_WEIGHTS)[0]
            t = datetime.combine(d, datetime.min.time()) + timedelta(hours=hour, seconds=random.randrange(3600))
            if t >= end:
                continue
            engine, model, _ = random.choices(models, mweights)[0]
            uncensored = (engine, model) == UNCENSORED
            key_id, uid, _ = random.choice(unc_keys) if uncensored else random.choices(keys, weights)[0]
            big = model.split(":")[-1] in ("120b", "70b")
            r = random.random()
            status = 200 if r < 0.95 else 429 if r < 0.975 else 503 if r < 0.99 else 400
            aborted = status == 200 and random.random() < 0.02
            prompt = int(random.lognormvariate(6, 1.1)) + 10
            completion = int(random.lognormvariate(5.3, 0.9)) + 5 if status == 200 else 0
            if aborted:
                completion //= 3
            if status in (200, 400):
                load = int(random.uniform(8000, 90000 if big else 20000)) if random.random() < 0.08 else 0
                queue = int(random.expovariate(1 / 1500)) if random.random() < 0.25 else 0
            else:
                load = queue = None
            duration = (load or 0) + (queue or 0) + completion * (45 if big else 15) + random.randrange(50, 400)
            ts = int(t.timestamp())
            usage.append((ts, key_id, engine, model, random.choice(PATHS[engine]), status,
                          prompt if status < 500 else None, completion if status == 200 else None,
                          duration, None, uid, int(aborted), load, queue))
            # gezählt wird nur, was die Engine erreicht hat (429 abgewiesen, 503 zurückgebucht)
            if status in (200, 400):
                scopes = [("system", 0, 0), ("key", key_id, 0)] + ([("quota", quota, uid)] if uncensored else [])
                for scope, sid, user in scopes:
                    for p in periods(t):
                        c = counters[(scope, sid, user, p)]
                        c[0] += 1
                        c[1] += prompt
                        c[2] += completion
        d += timedelta(days=1)
    cur.executemany(
        """INSERT INTO usage (ts, key_id, engine, model, path, status, prompt_tokens, completion_tokens,
                              duration_ms, quota_id, user_id, aborted, wait_load_ms, wait_queue_ms)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""", usage)
    cur.executemany(
        """INSERT INTO usage_counters (scope, scope_id, user_id, period, requests, prompt_tokens, completion_tokens)
           VALUES (?, ?, ?, ?, ?, ?, ?)
           ON CONFLICT (scope, scope_id, user_id, period) DO UPDATE SET
             requests = requests + excluded.requests, prompt_tokens = prompt_tokens + excluded.prompt_tokens,
             completion_tokens = completion_tokens + excluded.completion_tokens""",
        [(*k, *c) for k, c in counters.items()])

    # Geladene Modelle alle zehn Minuten: tagsüber mehr und größere
    step = 600
    loaded = []
    ts = start_ts
    end_ts = int(end.timestamp())
    while ts < end_ts:
        t = datetime.fromtimestamp(ts)
        models = offered(t.date())
        busy = HOUR_WEIGHTS[t.hour] / 11 * min(semester_factor(t.date()), 1.2)
        for node in NODES:
            for engine, model, w in models:
                if random.random() < min(0.95, w / 30 * (0.25 + busy)):
                    loaded.append((ts, node, engine, model, step))
        ts += step
    cur.executemany("INSERT OR IGNORE INTO loaded_models (ts, node, engine, model, secs) VALUES (?, ?, ?, ?, ?)", loaded)

    # Auslastung der letzten 24 Stunden je Minute für das öffentliche Dashboard
    util = []
    for i in range(24 * 60, 5, -1):
        t = NOW - timedelta(minutes=i)
        busy = HOUR_WEIGHTS[t.hour] / 11
        for node, budget in NODES.items():
            used = int(budget * min(0.95, max(0.0, busy * 0.8 + random.uniform(-0.1, 0.1))))
            util.append((int(t.timestamp()) // 60 * 60, node, budget, used, max(1, used // 300) if used else 0,
                         random.randrange(0, 3 + int(busy * 4)), random.randrange(0, 1 + int(busy * 3))))
    cur.executemany("INSERT OR IGNORE INTO utilization VALUES (?, ?, ?, ?, ?, ?, ?)", util)

    # Gemessener Speicher: qwen3:0.6b auf spark1 und spark2 verschieden, damit eine Spanne erscheint
    for node, mb in (("spark1", 540), ("spark2", 610)):
        cur.execute("INSERT OR REPLACE INTO model_memory VALUES (?, 'ollama', 'qwen3:0.6b', ?, ?)",
                    (node, mb, int(NOW.timestamp())))
    con.commit()
    print(f"{len(usage)} Anfragen seit {START}, {len(loaded)} Proben geladener Modelle, {len(keys)} Keys")


def prune(db):
    con = sqlite3.connect(db)
    cutoff = int(datetime.combine(PRUNE_BEFORE, datetime.min.time()).timestamp())
    # Der Proxy hat die Anfragen vergangener Tage beim Start schon zusammengefasst
    n = con.execute("DELETE FROM usage WHERE ts < ?", (cutoff,)).rowcount
    n += con.execute("DELETE FROM usage_summary WHERE start < ?", (cutoff,)).rowcount
    con.commit()
    print(f"{n} Anfrage-Metadaten vor {PRUNE_BEFORE} gelöscht")


if __name__ == "__main__":
    (prune if "--prune" in sys.argv else seed)(sys.argv[1])
