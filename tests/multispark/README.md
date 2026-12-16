# Test mit drei simulierten Sparks

Prüft Speicherverwaltung und Scheduling über mehrere Rechner, lokal und ohne GPU.

| Spark | Budget | Engines |
|---|---|---|
| spark1 | 1200 MB | Ollama :11441, llama-server :8181, Agent :9201 mit vLLM `qwen2.5-0.5b`, `smollm2-360m` |
| spark2 | 1000 MB | Ollama :11442, Agent :9202 mit vLLM `qwen2.5-0.5b` |
| spark3 | 800 MB | Ollama :11443 |

`start.sh` erzeugt `proxy.toml` aus `proxy.base.toml`. Mit einer Datei `ldap.local.toml`
(nicht im Repo) mit einem Abschnitt `[ldap]` melden sich die Tests über dieses Verzeichnis an
und suchen dort Personen; ohne sie gilt die lokale Registrierung, und der Test, der eine im
Verzeichnis fehlende Person erwartet, entfällt.

vLLM wird durch `tools/fake_vllm.py` ersetzt. Ein Monitor fragt während des ganzen Tests alle
150 ms die Engines selbst ab und prüft, dass kein Spark je mehr als sein Budget belegt.

```sh
ollama pull smollm2:135m && ollama pull qwen3:0.6b   # einmalig
cargo build
tests/multispark/start.sh
(cd tests/multispark && python3 multi_test.py)
tests/multispark/stop.sh

# Zeitplan; vor jedem Test stop.sh und start.sh, damit die Datenbank leer ist
(cd tests/multispark && python3 pin_test.py)
(cd tests/multispark && python3 schedule_test.py)
(cd tests/multispark && python3 quota_test.py)
(cd tests/multispark && python3 accounts_test.py)
(cd tests/multispark && python3 recording_test.py)
(cd tests/multispark && python3 api_test.py)
(cd tests/multispark && python3 uncensored_test.py)
(cd tests/multispark && python3 openai_api_test.py)
(cd tests/multispark && python3 metrics_test.py)
(cd tests/multispark && python3 gdpr_test.py)
(cd tests/multispark && python3 pool_test.py)
(cd tests/multispark && python3 directory_test.py)
(cd tests/multispark && python3 init_test.py)   # braucht start.sh nicht
(cd tests/multispark && python3 auth_test.py)
(cd tests/multispark && python3 routing_test.py)
(cd tests/multispark && python3 english_test.py)
```

Alle Tests auf einmal mit Messung der Testabdeckung: `tools/coverage.sh` (siehe dort).

Szenarien: parallele Ladevorgänge auf verschiedenen Sparks, Wahl des Sparks (geladen, dann
meisten freien Platz, dann Verdrängung), Verdrängung auf einem Spark, Last mit 48 zufälligen
Anfragen, Ausfall einer Ollama-Instanz, Ausfall eines Agenten.

`pin_test.py` prüft das Pinnen: Ablehnung unbekannter, mehrdeutiger und nicht passender Pins,
Laden ohne Anfrage (dauerhaft und wöchentlich), kein Verdrängen gepinnter Modelle, Laden vor
Beginn eines Zeitraums und Freigabe nach dessen Ende, Entfernen von Pins.

`schedule_test.py` prüft exklusive Nutzung und Modellzeitfenster: Abweisung anderer Keys bzw.
Modelle mit Ende und Anlass, Super-Keys, Ablehnung überschneidender Einträge und nicht
verfügbarer Pins, Ende nach Ablauf und ein wöchentliches Fenster über Mitternacht.

`quota_test.py` prüft die Kontingente: Grenzen für Anfragen und Token, Übereinstimmung der
Zähler mit den Einzeleinträgen (auch gestreamt), gleichzeitige Anfragen gegen eine Grenze,
Rückbuchung, Modelle, Gültigkeit und Nutzungszeiten, Löschen alter Metadaten und Super-Keys, die
gepinnte Modelle verdrängen.

`accounts_test.py` prüft Benutzer, Gruppen und Rollen: was User, Lecturer und Administratoren
dürfen und was nicht, Gruppenkontingente je Mitglied, Verlust des Kontingents beim Verlassen der
Gruppe, Mitgliedschaft vor der Registrierung, Sichtbarkeit und Widerruf von Keys, Sperren und
Deaktivieren, exklusive Nutzung für eine Gruppe und das Audit-Log mit Handelnden.

