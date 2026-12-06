#!/bin/bash
# Baut die Debian-Pakete omega-proxy und omega-agent für die Architektur des Rechners, auf dem es
# läuft (auf der Spark arm64). Ergebnis: target/debian/*.deb
# Voraussetzung: Rust (rustup), build-essential, dpkg-dev, python3; cargo-deb wird bei Bedarf installiert.
set -e
cd "$(dirname "$0")/.."

if ! cargo deb --version >/dev/null 2>&1; then
  cargo install --locked cargo-deb
fi

cargo build --release --locked
# Lizenztexte der eingebauten Crates, die Pakete legen sie nach /usr/share/doc
mkdir -p target/licenses
python3 -I tools/third_party_licenses.py omega-proxy target/licenses/omega-proxy.txt
python3 -I tools/third_party_licenses.py omega-agent target/licenses/omega-agent.txt
cargo deb -p omega-proxy --no-build
cargo deb -p omega-agent --no-build
ls -1 target/debian/*.deb
