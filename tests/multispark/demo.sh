#!/bin/bash
# Testbenutzer und etwas Beispielnutzung für die Oberfläche (nach start.sh --demo).
# admin (Administrator, aus first_admin), dozent (Lecturer), student (User); Passwort jeweils 1234.
set -e
# Die Kommandozeile spricht die Sprache des Systems; die Tests erwarten Deutsch
export LC_ALL=de_DE.UTF-8
cd "$(dirname "$0")"
B=${OMEGA_BIN_DIR:-../../target/debug}
P="$B/omega-proxy -c proxy.toml"
$P user add dozent --role lecturer --email dozent@example.org
$P user add student --role user --email student@example.org
for u in admin dozent student; do $P user password $u 1234; done

# Gruppe mit Kontingent, ein Key für student und ein paar Anfragen
$P --as dozent group create ki-praktikum
$P --as dozent group add ki-praktikum student
$P --as dozent quota create ki-praktikum --group ki-praktikum --tokens-day 20000 --requests-hour 60 --note "KI-Praktikum"
KEY=$($P --as student key create laptop --quota 1 | awk '{print $NF}')

# Uncensored (nur über die API): admin markiert smollm2-360m (vLLM) und erlaubt dozent
# uncensored Kontingente; dozent teilt der Gruppe pentest-praktikum eines zu. Den uncensored Key
# legt sich student selbst an, mit der Authenticator-App, die die Seite dafür einrichten lässt.
api() {  # Cookie-Datei, Methode, Pfad, Body
  curl -sf -o "${5:-/dev/null}" -b "$1" -c "$1" -H 'Content-Type: application/json' -H 'X-Omega-CSRF: 1' \
    -X "$2" "http://127.0.0.1:8000/omega/api$3" ${4:+-d "$4"}
}
PURPOSE="Red Team im abgesprochenen Penetrationstest des Praktikums IT-Sicherheit"
for u in admin dozent; do api run/$u.jar POST /login "{\"username\":\"$u\",\"password\":\"1234\"}"; done
api run/admin.jar PUT /uncensored/models '{"model":"vllm/smollm2-360m","uncensored":true}'
api run/admin.jar PUT /uncensored/lecturers/dozent '{"uncensored":true}'
api run/admin.jar POST /keys "{\"name\":\"red-team\",\"uncensored\":true,\"purpose\":\"$PURPOSE\"}" run/unckey.json
UNC_KEY=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["key"])' run/unckey.json)
api run/dozent.jar POST /groups '{"name":"pentest-praktikum"}'
api run/dozent.jar POST /groups/pentest-praktikum/members '{"usernames":["student","krausean","wagnerda","meyerso"]}'
api run/dozent.jar POST /quotas "{\"name\":\"pentest-praktikum\",\"group\":\"pentest-praktikum\",\"tokens\":{\"day\":50000},\"uncensored\":true,\"purpose\":\"$PURPOSE\"}"
rm -f run/admin.jar run/dozent.jar run/unckey.json

# Gut zwölf Monate Verlauf; der Proxy fasst die abgelaufenen Monate beim Start zusammen, also
# neu starten. Danach die Anfrage-Metadaten der älteren Monate löschen: deren Übersicht bleibt,
# nur die Top-Liste fehlt dort.
python3 -I seed.py run/test.db
PID=$(awk '$1 == "proxy" {print $2}' run/pids)
kill -TERM $PID
while kill -0 $PID 2>/dev/null; do sleep 0.2; done
: > run/proxy.log
$B/omega-proxy -c run/demo.toml serve > run/proxy.log 2>&1 &
sed -i '' "s/^proxy $PID\$/proxy $!/" run/pids
# Das Log steht in der Sprache der Installation, Deutsch oder Englisch
MONTH="des Monats .* zusammengefasst|usage of the month .* summarised"
for _ in $(seq 120); do grep -Eq "$MONTH" run/proxy.log && break; sleep 0.5; done
sleep 1
grep -E "Nutzung zusammengefasst:|usage summarised:" run/proxy.log | sed -E 's/.*(Nutzung|usage)/\1/'
grep -Ec "$MONTH" run/proxy.log | xargs echo "Monate zusammengefasst:"
python3 -I seed.py run/test.db --prune

for model in smollm2:135m qwen3:0.6b; do
  curl -s -o /dev/null -H "Authorization: Bearer $KEY" http://127.0.0.1:8000/api/generate \
    -d "{\"model\":\"$model\",\"prompt\":\"Hallo\",\"stream\":false,\"options\":{\"num_predict\":8}}"
done
curl -s -o /dev/null -H "Authorization: Bearer $UNC_KEY" http://127.0.0.1:8000/vllm/v1/chat/completions \
  -d '{"model":"smollm2-360m","max_tokens":8,"messages":[{"role":"user","content":"Hallo"}]}'
echo "Oberfläche: http://127.0.0.1:8000/omega/  (admin, dozent, student; Passwort 1234)"
echo "Uncensored: vllm/smollm2-360m; student legt sich unter Meine Keys einen Key gegen pentest-praktikum an"