`recording_test.py` prüft die Token-Zählung der eigenen Endpunkte von llama-server, Abbrüche
(Anfrage zählt, als Ausgabe die schon gestreamten Stücke) und die Aufzeichnung für Debugging: nur für eigene Keys,
Verschlüsselung in der Datenbank, zusammengesetzte Streams, Größengrenze, Benachrichtigung ohne
Inhalte, Download nur durch den Inhaber, Löschen nach Download, Stoppen, Höchstdauer und Ablauf
der Bereitstellung.

`api_test.py` prüft die Verwaltungs-API (Sitzungen, Rechte als 401/403/404, Gruppen, Kontingente,
Keys, Zeitplan, Aufzeichnungen), die Modelllisten je Key (Kontingent, Zeitfenster, exklusiv,
Super-Key), die Dashboard-Daten (auch der Zeitplan des öffentlichen Dashboards ohne Namen von
Personen) und die Einstellungen der Engines (Ollama auf spark3 läuft absichtlich ohne
`OLLAMA_KEEP_ALIVE`, der Proxy korrigiert und meldet das).

`uncensored_test.py` prüft die uncensored Modelle: Markieren (nur Administratoren), Erlaubnis für
Lecturer, uncensored Kontingente nur mit Grund und nur mit uncensored Modellen, Sichtbarkeit der
Modelle je Rolle, uncensored Keys mit Bestätigung durch die Authenticator-App, Mail und
Audit-Log, die Trennung normaler und uncensored Keys bei Anfragen, `/api/show` und Modelllisten,
Super-Keys, den Entzug der Erlaubnis und den öffentlichen Zeitplan ohne uncensored Modelle. Mit
`OMEGA_URL`, `OMEGA_CONFIG` und `OMEGA_BIN` läuft er auch gegen einen anderen Proxy.

`directory_test.py` prüft Verzeichnis und Mailversand gegen die Attrappen `tools/fake_ldap.py` und
`tools/fake_smtp.py` (braucht `openssl` für ein Testzertifikat) mit einem eigenen Proxy auf :8010:
`ldap find/search/login/reconcile` über StartTLS, LDAPS und unverschlüsselt, Fehler des Servers,
Anmeldung und Registrierung über das Verzeichnis, Suche nach Personen, Anmeldelink per Mail,
Wiederholung bei Fehlern des SMTP-Servers und den Abgleich (automatisch nach 60 s und von Hand,
mit Wiederaktivierung und Schutz vor unplausiblen Antworten).

`init_test.py` prüft die Einrichtung mit `omega-proxy init` und `omega-agent init`: ohne Terminal
mit `--set`/`--yes` für jeden Einsatz, interaktiv über ein Pseudo-Terminal (Fehleingaben,
verdeckte Passwörter, Testmail, Verbindungstest zum Verzeichnis), Ersetzen vorhandener Dateien,
Englisch und mehrere Grafikkarten (falsches `nvidia-smi`). Engines und Agenten sind Attrappen auf
eigenen Ports, die die Einrichtung über `OMEGA_TEST_*` statt der üblichen Adressen abfragt.

`auth_test.py` prüft die Anmeldung mit einem eigenen Proxy auf :8020: Registrierung mit Bestätigung
per Mail, Pflicht zum Einrichten, Authenticator-App, Wiederherstellungscodes und Passkeys (mit dem
Software-Authenticator `passkey.py`, der wie ein Browser antwortet), Zurücksetzen durch
Administratoren, eigene Einstellungen, Sperren nach Fehlversuchen und die Varianten von
`[auth]` (mit und ohne Passwort, ohne Registrierung, nicht angebotene Verfahren).
`uncensored_test.py` bestätigt einen uncensored Key außerdem mit Passkey.

`routing_test.py` prüft die Schutzregeln beim Weiterleiten: gesperrte Verwaltungs- und
Ladeendpunkte (auch kodiert), Pfade mit `..`, `//` oder `\`, Methoden, Feldnamen in anderer
Schreibung, fehlendes Modell, Ladeoptionen und Slots, Modelle einzeln über `/v1/models/…`,
vLLM ohne Modell und Modelllisten, wenn ein Rechner nicht antwortet.

`english_test.py` lässt die wichtigsten Abläufe einmal auf Englisch laufen (die übrigen Tests
prüfen deutsche Meldungen): eigener Proxy mit `language = "en"` auf :8030 und eigener Agent auf
:9230, die Befehle der Kommandozeile samt Fehlermeldungen, Laden und Verdrängen, Pool, Start und
Ende. Geprüft wird, dass in Ausgaben und Logs keine deutschen Wörter stehen. Der Proxy aus
`start.sh` wird dafür beendet.
