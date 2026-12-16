# Changelog

Every release has a section `## X.Y.Z`; `tools/release.sh` and the release workflow take the
release notes from it. English first, German below.

## 1.3.4

### English

- Public dashboard: the utilisation view now lists the loaded models per machine by name, as on
  the status page, each with a traffic light: red while in use or loading, yellow if used in the
  last 5 minutes, green otherwise. If you just want to try something, pick a loaded model instead
  of making the proxy load another one and possibly displace a model someone is using. Uncensored
  models appear without a name.

### Deutsch

- Öffentliches Dashboard: Die Auslastung zeigt je Rechner die geladenen Modelle mit Namen, wie
  auf der Statusseite, jeweils mit einer Ampel: rot, solange es genutzt oder geladen wird, gelb,
  wenn es in den letzten 5 Minuten genutzt wurde, sonst grün. Wer nur etwas ausprobieren will,
  nimmt ein geladenes Modell, statt den Proxy ein anderes laden zu lassen, das womöglich ein
  gerade genutztes verdrängt. Uncensored Modelle erscheinen ohne Namen.

## 1.3.2

### English

- Model catalog: new output "relevance" for rerankers. The agent now also reports the task a vLLM
  instance is started with (`--task score` …), and the proxy recognises rerankers by it or by a
  `…ForSequenceClassification` architecture; previously they appeared as embedding or text
  models. The model list under "Endpoints" can be filtered for rerankers.

### Deutsch

- Modellkatalog: neue Ausgabe „Relevanz“ für Reranker. Der Agent meldet jetzt auch, als was eine
  vLLM-Instanz startet (`--task score` …), und der Proxy erkennt Reranker daran oder an einer
  Architektur `…ForSequenceClassification`; bisher erschienen sie als Embedding- oder
  Text-Modelle. Die Modellliste unter „Endpunkte“ lässt sich nach Rerankern filtern.

## 1.3.1

### English

- New administration page "Model catalog": for every model, what it understands as input (text,
  image, video, audio), what it produces (text, embedding, image, audio) and a short purpose per
  language, edited in a dialog. The engines suggest the modalities (Ollama via `/api/show`,
  llama.cpp via `/props` while the model is loaded, vLLM via the agent, which reads the model's
  `config.json`); administrators can override them. The model list under "Endpoints" on the API
  keys page shows them as icons with the purpose and can be filtered; `/openai-api/v1/models`
  returns them as `architecture` and `description`. Update the agent too, otherwise vLLM models
  stay "unknown" until set by hand.
- `omega-proxy ldap reconcile` compares the accounts with the directory right away instead of
  waiting for the daily run.
- The handbook now describes correctly that the comparison reactivates accounts it deactivated
  itself once the person is back in the directory.
- `omega-proxy init` asks for the port of the LDAP server (key `ldap_port`; empty: 389 or 636).
- `omega-agent init`: corrected German wording of the firewall hint.
- `omega-proxy init` and `omega-agent init`: `--set replace=yes` applies to every existing file,
  not only the first; a second run no longer stops halfway with some files replaced.
- With an IP address in `ui.public_url` (such as `http://127.0.0.1:8000`) and without passkeys
  the proxy starts again; `omega-proxy init` offers passkeys without HTTPS only for `localhost`,
  since passkeys need a host name.
- English installations: `omega-proxy engines` and the error about too little memory on the cards
  of a vLLM instance no longer contain German text, nor does the agent's message about
  missing cards.
- `tools/coverage.sh` measures the test coverage of unit and system tests; new system tests for
  the directory (LDAP), mail, both setup wizards, sign-in with passkeys, the forwarding rules and
  the English output, plus many unit tests.
- If a request is rejected after its waiting time because the model never fits, not even on an
  empty machine (its memory plus `min_free_mb` exceeds the machine, or its share per card exceeds
  one of the cards of a vLLM instance), the proxy writes `model.too_large` to the audit log and a
  warning to its journal. Previously only the client saw the error, often not even that when a
  reverse proxy gave up earlier.
- Long lists in the web interface are split into pages you can click through (50 entries per
  page): users, all keys, own keys, recordings, sessions, groups, quotas, group members, usage per
  person, schedule entries, lecturers on the Uncensored page and the mail outbox. The audit log
  is now paged by the server (100 entries per page) and its search covers the whole log instead
  of only the last 1000 entries; `GET /audit` accepts `offset` and `q` for this.

### Deutsch

- Neue Seite „Modellkatalog“ in der Administration: je Modell, was es als Eingabe versteht (Text,
  Bild, Video, Audio), was es erzeugt (Text, Embedding, Bild, Audio) und ein kurzer Einsatzzweck
  je Sprache, bearbeitet in einem Dialog. Die Engines schlagen die Modalitäten vor (Ollama über
  `/api/show`, llama.cpp über `/props`, solange das Modell geladen ist, vLLM über den Agenten, der
  die `config.json` des Modells liest); Administratoren können sie überschreiben. Die Modellliste
  unter „Endpunkte“ auf der Seite API-Keys zeigt sie als Icons mit dem Einsatzzweck und lässt sich
  filtern; `/openai-api/v1/models` liefert sie als `architecture` und `description`. Den Agenten
  mit aktualisieren, sonst bleiben vLLM-Modelle „unbekannt“, bis sie jemand von Hand einträgt.
- `omega-proxy ldap reconcile` gleicht die Konten sofort mit dem Verzeichnis ab, statt auf den
  täglichen Lauf zu warten.
- Das Handbuch beschreibt jetzt richtig, dass der Abgleich Konten wieder aktiviert, die er selbst
  deaktiviert hat, sobald die Person wieder im Verzeichnis steht.
