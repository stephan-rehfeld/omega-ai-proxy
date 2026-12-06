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
```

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
(Anfrage zählt, Token nicht) und die Aufzeichnung für Debugging: nur für eigene Keys,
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
