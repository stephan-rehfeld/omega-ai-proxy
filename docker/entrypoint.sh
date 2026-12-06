#!/bin/sh
# Startet den Proxy im Container. Fehlt die Konfiguration, richtet omega-proxy init sie beim
# ersten Start ohne Rückfragen ein: Jede Variable OMEGA_INIT_<SCHLÜSSEL>=wert wird zu
# --set schlüssel=wert (Schlüssel wie bei omega-proxy init, etwa OMEGA_INIT_PUBLIC_URL,
# OMEGA_INIT_FIRST_ADMIN, OMEGA_INIT_DEPLOYMENT, OMEGA_INIT_OLLAMA_URL); für den Rest gelten die
# Vorschläge. OMEGA_TRUSTED_PROXIES (etwa "172.16.0.0/12") kommt als ui.trusted_proxies hinzu.
set -eu
ETC=${OMEGA_ETC:-/etc/omega}

first_start() {
  echo "omega-proxy: $ETC/config.toml fehlt / is missing, running omega-proxy init"
  # Vorgaben für den Container: Pfade wie im Paket, auf allen Adressen des Containers lauschen,
  # ein fester Name statt der zufälligen Container-ID; spätere --set gehen vor
  set -- --set paths=package --set listen=0.0.0.0:8000 --set machine=gpu1
  for var in $(env | sed -n 's/^OMEGA_INIT_\([A-Za-z0-9_]*\)=.*/\1/p'); do
    key=$(echo "$var" | tr 'A-Z' 'a-z')
    eval "value=\${OMEGA_INIT_$var}"
    set -- "$@" --set "$key=$value"
  done
  out=$(mktemp -d)
  # init schreibt erst in ein eigenes Verzeichnis: an Ort und Stelle wollte es als Nicht-Root
  # Besitzer setzen. Seine "nächsten Schritte" gelten für das Debian-Paket, nicht hier.
  if ! omega-proxy init --yes --output "$out" "$@" > "$out/init.log" 2>&1; then
    cat "$out/init.log" >&2
    exit 1
  fi
  awk '/^(Next steps|Nächste Schritte):/ {exit} {print}' "$out/init.log"
  rm "$out/init.log"
  if [ -n "${OMEGA_TRUSTED_PROXIES:-}" ]; then
    list=$(echo "$OMEGA_TRUSTED_PROXIES" | tr ',' '\n' | awk 'NF {printf "%s\"%s\"", n++ ? ", " : "", $1}')
    awk -v line="trusted_proxies = [$list]" '{print} /^\[ui\]$/ {print line}' "$out/config.toml" > "$out/config.new"
    # cat statt mv: die Datei behält ihre Rechte (nur für den Proxy lesbar)
    cat "$out/config.new" > "$out/config.toml"
    rm "$out/config.new"
  fi
  for f in "$out"/*; do mv "$f" "$ETC/"; done
  rmdir "$out"
  echo "omega-proxy: $ETC/config.toml written / geschrieben"
}

if [ "${1:-}" = "omega-proxy" ] && [ ! -f "$ETC/config.toml" ]; then
  first_start
fi
exec "$@"