- `omega-proxy init` fragt nach dem Port des LDAP-Servers (Schlüssel `ldap_port`; leer: 389 bzw. 636).
- `omega-agent init`: Hinweis zur Firewall sprachlich korrigiert.
- `omega-proxy init` und `omega-agent init`: `--set ersetzen=j` gilt für jede vorhandene Datei,
  nicht nur die erste; ein zweiter Lauf bricht nicht mehr mit halb ersetzten Dateien ab.
- Mit einer IP-Adresse in `ui.public_url` (etwa `http://127.0.0.1:8000`) und ohne Passkeys startet
  der Proxy wieder; `omega-proxy init` bietet Passkeys ohne HTTPS nur für `localhost` an, denn
  Passkeys brauchen einen Rechnernamen.
- Englische Installationen: `omega-proxy engines` und die Meldung über zu wenig Speicher auf den
  Karten einer vLLM-Instanz enthalten keinen deutschen Text mehr, ebenso die Meldung des Agenten
  über fehlende Karten.
- `tools/coverage.sh` misst die Testabdeckung von Unit- und Systemtests; neue Systemtests für
  Verzeichnis (LDAP), Mail, beide Einrichtungsassistenten, Anmeldung mit Passkeys, die Regeln beim
  Weiterleiten und die englischen Ausgaben, dazu viele Unit-Tests.
- Wird eine Anfrage nach ihrer Wartezeit abgelehnt, weil das Modell nie passt, auch nicht auf einen
  leeren Rechner (sein Speicher samt `min_free_mb` übersteigt den Rechner, oder sein Teil je Karte
  eine Karte einer vLLM-Instanz), schreibt der Proxy `model.too_large` ins Audit-Log und eine
  Warnung ins Journal. Bisher sah nur der Client den Fehler, oft nicht einmal der, wenn ein
  Reverse-Proxy vorher aufgab.
- Lange Listen in der Oberfläche erscheinen seitenweise zum Durchblättern (50 Einträge je Seite):
  Benutzer, alle Keys, eigene Keys, Aufzeichnungen, Sitzungen, Gruppen, Kontingente,
  Gruppenmitglieder, Nutzung je Person, Einträge im Zeitplan, Lehrkräfte auf der Seite Uncensored
  und der Postausgang. Das Audit-Log blättert der Server (100 Einträge je Seite), und die Suche
  geht über das ganze Log statt nur über die letzten 1000 Einträge; dafür kennt `GET /audit` die
  Parameter `offset` und `q`.

## 1.3.0

First public release.

### English

**What it is:** a proxy in front of Ollama, llama.cpp (llama-server) and vLLM that turns one or
more GPU machines into an AI service for many people, with API keys, quotas, a schedule and
memory management that loads and unloads models by itself.

- One OpenAI-compatible API across all engines and machines (`/openai-api/v1`), plus the native
  Ollama, llama.cpp and vLLM endpoints.
- Memory management across machines and graphics cards: measured model sizes, eviction of unused
  models, waiting instead of overloading; NVIDIA, AMD, Apple Silicon and unified memory (DGX Spark).
- Quotas for groups and people, a schedule with pins, exclusive use, model windows and
  maintenance, super keys, uncensored models kept separate.
- Sign-in with passkey, authenticator app, link by mail or password; accounts through LDAP,
  self-registration or administrators.
- Web interface in English and German with dashboards and ready-made configurations for Open
  WebUI, Continue, Aider, opencode, LibreChat, Python and curl.
- Operations: audit log, Prometheus metrics, GDPR report and erasure, encrypted recordings for
  debugging, backup instructions.
- Setup wizards `omega-proxy init` and `omega-agent init`; Debian packages for amd64 and arm64;
  a Docker image of the proxy.

**Not yet tried on real hardware or systems:** the Docker image and `docker/compose.yml`, AMD
graphics cards, several GPUs per machine (also with one vLLM instance per card). Reports are
welcome.

### Deutsch

**Worum es geht:** ein Proxy vor Ollama, llama.cpp (llama-server) und vLLM, der einen oder
mehrere GPU-Rechner zu einem KI-Dienst für viele Menschen macht, mit API-Keys, Kontingenten,
Zeitplan und einer Speicherverwaltung, die Modelle selbst lädt und entlädt.

- Eine OpenAI-kompatible API über alle Engines und Rechner (`/openai-api/v1`), dazu die eigenen
  Endpunkte von Ollama, llama.cpp und vLLM.
- Speicherverwaltung über Rechner und Grafikkarten: gemessene Modellgrößen, Verdrängen
  ungenutzter Modelle, Warten statt Überladen; NVIDIA, AMD, Apple Silicon und Unified Memory
  (DGX Spark).
- Kontingente für Gruppen und Personen, Zeitplan mit Pins, exklusiver Nutzung, Modellzeitfenstern
  und Wartung, Super-Keys, uncensored Modelle getrennt.
- Anmeldung mit Passkey, Authenticator-App, Link per Mail oder Passwort; Konten über LDAP,
  Selbstregistrierung oder Administratoren.
- Weboberfläche auf Deutsch und Englisch mit Dashboards und fertigen Konfigurationen für Open
  WebUI, Continue, Aider, opencode, LibreChat, Python und curl.
- Betrieb: Audit-Log, Metriken für Prometheus, DSGVO-Auskunft und -Löschung, verschlüsselte
  Aufzeichnungen zum Debuggen, Anleitung zum Sichern.
- Assistenten `omega-proxy init` und `omega-agent init`; Debian-Pakete für amd64 und arm64; ein
  Docker-Image des Proxys.

**Noch nicht auf echter Hardware oder echten Systemen erprobt:** das Docker-Image und
`docker/compose.yml`, AMD-Grafikkarten, mehrere GPUs je Rechner (auch mit einer vLLM-Instanz je
Karte). Rückmeldungen sind willkommen.
