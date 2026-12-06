#!/usr/bin/env python3
"""Durchsatz der Spark bei 1..N parallelen Coding-Anfragen, wie sie Agenten stellen.

Jede Stufe hält N Anfragen gleichzeitig offen (endet eine, startet sofort die nächste) und misst
im eingeschwungenen Fenster die erzeugten Token pro Sekunde über alle Streams, die Geschwindigkeit
eines einzelnen Streams und die Zeit bis zum ersten Token.

Die Aufgaben ahmen Agenten wie Claude Code, Hermes oder opencode nach: langer, gleicher
Systemprompt mit Werkzeugen, dazu wechselnder Quelltext als Kontext, und eine Mischung aus kurzen
Werkzeugaufrufen, Diffs, Reviews und längeren Testdateien.

    OMEGA_KEY=... python3 tests/bench/coding_concurrency.py --model qwen3-coder:30b
"""

import argparse
import http.client
import json
import os
import random
import statistics
import sys
import threading
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

TOOLS = [
    ("read_file", "Read a file from the workspace.", {"path": "string", "offset": "integer", "limit": "integer"}),
    ("write_file", "Create or overwrite a file.", {"path": "string", "content": "string"}),
    ("edit_file", "Replace an exact string in a file. old_string must be unique.",
     {"path": "string", "old_string": "string", "new_string": "string", "replace_all": "boolean"}),
    ("bash", "Run a shell command in the workspace and return stdout and stderr.",
     {"command": "string", "timeout_ms": "integer", "description": "string"}),
    ("grep", "Search file contents with a regular expression (ripgrep syntax).",
     {"pattern": "string", "path": "string", "glob": "string", "output_mode": "string"}),
    ("glob", "Find files by glob pattern, sorted by modification time.", {"pattern": "string", "path": "string"}),
    ("todo_write", "Maintain the task list for the current session.", {"todos": "array"}),
    ("web_fetch", "Fetch a URL and return its content as markdown.", {"url": "string", "prompt": "string"}),
]

SYSTEM = """You are an autonomous coding agent working in the user's repository. You help with
software engineering tasks: fixing bugs, adding features, refactoring, writing tests and reviewing
code. Work carefully and verify your changes.

# Rules
- Read code before you change it. Never guess file contents.
- Keep changes minimal and focused on the task. Match the existing style of the code base.
- Do not add comments that only restate the code. Do not introduce new dependencies without need.
- Prefer editing existing files over creating new ones.
- When you run commands, explain briefly what they do. Never run destructive commands without asking.
- Report outcomes faithfully: if tests fail, say so.
- Reference code as path:line.
- Answer concisely. No preamble, no summary of what you are about to do.

# Tool use
You can call tools by answering with a JSON object {"tool": <name>, "arguments": {...}}. Several
independent calls may be issued as a JSON array. Available tools:
""" + "\n".join(
    f"- {n}: {d}\n  parameters: " + json.dumps({"type": "object", "properties": {k: {"type": t} for k, t in p.items()}})
    for n, d, p in TOOLS
) + """

# Environment
Working directory: /workspace/omega-ai-proxy
Language: Rust (edition 2021), tokio, axum, rusqlite. Tests: cargo test, Python integration tests.
Platform: linux, shell bash. Git repository on branch main.
"""

# (Art, Gewicht, max_tokens, Aufgabe)
TASKS = [
    ("tool-call", 40, 256,
     "The test `{fn}` fails with `called Option::unwrap() on a None value`. Decide the next step and "
     "answer only with the tool call(s) you would make, as JSON."),
    ("diff", 25, 700,
     "There is an off-by-one or error-handling bug somewhere in the code above. Find the most likely one "
     "and answer with a unified diff that fixes it, followed by one sentence of explanation."),
    ("review", 20, 600,
     "Review the code above as for a pull request. List the most important findings (correctness first), "
     "each with path:line and a one-line suggestion."),
    ("tests", 15, 1200,
     "Write thorough unit tests (a `#[cfg(test)] mod tests` block) for the functions in the code above. "
     "Output only the Rust code."),
]


def load_sources():
    files = sorted((ROOT / "proxy/src").glob("*.rs")) + sorted((ROOT / "agent/src").glob("*.rs"))
    files += sorted((ROOT / "proxy/ui").glob("*.js")) + sorted((ROOT / "tests/multispark").glob("*.py"))
    return [(str(p.relative_to(ROOT)), p.read_text()) for p in files if p.stat().st_size > 4000]


