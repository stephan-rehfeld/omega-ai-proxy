#!/bin/bash
# Beendet alle Prozesse des Mehr-Spark-Tests über die gespeicherten PIDs
cd "$(dirname "$0")"
while read name pid; do
  kill -TERM $pid 2>/dev/null && echo "beendet: $name ($pid)"
done < run/pids
sleep 3
echo "übrig: Fake-vLLM $(pgrep -f fake_vllm.py | wc -l | tr -d ' '), Kindprozesse $(pgrep -f 'sleep 86400' | wc -l | tr -d ' ')"
