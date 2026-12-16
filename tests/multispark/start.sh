#!/bin/bash
# Startet drei simulierte Sparks (je eine Ollama-Instanz, dazu llama-server und Agenten) und den Proxy.
# Voraussetzung: ollama und llama-server installiert, Modelle smollm2:135m und qwen3:0.6b in Ollama.
# Mit --demo gelten für Aufzeichnungen realistische Fristen statt der kurzen für die Tests.
set -e
# Die Kommandozeile spricht die Sprache des Systems; die Tests erwarten Deutsch
export LC_ALL=de_DE.UTF-8
cd "$(dirname "$0")"
B=${OMEGA_BIN_DIR:-../../target/debug}
mkdir -p run/logs1 run/logs2 run/gguf
rm -f run/test.db* run/pids
# proxy.toml entsteht aus proxy.base.toml; mit ldap.local.toml (nicht im Repo, etwa
#   [ldap]
#   server = "ldap.example.org"
#   base_dn = "dc=example,dc=org"
# ) melden sich die Tests über ein echtes Verzeichnis an und suchen dort Personen
if [ -f ldap.local.toml ]; then
  { sed 's/^registration = "local"/registration = "ldap"/' proxy.base.toml; echo; cat ldap.local.toml; } > proxy.toml
else
  cp proxy.base.toml proxy.toml
fi
CONFIG=proxy.toml
if [ "$1" = "--demo" ]; then
  # Im Demobetrieb ohne echtes Verzeichnis; dafür mit lokaler Registrierung
  # Die Proben der Auslastung bleiben länger, weil demo.sh gut zwölf Monate Verlauf anlegt;
  # unter dem Namen steht „Testumgebung“ (ui.subtitle)
  sed -e 's/^max_duration_secs = .*/max_duration_secs = 86400/' -e 's/^ready_secs = .*/ready_secs = 3600/' \
      -e '/^\[ldap\]/,/^$/d' -e 's/^registration = "ldap"/registration = "local"/' proxy.toml \
    | perl -pe 's/^\[ui\]\n/[ui]\nsubtitle = "Testumgebung"\n/; s/^\[dashboard\]\n/[dashboard]\nretention_days = 730\n/' \
    > run/demo.toml
  CONFIG=run/demo.toml
fi

# llama-server bekommt dieselben GGUF-Dateien wie Ollama
python3 -I - <<EOF
import json, os
home = os.path.expanduser("~/.ollama/models")
for name, out in [("smollm2/135m", "smollm2-135m"), ("qwen3/0.6b", "qwen3-0.6b")]:
    man = json.load(open(f"{home}/manifests/registry.ollama.ai/library/{name}"))
    digest = [l["digest"] for l in man["layers"] if l["mediaType"].endswith("model")][0].replace(":", "-")
    dst = f"run/gguf/{out}.gguf"
    if os.path.lexists(dst):
        os.remove(dst)
    os.symlink(f"{home}/blobs/{digest}", dst)
EOF

for i in 1 2 3; do
  # spark3 absichtlich ohne OLLAMA_KEEP_ALIVE: der Proxy soll das erkennen und korrigieren
  if [ $i = 3 ]; then KEEP=""; else KEEP="-1"; fi
  OLLAMA_HOST=127.0.0.1:1144$i OLLAMA_KEEP_ALIVE=$KEEP OLLAMA_MAX_LOADED_MODELS=4 nohup ollama serve > run/ollama$i.log 2>&1 &
  echo "ollama$i $!" >> run/pids
done
llama-server --models-dir run/gguf --no-models-autoload --models-max 4 --port 8181 > run/llama.log 2>&1 &
echo "llama $!" >> run/pids
$B/omega-agent -c agent1.toml > run/agent1.log 2>&1 &
echo "agent1 $!" >> run/pids
$B/omega-agent -c agent2.toml > run/agent2.log 2>&1 &
echo "agent2 $!" >> run/pids
# Warten, bis die Engines antworten (höchstens 30 s), statt fest zu schlafen
for url in http://127.0.0.1:11441/api/version http://127.0.0.1:11442/api/version http://127.0.0.1:11443/api/version http://127.0.0.1:8181/models; do
  for _ in $(seq 60); do curl -sf -o /dev/null "$url" && break; sleep 0.5; done
done
$B/omega-proxy -c proxy.toml --as admin key create test | awk '{print $NF}' > run/key.txt
$B/omega-proxy -c $CONFIG serve > run/proxy.log 2>&1 &
echo "proxy $!" >> run/pids
sleep 2
echo "gestartet: $(tr '\n' ' ' < run/pids)"