def build_context(rng, sources, ctx_chars):
    """Verlauf einer Agenten-Sitzung: nacheinander gelesene Dateien bis etwa ctx_chars Zeichen"""
    messages = [{"role": "system", "content": SYSTEM},
                {"role": "user", "content": "Please look at the scheduler and help me with a problem."}]
    order = rng.sample(sources, len(sources))
    n, fns, k = 0, [], 0
    while n < ctx_chars:
        path, text = order[k % len(order)]
        k += 1
        lines = text.splitlines(keepends=True)
        start = rng.randrange(0, max(1, len(lines) - 40)) if ctx_chars < 40000 else 0
        chunk = []
        for i in range(start, len(lines)):
            if n > ctx_chars:
                break
            chunk.append(f"{i + 1:>5}\t{lines[i]}")
            n += len(lines[i]) + 7
        fns += [l.split("fn ", 1)[1].split("(")[0] for l in chunk if "fn " in l and "(" in l.split("fn ", 1)[1]]
        call_id = f"call_{k}"
        messages.append({"role": "assistant", "content": json.dumps(
            {"tool": "read_file", "arguments": {"path": path, "offset": start + 1}})})
        messages.append({"role": "user", "content":
                         f"<tool_result tool=\"read_file\" path=\"{path}\" id=\"{call_id}\">\n{''.join(chunk)}</tool_result>"})
    return messages, fns


def make_request(rng, sources, ctx_chars, model, temperature, session=None):
    messages, fns = session or build_context(rng, sources, ctx_chars)
    kind, _, max_tokens, task = rng.choices(TASKS, weights=[t[1] for t in TASKS])[0]
    task = task.format(fn=f"tests::{rng.choice(fns)}" if fns else "tests::it_works")
    messages = messages[:-1] + [{"role": "user", "content": messages[-1]["content"] + "\n\n" + task}]
    return kind, {
        "model": model, "messages": messages, "stream": True, "max_tokens": max_tokens,
        "temperature": temperature, "stream_options": {"include_usage": True},
    }


class Result:
    __slots__ = ("kind", "t_send", "t_first", "stamps", "usage", "prompt_tokens", "error", "aborted")

    def __init__(self, kind):
        self.kind, self.stamps, self.usage, self.prompt_tokens = kind, [], None, None
        self.t_send = self.t_first = None
        self.error, self.aborted = None, False


def stream(url, key, body, res, deadline, timeout):
    u = urllib.parse.urlsplit(url)
    conn_cls = http.client.HTTPSConnection if u.scheme == "https" else http.client.HTTPConnection
    conn = conn_cls(u.netloc, timeout=timeout)
    try:
        res.t_send = time.monotonic()
        conn.request("POST", u.path.rstrip("/") + "/chat/completions", json.dumps(body),
                      {"Authorization": f"Bearer {key}", "Content-Type": "application/json"})
        r = conn.getresponse()
        if r.status != 200:
            res.error = f"HTTP {r.status}: {r.read()[:200].decode(errors='replace')}"
            return
        while True:
            line = r.readline()
            if not line:
                break
            line = line.strip()
            if not line.startswith(b"data:"):
                continue
            data = line[5:].strip()
            if data == b"[DONE]":
                break
            ev = json.loads(data)
            if ev.get("usage"):
                res.usage = ev["usage"].get("completion_tokens")
                res.prompt_tokens = ev["usage"].get("prompt_tokens")
            for ch in ev.get("choices") or []:
                d = ch.get("delta") or {}
                if d.get("content") or d.get("reasoning_content") or d.get("reasoning") or d.get("tool_calls"):
                    now = time.monotonic()
                    if res.t_first is None:
                        res.t_first = now
                    res.stamps.append(now)
            if deadline is not None and time.monotonic() > deadline:
                res.aborted = True
                break
    except Exception as e:  # noqa: BLE001
        res.error = f"{type(e).__name__}: {e}"
    finally:
        conn.close()


