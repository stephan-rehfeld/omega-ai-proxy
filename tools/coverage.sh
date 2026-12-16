#!/bin/bash
# Misst die Testabdeckung des Rust-Codes: Unit-Tests (cargo test), Systemtests (tests/multispark,
# dazu demo.sh, ui_test.py und der Rendertest in tests/ui) und beides zusammen.
#
#   tools/coverage.sh                    # alles
#   tools/coverage.sh unit               # nur cargo test
#   tools/coverage.sh system             # nur die Systemtests
#   tools/coverage.sh system quota api   # nur diese Systemtests (Namen ohne _test.py); ergänzt
#                                        # die Profile des letzten vollen Laufs
#   tools/coverage.sh report             # nur neu auswerten
#
# Voraussetzungen: cargo-llvm-cov (für die Umgebung und llvm-tools), für die Systemtests dieselben
# wie in tests/multispark/README.md. Der instrumentierte Build liegt in target/coverage/build,
# target/debug bleibt unberührt. Ergebnis: Tabelle auf der Konsole, nicht abgedeckte Zeilen in
# target/coverage/uncovered-{unit,system,all}.txt, HTML in target/coverage/html.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
OUT=$ROOT/target/coverage
export CARGO_TARGET_DIR=$OUT/build
MODE=${1:-all}
[ $# -gt 0 ] && shift
NAMED=${*:-}
SYSTEM_TESTS=${NAMED:-multi pin schedule quota accounts recording api uncensored openai_api metrics gdpr pool directory init auth routing english}

TOOLS=$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin
[ -x "$TOOLS/llvm-profdata" ] || { echo "llvm-tools fehlen: rustup component add llvm-tools" >&2; exit 1; }

instrument() {
  # Nur die Umgebung von cargo-llvm-cov (RUSTC_WRAPPER, RUSTFLAGS); Ablage und Profile bestimmen wir
  eval "$(cargo llvm-cov show-env --sh 2>/dev/null | grep -v -e CARGO_LLVM_COV_TARGET_DIR -e CARGO_LLVM_COV_BUILD_DIR -e LLVM_PROFILE_FILE)"
  export CARGO_TARGET_DIR=$OUT/build
}

run_unit() {
  rm -rf "$OUT/prof/unit"; mkdir -p "$OUT/prof/unit"
  ( instrument
    export LLVM_PROFILE_FILE=$OUT/prof/unit/u-%p-%m.profraw
    cargo test --workspace
    cargo test --workspace --no-run --message-format=json 2>/dev/null \
      | python3 -I -c 'import sys, json
for l in sys.stdin:
    m = json.loads(l)
    if m.get("reason") == "compiler-artifact" and m.get("executable") and m["profile"]["test"]:
        print(m["executable"])' > "$OUT/testbins.txt" )
}

run_system() {
  # Ein Lauf mit einzelnen Tests ergänzt die Profile des letzten vollen Laufs
  [ -n "$NAMED" ] || rm -rf "$OUT/prof/system"
  mkdir -p "$OUT/prof/system" "$OUT/logs"
  ( instrument
    cargo build --workspace
    export LLVM_PROFILE_FILE=$OUT/prof/system/s-%p-%m.profraw
    export OMEGA_BIN_DIR=$CARGO_TARGET_DIR/debug
    cd tests/multispark
    trap './stop.sh > /dev/null 2>&1 || true' EXIT
    failed=""
    for t in $SYSTEM_TESTS; do
      [ "$t" = ui ] && continue
      ./start.sh > /dev/null 2>&1
      if python3 "${t}_test.py" > "$OUT/logs/$t.log" 2>&1; then r=ok; else r=FEHLER; failed="$failed $t"; fi
      echo "system $t: $r ($(tail -1 "$OUT/logs/$t.log"))"
      ./stop.sh > /dev/null 2>&1; sleep 2
    done
    # Oberfläche nur im vollen Lauf oder ausdrücklich mit dem Namen ui
    if [ -z "$NAMED" ] || [[ " $NAMED " == *" ui "* ]]; then
      ./start.sh --demo > /dev/null 2>&1
      ./demo.sh > "$OUT/logs/demo.log" 2>&1 && echo "system demo: ok" || { echo "system demo: FEHLER"; failed="$failed demo"; }
      python3 ui_test.py > "$OUT/logs/ui.log" 2>&1 && echo "system ui: ok" || { echo "system ui: FEHLER"; failed="$failed ui"; }
      if [ -d ../ui/node_modules ]; then
        (cd ../ui && npm test > "$OUT/logs/render.log" 2>&1) && echo "system render: ok" || { echo "system render: FEHLER"; failed="$failed render"; }
      else
        echo "system render: übersprungen (cd tests/ui && npm install)"
      fi
      ./stop.sh > /dev/null 2>&1
    fi
    [ -z "$failed" ] || echo "fehlgeschlagen:$failed (Logs in $OUT/logs)" )
}

report() {
  local objects=("$CARGO_TARGET_DIR/debug/omega-proxy" -object "$CARGO_TARGET_DIR/debug/omega-agent")
  if [ -f "$OUT/testbins.txt" ]; then
    while read -r b; do objects+=(-object "$b"); done < "$OUT/testbins.txt"
  fi
  local ignore='-ignore-filename-regex=(/\.cargo/|/rustc/|/\.rustup/|/target/)'
  local kinds=()
  for k in unit system; do
    if compgen -G "$OUT/prof/$k/*.profraw" > /dev/null; then
      "$TOOLS/llvm-profdata" merge -sparse "$OUT"/prof/$k/*.profraw -o "$OUT/$k.profdata"
      kinds+=("$k")
    fi
  done
  [ ${#kinds[@]} -gt 0 ] || { echo "keine Profile; erst messen" >&2; exit 1; }
  local all=()
  for k in "${kinds[@]}"; do all+=("$OUT"/prof/$k/*.profraw); done
  "$TOOLS/llvm-profdata" merge -sparse "${all[@]}" -o "$OUT/all.profdata"
  for k in "${kinds[@]}" all; do
    "$TOOLS/llvm-cov" export -format=lcov "${objects[@]}" -instr-profile="$OUT/$k.profdata" "$ignore" > "$OUT/$k.lcov"
  done
  "$TOOLS/llvm-cov" show -format=html -output-dir="$OUT/html" "${objects[@]}" \
    -instr-profile="$OUT/all.profdata" "$ignore" > /dev/null
  python3 -I tools/coverage_report.py "$OUT" "$ROOT"
}

case $MODE in
  all) run_unit; run_system; report ;;
  unit) run_unit; report ;;
  system) run_system; report ;;
  report) report ;;
  *) echo "unbekannt: $MODE (all, unit, system, report)" >&2; exit 1 ;;
esac
