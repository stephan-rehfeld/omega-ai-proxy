"""Test von Speicherverwaltung und Scheduling über drei simulierte Sparks."""

import os
import random
import signal
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import (PIDS, BUDGET, Monitor, ask, audit, check, failures, last_audit_id,  # noqa: E402
                    parallel, show_status, where)

monitor = Monitor()
monitor.start()
start = time.time()

print("A) Drei Ladevorgänge gleichzeitig, auf drei Sparks verteilt")
jobs = [("llamacpp", "qwen3-0.6b"), ("vllm", "qwen2.5-0.5b"), ("ollama", "qwen3:0.6b")]
t0 = time.time()
results = parallel(jobs)
total = time.time() - t0
for (engine, model), (st, dt, _) in zip(jobs, results):
    print(f"      {engine}:{model} -> {where(engine, model)} [{st}, {dt:.1f} s]")
check(all(r[0] == 200 for r in results), "alle Anfragen beantwortet")
placed = [tuple(where(e, m)) for e, m in jobs]
check(placed == [("spark1",), ("spark2",), ("spark3",)], f"je ein Spark: {placed}")
check(total < 8, f"parallel geladen: {total:.1f} s gesamt (nacheinander wären es ~14 s)")
show_status()

print("B) Spark-Wahl: freier Platz statt Verdrängung, geladene Modelle bleiben, wo sie sind")
before = last_audit_id()
st, dt, _ = ask("ollama", "smollm2:135m")
print(f"      ollama:smollm2:135m -> {where('ollama', 'smollm2:135m')} [{st}, {dt:.1f} s]")
check(where("ollama", "smollm2:135m") == ["spark1"],
      "smollm2 (364 MB) landet auf spark1 mit dem meisten freien Platz (600 MB, spark2 400, spark3 13)")
st, dt, _ = ask("ollama", "qwen3:0.6b")
check(where("ollama", "qwen3:0.6b") == ["spark3"] and dt < 1, f"qwen3 wird auf spark3 bedient, ohne neu zu laden ({dt:.2f} s)")
unloads = [r for r in audit(before) if r[1] == "model.unload"]
check(not unloads, "nichts wurde verdrängt")
show_status()

print("C) Verdrängung auf einem Spark: vllm smollm2-360m gibt es nur auf spark1, dort ist kein Platz")
time.sleep(5)
before = last_audit_id()
st, dt, _ = ask("vllm", "smollm2-360m")
for _, action, detail in audit(before):
    print(f"      {action}: {detail[:70]}")
check(st == 200, f"beantwortet nach {dt:.1f} s")
check(where("vllm", "smollm2-360m") == ["spark1"], "läuft auf spark1")
show_status()

print("D) Last: 4 Threads mit je 12 zufälligen Anfragen an 6 Modelle")
models = [("ollama", "smollm2:135m"), ("ollama", "qwen3:0.6b"), ("llamacpp", "smollm2-135m"),
          ("llamacpp", "qwen3-0.6b"), ("vllm", "qwen2.5-0.5b"), ("vllm", "smollm2-360m")]
random.seed(42)
plans = [[random.choice(models) for _ in range(12)] for _ in range(4)]
stress_results = []
lock = threading.Lock()
before = last_audit_id()


def worker(plan):
    for job in plan:
        r = ask(*job)
        with lock:
            stress_results.append((job, r[0], r[1]))


t0 = time.time()
threads = [threading.Thread(target=worker, args=(p,)) for p in plans]
for t in threads:
    t.start()
for t in threads:
    t.join()
codes = [r[1] for r in stress_results]
times = sorted(r[2] for r in stress_results)
print(f"      {len(stress_results)} Anfragen in {time.time() - t0:.0f} s, Wartezeit Median {times[len(times) // 2]:.1f} s, max {times[-1]:.1f} s")
check(all(c == 200 for c in codes), f"alle beantwortet ({codes.count(200)}/{len(codes)})")
per_node = {}
for _, action, detail in audit(before):
    node = detail.split()[0]
    per_node.setdefault(node, {"model.load": 0, "model.unload": 0, "model.load_failed": 0})[action] += 1
for node, c in sorted(per_node.items()):
    print(f"      {node}: {c['model.load']} geladen, {c['model.unload']} entladen, {c['model.load_failed']} gescheitert")
show_status()

print("E) Ausfall: Ollama auf spark2 stürzt ab")
os.kill(int(PIDS["ollama2"]), signal.SIGKILL)
time.sleep(7)
st, dt, _ = ask("ollama", "smollm2:135m")
loc = where("ollama", "smollm2:135m")
print(f"      ollama:smollm2:135m -> {loc} [{st}, {dt:.1f} s]")
check(st == 200 and "spark2" not in loc and loc, "wird auf einem anderen Spark bedient")
show_status()

print("F) Ausfall: Agent auf spark2 wird beendet (stoppt seine vLLM-Instanz)")
os.kill(int(PIDS["agent2"]), signal.SIGTERM)
time.sleep(7)
st, dt, _ = ask("vllm", "qwen2.5-0.5b")
loc = where("vllm", "qwen2.5-0.5b")
print(f"      vllm:qwen2.5-0.5b -> {loc} [{st}, {dt:.1f} s]")
check(st == 200 and loc == ["spark1"], "wird auf spark1 bedient")
show_status()

monitor.running = False
monitor.join()
print(f"Speicher laut Engines (alle 150 ms gemessen, {time.time() - start:.0f} s):")
for n in BUDGET:
    print(f"      {n}: höchstens {monitor.max_used[n]} von {BUDGET[n]} MB")
check(not monitor.violations, f"Budget nie überschritten ({len(monitor.violations)} Messungen darüber)")
for v in monitor.violations[:5]:
    print("      ", v)
print("ERGEBNIS:", "alles bestanden" if not failures else f"{len(failures)} Fehler: {failures}")