def run_level(n, args, sources, key, sessions):
    rng = random.Random(1000 + n)
    lock = threading.Lock()
    results = []
    prime = {}

    if sessions:
        # Sitzungen einmal vorverarbeiten (Prefix-Cache füllen), getrennt gemessen
        def do_prime(i):
            _, body = make_request(random.Random(i), sources, 0, args.model, args.temperature, sessions[i])
            body["max_tokens"] = 1
            r = Result("prime")
            stream(args.url, key, body, r, None, args.timeout)
            prime[i] = (time.monotonic() - r.t_send, r.error)
        ts = [threading.Thread(target=do_prime, args=(i,)) for i in range(n)]
        for t in ts:
            t.start()
        for t in ts:
            t.join()

    t0 = time.monotonic()
    deadline = t0 + args.warmup + args.duration

    def worker(i):
        wr = random.Random(rng.random())
        session = sessions[i] if sessions else None
        while time.monotonic() < deadline:
            kind, body = make_request(wr, sources, args.ctx_chars, args.model, args.temperature, session)
            res = Result(kind)
            stream(args.url, key, body, res, deadline, args.timeout)
            with lock:
                results.append(res)
            if res.error:
                time.sleep(2)

    threads = [threading.Thread(target=worker, args=(i,)) for i in range(n)]
    for i, t in enumerate(threads):
        t.start()
        time.sleep(args.stagger)
    for t in threads:
        t.join()

    w0, w1 = t0 + args.warmup, deadline
    done = [r for r in results if not r.error and not r.aborted and r.usage and len(r.stamps) > 1]
    ratio = (sum(r.usage for r in done) / sum(len(r.stamps) for r in done)) if done else 1.0
    in_window = sum(1 for r in results for s in r.stamps if w0 <= s <= w1)
    agg = in_window * ratio / (w1 - w0)
    per_stream = [(len(r.stamps) - 1) * ratio / (r.stamps[-1] - r.t_first) for r in done if r.stamps[-1] > r.t_first]
    ttft = [r.t_first - r.t_send for r in results if r.t_first and not r.error]
    prompt = [r.prompt_tokens for r in done if r.prompt_tokens]
    errors = [r.error for r in results if r.error]
    return {
        "parallel": n,
        "completed": len(done),
        "errors": len(errors),
        "error_samples": errors[:3],
        "aggregate_tok_s": round(agg, 1),
        "per_stream_tok_s_median": round(statistics.median(per_stream), 1) if per_stream else None,
        "per_stream_tok_s_min": round(min(per_stream), 1) if per_stream else None,
        "ttft_s_median": round(statistics.median(ttft), 2) if ttft else None,
        "ttft_s_p95": round(sorted(ttft)[int(0.95 * (len(ttft) - 1))], 2) if ttft else None,
        "prompt_tokens_median": int(statistics.median(prompt)) if prompt else None,
        "tokens_per_chunk": round(ratio, 2),
        "prime_s_max": round(max(v[0] for v in prime.values()), 1) if prime else None,
        "prime_errors": [v[1] for v in prime.values() if v[1]],
        "kinds": {k: sum(1 for r in done if r.kind == k) for k, *_ in TASKS},
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--url", default=os.environ.get("OMEGA_URL", "http://127.0.0.1:8000/vllm/v1"))
    ap.add_argument("--model", required=True)
    ap.add_argument("--levels", default="1-10", help="z. B. 1-10 oder 1,2,4,8")
    ap.add_argument("--duration", type=float, default=90, help="Messfenster je Stufe in Sekunden")
    ap.add_argument("--warmup", type=float, default=20, help="Einschwingzeit je Stufe in Sekunden")
    ap.add_argument("--stagger", type=float, default=0.3, help="Abstand beim Start der Streams")
    ap.add_argument("--ctx-chars", type=int, default=24000, help="Quelltext je Anfrage (~3,5 Zeichen/Token)")
    ap.add_argument("--session", action="store_true",
                    help="je Stream ein fester Kontext wie in einer Agenten-Sitzung (Prefix-Cache greift)")
    ap.add_argument("--temperature", type=float, default=0.2)
    ap.add_argument("--timeout", type=float, default=600)
    ap.add_argument("--out", default=None, help="Ergebnisse als JSON")
    args = ap.parse_args()

    key = os.environ.get("OMEGA_KEY")
    if not key:
        sys.exit("OMEGA_KEY fehlt")
    if "-" in args.levels:
        a, b = map(int, args.levels.split("-"))
        levels = list(range(a, b + 1))
    else:
        levels = [int(x) for x in args.levels.split(",")]
    sources = load_sources()
    sessions = [build_context(random.Random(500 + i), sources, args.ctx_chars) for i in range(max(levels))] \
        if args.session else None

    print(f"Modell {args.model} über {args.url}; lade und wärme auf …", flush=True)
    kind, body = make_request(random.Random(0), sources, args.ctx_chars, args.model, args.temperature,
                              sessions[0] if sessions else None)
    body["max_tokens"] = 16
    res = Result(kind)
    stream(args.url, key, body, res, None, args.timeout)
    if res.error:
        sys.exit(f"Aufwärmen fehlgeschlagen: {res.error}")
    print(f"bereit nach {time.monotonic() - res.t_send:.1f} s, Prompt {res.prompt_tokens} Token\n", flush=True)

    hdr = f"{'N':>3} {'gesamt tok/s':>13} {'je Stream':>10} {'min':>6} {'TTFT p50':>9} {'p95':>6} {'fertig':>7} {'Fehler':>7}"
    print(hdr, flush=True)
    out = []
    for n in levels:
        r = run_level(n, args, sources, key, sessions)
        out.append(r)
        print(f"{n:>3} {r['aggregate_tok_s']:>13} {r['per_stream_tok_s_median'] or '-':>10} "
              f"{r['per_stream_tok_s_min'] or '-':>6} {r['ttft_s_median'] or '-':>9} {r['ttft_s_p95'] or '-':>6} "
              f"{r['completed']:>7} {r['errors']:>7}"
              + (f"   Vorverarbeitung {r['prime_s_max']} s" if r["prime_s_max"] is not None else ""), flush=True)
        for e in r["error_samples"]:
            print(f"      {e}", flush=True)
        if args.out:
            Path(args.out).write_text(json.dumps({"model": args.model, "args": vars(args), "levels": out}, indent=2))


if __name__ == "__main__":
    main()
