# Mitarbeiten / Contributing

[Deutsch](#deutsch) · [English](#english)

## Deutsch

Danke, dass du mithelfen willst! Fehlerberichte, Verbesserungen an Doku und Code sind willkommen.
Sicherheitslücken bitte nicht als Issue, sondern wie in [SECURITY.md](SECURITY.md) beschrieben
melden.

### Sprache

- Code-Kommentare, Doku und Commit-Nachrichten sind auf **Deutsch**. Issues und Pull Requests
  dürfen auch auf Englisch sein.
- Texte, die Nutzer sehen (Oberfläche, Fehlermeldungen, Mails, DSGVO-Auskunft), stehen nie im
  Code, sondern in `proxy/lang/de.json` und `proxy/lang/en.json`, siehe unten.

### Einrichten und bauen

```sh
cargo build                 # Rust, Edition 2024, aktuelles Stable
cargo test                  # Unit-Tests; die Agent-Tests starten echte Prozesse (sh, sleep, python3)
```

Die Integrationstests in `tests/multispark` simulieren drei Rechner auf einem und brauchen
`ollama` und `llama-server` mit den Modellen `smollm2:135m` und `qwen3:0.6b`
(siehe [tests/multispark/README.md](tests/multispark/README.md)). Der Rendertest der Oberfläche
läuft gegen die Demo-Umgebung:

```sh
tests/multispark/start.sh --demo && tests/multispark/demo.sh
cd tests/ui && npm install && npm test
```

`tools/coverage.sh` lässt Unit- und Systemtests mit instrumentierten Binaries laufen und zeigt die
Abdeckung je Datei für Unit, System und beides zusammen; die nicht abgedeckten Zeilen stehen danach
in `target/coverage/uncovered-*.txt`, ein HTML-Bericht in `target/coverage/html`. Braucht
`cargo install cargo-llvm-cov` und dieselben Voraussetzungen wie die Systemtests; der volle Lauf
dauert gut eine halbe Stunde, `tools/coverage.sh system api auth` nur die genannten Tests.
Zeilen mit `l!(` in einem `tracing`-Makro zählt llvm-cov als nicht ausgeführt, auch wenn sie
laufen; sie sind keine Lücke.

### Vor einem Pull Request

- `cargo fmt` und `cargo clippy --all-targets` ohne Warnungen.
- `cargo test` grün; neue Logik bekommt Tests, Fehlerbehebungen einen Test, der den Fehler
  vorher gezeigt hätte.
- Die Integrationstests, die deine Änderung berühren (Scheduler: `multi_test.py`, Konten:
  `accounts_test.py`, Kontingente: `quota_test.py` …).
- Bei Änderungen am Scheduler, am Abgleich oder am Pool: prüfen, ob das TLA+-Modell in `tla/`
  noch passt, und es gegebenenfalls anpassen.
- Doku nachziehen: `docs/handbuch.md` und `docs/handbook.md`, `config.example.toml` und
  `config.example.de.toml`, bei Bedarf `README.md`, `examples/` (mit `examples/de/`), die
  beiden `agent.example*.toml` und die Paket-Konfigurationen in `packaging/` (Englisch, dazu
  `*.de.toml`).

### Regeln, die der Code einhält

- **Texte:** Jeder Schlüssel steht in allen Sprachdateien mit denselben Platzhaltern (ein Test
  prüft das). Texte, die an einer Hochschule anders heißen, bekommen in
  `proxy/lang/<sprache>.university.json` eine zweite Fassung; dort stehen nur Schlüssel, die es
  auch sonst gibt. Mailvorlagen liegen je Sprache in `proxy/mail/<sprache>/`. Texte für Log,
  Audit-Log und interne Fehler stehen mit `l!("deutsch", "english")` im Code, im Agenten ebenso.
- **Konfiguration:** Bestehende Konfigurationen müssen weiter laden. Veraltete Einstellungen
  bleiben erlaubt und werden übersetzt, statt einen Fehler zu werfen; widersprüchliche Angaben
  dagegen verhindern den Start mit einer klaren Meldung. Die Konfiguration des Debian-Pakets
  bleibt neutral (ein Test prüft das).
- **Datenbank:** Schemaänderungen gehen über `migrate()` in `proxy/src/db.rs` und funktionieren
  mit jeder älteren Datenbank.
- **Datenschutz:** Inhalte von Anfragen und Antworten werden nicht gespeichert (Ausnahme: die
  verschlüsselte Aufzeichnung auf Wunsch des Inhabers). Neue personenbezogene Daten gehören in die
  DSGVO-Auskunft und -Löschung (`proxy/src/gdpr.rs`). Metriken und das öffentliche Dashboard
  enthalten keine Personen.
- **Rechte:** Rechteprüfungen stehen in der Dienstschicht (`proxy/src/service.rs`,
  `proxy/src/accounts.rs`), damit Kommandozeile, Verwaltungs-API und Oberfläche dieselben Regeln
  nutzen.

### Commits

Eine Betreffzeile, die sagt, was sich ändert (etwa „Metriken für Prometheus unter /metrics“),
eine Leerzeile, dann ein kurzer Text, warum und mit welchen Folgen. Eine Änderung je Commit.

### Lizenz

Mit einem Beitrag stimmst du zu, dass er unter der [MIT-Lizenz](LICENSE) des Projekts steht.

## English

Thank you for wanting to help! Bug reports and improvements to documentation and code are
welcome. Please do not report security vulnerabilities as issues; follow
[SECURITY.md](SECURITY.md) instead.

### Language

- Code comments, documentation and commit messages are in **German**. Issues and pull requests
  may also be in English.
- Texts that users see (UI, error messages, mails, GDPR report) never live in the code but in
  `proxy/lang/de.json` and `proxy/lang/en.json`, see below.

### Setup and build

```sh
cargo build                 # Rust, edition 2024, current stable
cargo test                  # unit tests; the agent tests start real processes (sh, sleep, python3)
```

The integration tests in `tests/multispark` simulate three machines on one and need `ollama` and
`llama-server` with the models `smollm2:135m` and `qwen3:0.6b`
(see [tests/multispark/README.md](tests/multispark/README.md)). The UI render test runs against
the demo environment:

```sh
tests/multispark/start.sh --demo && tests/multispark/demo.sh
cd tests/ui && npm install && npm test
```

`tools/coverage.sh` runs unit and system tests with instrumented binaries and shows the coverage
per file for unit, system and both together; the uncovered lines are then in
`target/coverage/uncovered-*.txt`, an HTML report in `target/coverage/html`. Needs
`cargo install cargo-llvm-cov` and the same prerequisites as the system tests; the full run takes
a good half hour, `tools/coverage.sh system api auth` only the named tests.
Lines with `l!(` inside a `tracing` macro are counted as not executed by llvm-cov even when they
run; they are not a gap.

### Before a pull request

- `cargo fmt` and `cargo clippy --all-targets` without warnings.
- `cargo test` passes; new logic comes with tests, bug fixes with a test that would have shown
  the bug.
- The integration tests your change touches (scheduler: `multi_test.py`, accounts:
  `accounts_test.py`, quotas: `quota_test.py` …).
- For changes to the scheduler, reconciliation or pool: check whether the TLA+ model in `tla/`
  still fits, and update it if needed.
- Update the documentation: `docs/handbuch.md` and `docs/handbook.md`, `config.example.toml` and
  `config.example.de.toml`, and where needed `README.md`, `examples/` (with `examples/de/`), both
  `agent.example*.toml` and the package configurations in `packaging/` (English, plus
  `*.de.toml`).

### Rules the code follows

- **Texts:** every key exists in all language files with the same placeholders (a test checks
  this). Texts that differ at a university get a second version in
  `proxy/lang/<language>.university.json`, containing only keys that also exist otherwise. Mail
  templates live per language in `proxy/mail/<language>/`. Texts for the log, the audit log and
  internal errors are in the code with `l!("deutsch", "english")`, in the agent as well.
- **Configuration:** existing configurations must keep loading. Deprecated settings stay allowed
  and are translated instead of causing an error; contradictory settings prevent startup with a
  clear message. The Debian package configuration stays neutral (a test checks this).
- **Database:** schema changes go through `migrate()` in `proxy/src/db.rs` and work with every
  older database.
- **Privacy:** request and response contents are not stored (exception: the encrypted recording
  at the owner's request). New personal data belongs in the GDPR report and deletion
  (`proxy/src/gdpr.rs`). Metrics and the public dashboard contain no people.
- **Permissions:** permission checks live in the service layer (`proxy/src/service.rs`,
  `proxy/src/accounts.rs`) so that the command line, management API and UI share the same rules.

### Commits

A subject line saying what changes (for example “Metriken für Prometheus unter /metrics”), a
blank line, then a short text explaining why and with what consequences. One change per commit.

### License

By contributing, you agree that your contribution is licensed under the project's
[MIT license](LICENSE).
