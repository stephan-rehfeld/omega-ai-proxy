# Omega AI Proxy – Handbuch

Alle Funktionen, Einstellungen und Schnittstellen im Einzelnen. Worum es geht und wie man in
wenigen Minuten startet, steht im [README](../README.md). Fertige Konfigurationen liegen in
[`examples/de/`](../examples/de/README.md). Eine englische Fassung ist das [Handbook](handbook.md).

Der Proxy umfasst:

- Ollama-API an der Wurzel, llama-server (Router-Modus) unter `/llamacpp` und vLLM unter
  `/vllm`, vollständig durchgereicht, mit Streaming. Bei vLLM leitet der Proxy anhand des
  Felds `model` an die Instanz des Modells weiter.
- Eine OpenAI-API über alle Engines unter `/openai-api/v1`: eine Basis-URL für Clients wie
  Open WebUI, Continue oder Aider; das Modell wählt die Engine.
- Benutzer, Gruppen und die Rollen User, Gruppenleiter (intern `lecturer`) und Administrator;
  Verwaltung in der Weboberfläche und über die Kommandozeile (`--as BENUTZER`).
- Einstellbare Anmeldung und Registrierung (`[auth]`, siehe [Anmeldung und Registrierung](#anmeldung-und-registrierung)):
  Passkey, Authenticator-App, Magic Link und Passwort einzeln zuschaltbar; neue Konten über das
  LDAP, selbst auf der Anmeldeseite (lokal, wahlweise mit Bestätigung per Mail) oder nur durch
  Administratoren.
- Anmeldung über ein Verzeichnis (`[ldap]`: Server, Port, Basis-DN, Filter, Dienstkonto,
  Verschlüsselung none/StartTLS/LDAPS); wer sich zum ersten Mal anmeldet, wird registriert. Beim
  Aufnehmen in Gruppen, Kontingente und den Zeitplan sucht man Personen im Verzeichnis; Namen, die
  dort fehlen, werden abgewiesen. `first_admin` ist immer Administrator.
- Anmeldung mit Passkey oder Authenticator-App (TOTP, mit QR-Code und Konfigurationsschlüssel),
  eingerichtet unter „Konto & Sicherheit“; jeder Code gilt nur einmal. Nach fünf falschen
  Passwörtern oder Codes (App, Wiederherstellung) sperrt das Konto für diese Wege; Passkey und
  Magic Link bleiben offen, denn sie lassen sich nicht raten, und sonst könnte jeder Fremde ein
  Konto aussperren. Nach fünfundzwanzig Fehlversuchen von einer Clientadresse (IPv6 je /64)
  sperrt auch diese (dahinter können ganze Netze sitzen); die Sperre beginnt bei einer Minute und
  verdoppelt sich mit jedem weiteren Versuch, für Konten bis sechs Stunden, für Adressen bis
  eine. Anmeldelinks gibt es je Konto höchstens einen pro Minute und je Adresse 60 in 15 Minuten.
  Administratoren setzen die Sperren nach Verlust des Geräts zurück.
  Passkeys sind an den Hostnamen aus `ui.public_url` gebunden.
- API-Keys (SQLite, nur als Hash gespeichert) mit Inhaber.
- Verbuchung der Nutzung als Metadaten (Key, Engine, Modell, Pfad, Status, Token, Dauer).
- Speicherverwaltung: Der Proxy lädt und entlädt Modelle selbst, misst ihren Speicher,
  verdrängt ungenutzte Modelle nach einer Mindestverweildauer, entlädt nie während laufender
  Anfragen und lässt Anfragen warten, bis ihr Modell geladen ist.
- Zeitplan mit Pins (Modelle garantiert im Speicher), exklusiver Nutzung und
  Modellzeitfenstern.
- Kontingente für Gruppen (je Mitglied) und Personen: Token und Anfragen je Stunde, Tag,
  Woche, Monat und insgesamt, Gültigkeit, Nutzungszeiten und Modelle; Zähler, die das Löschen
  alter Metadaten überstehen.
- Super-Keys, die unabhängig von Kontingenten, Zeitplan und Pins immer dürfen.
- Aufzeichnung für Debugging: die nächsten N Anfragen eines eigenen Keys, verschlüsselt, nur
  für den Inhaber abrufbar und danach gelöscht.
- Mails über einen SMTP-Server (`[mail]`, mit oder ohne Anmeldung): Anmeldung per Magic Link, Bestätigung der
  Registrierung, Hinweise bei Änderungen an der Anmeldung, beim Aufnehmen in Gruppen (ohne
  Konto als Einladung zur Registrierung) und bei neuen Kontingenten; Vorlagen zum Bearbeiten.
- Verwaltungs-API unter `/omega/api` mit Sitzungen; dieselben Abläufe und Rechte wie die
  Kommandozeile.
- Daten für die Dashboards: Auslastung je Rechner über die Zeit, Anfragen und Token je Stunde
  (öffentlich), Verbrauch je Key, Kontingent und Person (persönlich); für Administratoren
  Ladezeit, beantwortete Anfragen und generierte Token je Modell über 30 Tage; abgelaufene
  Monate bleiben als Monatsübersicht ohne Personen abrufbar.
- Modelllisten zeigen jedem Key nur die Modelle, die er gerade nutzen darf.
- Prüfung und Korrektur der Einstellungen der Engines, mit empfohlenen Werten je Rechner.
- Audit-Log mit dem Handelnden für Benutzer, Gruppen, Kontingente, Keys, den Zeitplan sowie
  Laden und Entladen von Modellen.
- `omega-agent`: meldet den belegten Speicher eines Rechners (NVIDIA, AMD, Unified Memory von
  Macs und DGX Spark, sonst `/proc/meminfo`; automatisch erkannt oder in `[memory]` eingestellt)
  und startet und stoppt im Auftrag des Proxys die vLLM-Instanzen.

## Bauen

```sh
cargo build --release
# target/release/omega-proxy, target/release/omega-agent
cargo test   # Unit-Tests; die Agent-Tests starten echte Prozesse (sh, sleep, python3)
```

## Einrichten

Am einfachsten mit dem Assistenten `omega-proxy init`. Er fragt im Terminal nach dem Einsatz
(Heimnetz, HTTPS mit Mail, Verzeichnis, Team), der Adresse, dem ersten Administrator, Mail bzw.
LDAP (mit Testmail und Testsuche) und Metriken, findet laufendes Ollama, llama-server und den
Agenten selbst und schreibt die Konfiguration. Vorher prüft er sie wie beim Start. Er spricht die
Sprache des Systems (Deutsch, wenn `LC_ALL`, `LC_MESSAGES` oder `LANG` mit `de` beginnt, sonst
Englisch) und schlägt sie als `language` vor.

- **Mit `sudo` und installiertem Paket** schreibt er nach `/etc/omega` (Besitzer `root:omega`,
  `0640`) und sichert eine vorhandene Konfiguration als `config.toml.bak-…`. Das Token des
  Agenten übernimmt er aus `/etc/omega/agent.env`; meldet der Agent mehrere Karten, fragt er,
  welche zählen, und setzt `[memory] gpus` in `agent.toml`.
- **Ohne `sudo`** weist er darauf hin und schreibt, wenn man fortfährt, ins aktuelle
  Verzeichnis (Geheimnisse nur für den eigenen Benutzer lesbar). Die Pfade in der Datei sind
  trotzdem die endgültigen; am Ende stehen die `sudo install …`-Befehle, die die Dateien mit
  Besitzer und Rechten an ihren Platz bringen, und das Löschen der Kopien. Ohne installiertes
  Paket fragt er, ob die Pfade für das Paket oder für den Betrieb aus dem Verzeichnis sein sollen.
- **Ohne Terminal** (Docker, Ansible) fragt er nicht: Jede Frage hat einen Schlüssel, die
  Antwort kommt mit `--set schlüssel=wert`, `--yes` nimmt für den Rest die Vorschläge, `--output`
  wählt das Verzeichnis. Fehlt eine Antwort, nennt die Meldung den Schlüssel. Schlüssel und
  Auswahlen gibt es auch auf Englisch (`deployment=homelab`, `memory_mb`, `paths=package` …).
  ```sh
  omega-proxy init --yes --set einsatz=heimnetz --set public_url=http://homelab.lan:8000 \
    --set first_admin=anna --set speicher_mb=24576
  ```
- vLLM-Instanzen richtet er nicht ein (siehe `agent.example.de.toml`).
- **Weitere Rechner** richtet `sudo omega-agent init` dort ein: Der Agent lauscht im Netz, das
  Token kommt aus `/etc/omega/agent.env` (ohne Paket wird eines erzeugt), bei mehreren Karten
  wird gewählt, welche zählen. Am Ende stehen der Abschnitt `[[nodes]]` für die Konfiguration des
  Proxys, der Hinweis, dass Ollama dafür im Netz lauschen muss, und die Firewall-Regeln (mit der
  Adresse des Proxys als `ufw`-Befehle). Dieselben Regeln für `sudo`, `--set`, `--yes` und
  `--output` wie beim Proxy.

Von Hand: Die Engines lauschen nur lokal; erreichbar ist allein der Proxy.

```sh
# Ollama: Entladen entscheidet der Proxy
sudo systemctl edit ollama
#   [Service]
#   Environment="OLLAMA_HOST=127.0.0.1:11434"
#   Environment="OLLAMA_KEEP_ALIVE=-1"
#   Environment="OLLAMA_MAX_LOADED_MODELS=4"

# llama-server im Router-Modus, Laden nur auf Anweisung des Proxys
llama-server --host 127.0.0.1 --port 8081 \
  --models-dir /srv/models/gguf --no-models-autoload --models-max 4

# Agent (vLLM-Instanzen stehen in agent.toml, siehe agent.example.de.toml)
cp agent.example.de.toml agent.toml
OMEGA_AGENT_TOKEN=geheim omega-agent -c agent.toml

# Proxy: eine Beispielkonfiguration aus examples/de/ (oder config.example.de.toml) anpassen;
# first_admin wird beim Start als Administrator angelegt
cp examples/de/homelab-passwort.toml config.toml
omega-proxy --as admin key create mein-key   # Key für den Administrator, auch ohne Oberfläche
omega-proxy serve
```

## Debian-Pakete

Gebaut wird auf dem Zielrechner selbst, für dessen Architektur (amd64 oder arm64). Voraussetzung sind Rust
(rustup), `build-essential` und `dpkg-dev`; `cargo-deb` installiert das Skript bei Bedarf.

```sh
packaging/build-deb.sh   # target/debian/omega-proxy_*.deb, omega-agent_*.deb
sudo apt install ./target/debian/omega-agent_*.deb ./target/debian/omega-proxy_*.deb
```

| | omega-proxy | omega-agent |
|---|---|---|
| Programm | `/usr/bin/omega-proxy` | `/usr/bin/omega-agent` |
| Konfiguration | `/etc/omega/config.toml` (root:omega, 0640) | `/etc/omega/agent.toml`, Token in `/etc/omega/agent.env` |
| Daten | `/var/lib/omega` (Datenbank, `recording.key`, Mailvorlagen in `mail/`) | Logs der vLLM-Instanzen in `/var/log/omega-agent` |
| Dienst | `omega-proxy.service`, Benutzer `omega` | `omega-agent.service`, Benutzer `omega-agent` in der Gruppe `docker` |

- Das Paket installiert eine neutrale, englisch kommentierte Konfiguration (die deutsche Fassung
  liegt unter `/usr/share/doc/omega-proxy/config.de.toml`, die des Agenten unter
  `/usr/share/doc/omega-agent/agent.de.toml`): hinter einem HTTPS-Reverse-Proxy, lokale
  Registrierung mit Passkey oder Authenticator-App, ohne Verzeichnis und Mail. Vor dem ersten
  Start `public_url`, Token und Engines anpassen oder sie durch eine der
  [Beispielkonfigurationen](../examples/de/README.md) ersetzen (im Paket unter
  `/usr/share/doc/omega-proxy/examples/de/`, Pfade dann absolut unter `/var/lib/omega`).
- Bei der ersten Installation legen die Pakete die Benutzer an und erzeugen den Token des Agenten,
  starten die Dienste aber nicht. Danach `sudo omega-proxy init` (trägt auch das Token des
  Agenten ein) und `sudo systemctl enable --now omega-agent omega-proxy`.
- Bei einem Update bleiben geänderte Konfigurationen erhalten (conffiles), laufende Dienste
  starten neu. Datenbank und Schlüssel bleiben auch bei `apt purge` liegen.
- Der Proxy lauscht nur auf `127.0.0.1:8000`; erreichbar ist er über einen HTTPS-Reverse-Proxy für
  `ui.public_url`, ohne den es weder Passkeys noch das Sitzungs-Cookie gibt. Die Sperre nach
  gescheiterten Anmeldungen zählt je Clientadresse; die nimmt der Proxy bei Verbindungen vom
  Loopback aus dem Eintrag ganz rechts in `X-Forwarded-For`. Der Reverse-Proxy muss die Adresse
  deshalb anhängen oder setzen, bei nginx:
  ```nginx
  proxy_set_header X-Real-IP $remote_addr;
  proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
  ```
  Ohne diese Zeilen haben alle Clients die Adresse `127.0.0.1`, und Fehlversuche eines Einzelnen
  sperren alle.
- Weitere Rechner brauchen nur `omega-agent` mit `listen = "0.0.0.0:9100"` und einen Eintrag unter
  `[[nodes]]` beim Proxy; beides bereitet `sudo omega-agent init` vor. Den Port dann per Firewall
  auf die Adresse des Proxys beschränken.
- Kommandozeile mit denselben Dateien wie der Dienst:
  `sudo -u omega omega-proxy -c /etc/omega/config.toml --as admin key list`.
- Logs: `journalctl -u omega-proxy -u omega-agent`.
- **Fertige Pakete:** Zu jedem Tag wie `v1.3.0` baut GitHub (`.github/workflows/release.yml`) die
  Pakete und Binaries für amd64 und arm64 auf Ubuntu 22.04; sie laufen auch auf Debian 12,
  Ubuntu 24.04 und DGX OS. Sie liegen mit `SHA256SUMS` am Release.

## Docker

Das Image `ghcr.io/stephan-rehfeld/omega-proxy` enthält nur den Proxy, für amd64 und arm64 (`Dockerfile`;
`docker build -t omega-proxy .` baut es lokal). Konfiguration und Daten liegen in den Volumes
`/etc/omega` und `/var/lib/omega`. `docker/compose.yml` startet es mit Ollama:

```sh
cd docker && docker compose up -d
docker compose logs proxy                     # Zusammenfassung der Einrichtung
docker compose exec ollama ollama pull qwen3:8b
```

- **Erster Start:** Fehlt `/etc/omega/config.toml`, richtet `omega-proxy init` sie ohne
  Rückfragen ein. Jede Variable `OMEGA_INIT_<SCHLÜSSEL>` wird zu `--set schlüssel=wert`, etwa
  `OMEGA_INIT_PUBLIC_URL`, `OMEGA_INIT_FIRST_ADMIN`, `OMEGA_INIT_DEPLOYMENT` (`homelab`, `https`,
  `ldap`, `team`), `OMEGA_INIT_OLLAMA_URL=http://ollama:11434` und `OMEGA_INIT_MEMORY_MB`. Der
  Proxy lauscht im Container auf `0.0.0.0:8000`. Danach gilt die Datei im Volume; Änderungen dort,
  dann `docker compose restart proxy`.
- **Hinter einem Reverse-Proxy** kommt dieser über das Docker-Netz, nicht über den Loopback. Damit
  die Sperre nach Fehlversuchen je Client zählt, `OMEGA_TRUSTED_PROXIES=172.16.0.0/12` setzen
  (wird zu `ui.trusted_proxies`) und den Port nur auf `127.0.0.1` veröffentlichen.
- **Kommandozeile:** `docker compose exec proxy omega-proxy -c /etc/omega/config.toml --as admin key list`.
- **Ohne Agent** muss der Speicher in der Konfiguration stehen (`OMEGA_INIT_MEMORY_MB`), und der
  Proxy misst Modelle über Ollama, das zu wenig meldet. Den Agenten mit vLLM-Instanzen besser
  nativ installieren (Debian-Paket); er braucht Zugriff auf Docker und die GPUs des Rechners und
  kommt beim Proxy unter `[[nodes]]` mit `agent = { url = "http://host.docker.internal:9100", … }`
  hinzu. Dafür lauscht er auf der Adresse der Docker-Brücke (`listen = "172.17.0.1:9100"`, siehe
  `ip addr show docker0`), nicht im ganzen Netz.
- **Ollama** ist im Compose-Netz nicht veröffentlicht, denn es prüft keine Keys. Für NVIDIA-GPUs
  den Abschnitt `deploy` in `docker/compose.yml` einkommentieren (NVIDIA Container Toolkit).

## Sichern und Wiederherstellen

Was ins Backup gehört, steht im [README](../README.md) (Schritt 8): die Datenbank, `/etc/omega`
und, getrennt davon, `recording.key`.

- **Datenbank:** Sie läuft im WAL-Modus; eine Kopie mit `cp` während des Betriebs kann
  unvollständig sein. `sqlite3 /var/lib/omega/omega.db ".backup '/pfad/omega.db'"` liefert im
  laufenden Betrieb eine stimmige Kopie, ebenso `VACUUM INTO '/pfad/omega.db'`.
- **Wiederherstellen:**
  ```sh
  sudo systemctl stop omega-proxy
  sudo rm -f /var/lib/omega/omega.db-wal /var/lib/omega/omega.db-shm
  sudo install -o omega -g omega -m 0600 omega.db /var/lib/omega/omega.db
  sudo install -o omega -g omega -m 0600 recording.key /var/lib/omega/recording.key
  sudo tar xzf etc-omega.tar.gz -C /     # config.toml bleibt root:omega 0640
  sudo systemctl start omega-proxy
  ```
  `recording.key` verschlüsselt auch die Geheimnisse der Authenticator-Apps. Ohne ihn startet
  der Proxy nicht, solange die Datenbank solche Geheimnisse oder Aufzeichnungen enthält. Ist der
  Schlüssel endgültig verloren, einmal mit `OMEGA_NEW_RECORDING_KEY=1` starten (etwa `sudo
  systemctl edit omega-proxy`, `Environment=OMEGA_NEW_RECORDING_KEY=1`, danach wieder
  entfernen): Wer eine Authenticator-App hatte, richtet sie bei der nächsten Anmeldung mit dem
  Passwort neu ein, laufende Aufzeichnungen gehen verloren, alles andere bleibt.
- **Docker:** Die Volumes `config` und `data` enthalten dasselbe wie `/etc/omega` und
  `/var/lib/omega`. Sichern bei angehaltenem Proxy:
  ```sh
  docker compose stop proxy
  docker run --rm -v docker_data:/data -v docker_config:/config -v "$PWD":/backup debian:bookworm-slim \
    tar czf /backup/omega-volumes.tar.gz /data /config
  docker compose start proxy
  ```
  Die Namen der Volumes zeigt `docker volume ls` (Name des Compose-Projekts davor).
- **Agent:** Er hält keinen Zustand außer `/etc/omega/agent.toml` und `agent.env`.

## Benutzung

```sh
KEY=omega-…
curl -H "Authorization: Bearer $KEY" http://server:8000/api/chat \
  -d '{"model":"qwen3:0.6b","messages":[{"role":"user","content":"Hallo"}]}'

# Ollama auch unter http://server:8000/ollama (die Wurzel bleibt für bestehende Anwendungen)
# llama.cpp: OpenAI-kompatibel, Basis-URL http://server:8000/llamacpp/v1
curl -H "Authorization: Bearer $KEY" http://server:8000/llamacpp/v1/chat/completions \
  -d '{"model":"qwen3-0.6b","messages":[{"role":"user","content":"Hallo"}]}'

# vLLM: Basis-URL http://server:8000/vllm/v1; die Instanz startet beim ersten Aufruf
curl -H "Authorization: Bearer $KEY" http://server:8000/vllm/v1/chat/completions \
  -d '{"model":"qwen2.5-0.5b","messages":[{"role":"user","content":"Hallo"}]}'

# Alle Engines über eine OpenAI-API: Basis-URL http://server:8000/openai-api/v1
curl -H "Authorization: Bearer $KEY" http://server:8000/openai-api/v1/models
curl -H "Authorization: Bearer $KEY" http://server:8000/openai-api/v1/chat/completions \
  -d '{"model":"vllm/qwen2.5-0.5b","messages":[{"role":"user","content":"Hallo"}]}'

# Was gerade geladen ist, mit Problemen der Engines (Administratoren und Super-Keys)
curl -H "Authorization: Bearer $KEY" http://server:8000/omega/status
```

### OpenAI-API über alle Engines

Unter `/openai-api/v1` erreicht ein Client alle Modelle aller Engines mit einer Basis-URL und
einem Key:

- `GET /openai-api/v1/models` listet die Modelle, die der Key gerade nutzen darf, als
  `engine/modell`: `ollama/qwen3:0.6b`, `llamacpp/qwen3-0.6b`, `vllm/qwen2.5-0.5b`; dieselbe
  Schreibweise wie in Kontingenten und Zeitplan. `GET /openai-api/v1/models/{id}` liefert eines.
- `POST /openai-api/v1/chat/completions`, `/completions` und `/embeddings`: Das Präfix im Feld
  `model` wählt die Engine. Ohne Präfix geht es auch, solange nur eine Engine das Modell
  anbietet; bieten es mehrere an, zählen nur die, die der Key nutzen darf, und bleiben mehrere,
  nennt die Fehlermeldung die Möglichkeiten.
- Der Proxy setzt im Body den Namen ein, den die Engine kennt, und behandelt die Anfrage wie an
  den Endpunkten der Engine: Kontingent, Zeitplan, uncensored, Laden, Zählen und Aufzeichnen
  gelten unverändert. Das Feld `model` der Antwort nennt den Namen ohne Präfix, wie die Engine
  ihn schreibt.
- Fehler kommen immer im Format der OpenAI-API (`{"error": {"message", "type", "code"}}`), auch
  die der Key-Prüfung und die Meldungen zu Kontingenten bei Ollama-Modellen.
- Was ein Modell versteht und erzeugt (siehe [Modellkatalog](#modellkatalog)), steht in der
  Liste wie bei OpenRouter unter `architecture`: `{"input_modalities": ["text", "image"],
  "output_modalities": ["text"]}` (Embedding-Modelle mit `"embeddings"`); der Einsatzzweck als
  `description`, in der Sprache aus `Accept-Language`, sonst in der der Installation. Beides
  fehlt, solange es unbekannt ist.
- Andere Endpunkte gibt es dort nicht (404), weil nicht alle Engines sie anbieten; dafür bleiben
  `/ollama`, `/llamacpp` und `/vllm`.

Keys verwalten: `omega-proxy key create NAME [--quota ID | --super] [--owner BENUTZER]`,
`omega-proxy key list` (sichtbare Keys mit Verbrauch), `omega-proxy key quota <id>
<kontingent|none>`, `omega-proxy key revoke <id>`.

## Benutzer, Gruppen und Rollen

Bis es das Webfrontend gibt, handeln Benutzer über die Kommandozeile mit `--as BENUTZER` und
den Rechten ihrer Rolle. Ohne `--as` handelt der Betreiber auf dem Server mit allen Rechten (wer
die Datenbank lesen kann, hat sie ohnehin).

| Rolle | darf zusätzlich |
|---|---|
| **User** | eigene Keys für seine Kontingente anlegen und widerrufen, ihren Verbrauch sehen |
| **Gruppenleiter** (`lecturer`) | Gruppen anlegen und Personen aufnehmen, Gruppen und Personen Kontingente zuteilen (mit Nutzungszeiten und Modellen), Keys ohne Kontingent anlegen, Keys widerrufen, die gegen seine Kontingente laufen, den Verbrauch seiner Kontingente je Person sehen |
| **Administrator** | Benutzer anlegen, sperren und zu Gruppenleitern oder Administratoren ernennen, den Zeitplan pflegen, Super-Keys anlegen, alle Keys von Usern und Gruppenleitern sehen und widerrufen, `/omega/status`, Audit-Log, alte Metadaten löschen |

Die Rollen bauen aufeinander auf. Mit `profile = "university"` heißt der Gruppenleiter in
Oberfläche und Mails „Lecturer“ (siehe „Sprachen“). Der erste Administrator steht in der Konfiguration
(`first_admin`); alle weiteren ernennen Administratoren. Der letzte Administrator kann weder
zurückgestuft noch gesperrt werden.

```sh
# Administrator: Konten vorab anlegen (sonst bei der Registrierung) und Rollen vergeben
omega-proxy --as admin user add lea --role lecturer --email lea@example.org
omega-proxy --as admin user block mueller     # Keys werden sofort abgewiesen
omega-proxy --as admin user deactivate meier  # etwa weil die Person nicht mehr dabei ist

# Gruppenleiterin: Gruppe, Mitglieder (auch ohne Konto), Kontingent
omega-proxy --as lea group create ki-team
omega-proxy --as lea group add ki-team mueller meier schmidt
omega-proxy --as lea quota create ki-team --group ki-team --tokens-day 20000

# User: Key für ein zugeteiltes Kontingent
omega-proxy --as mueller quota list
omega-proxy --as mueller key create laptop --quota 1
```

- Gruppenmitglieder werden über den Benutzernamen eingetragen. Wer noch kein Konto hat, ist
  Mitglied, sobald es angelegt ist; mit `[mail]` und Verzeichnis bekommt die Person eine
  Einladung an die Adresse aus dem Verzeichnis.
- Gesperrte und deaktivierte Benutzer werden mit ihren Keys abgewiesen (401).
- Mit `[ldap]` gleicht der Proxy einmal täglich die Konten aus dem Verzeichnis ab: Fehlt eine Person dort,
  wird ihr Konto deaktiviert — Anmeldung, Sitzungen und Keys scheitern damit. Steht sie wieder im
  Verzeichnis, aktiviert der nächste Abgleich das Konto wieder; ein von Hand deaktiviertes Konto
  aktiviert nur ein Administrator (`user activate`). Fehlt mehr als die Hälfte der geprüften
  Konten auf einmal, ändert der Abgleich nichts und meldet einen Fehler im Verzeichnis.
  Administratoren und `first_admin` prüft der Abgleich nicht, damit niemand sich selbst
  aussperrt. `omega-proxy --as admin ldap reconcile` gleicht sofort ab.
- Ein Gruppenkontingent gilt nur, solange der Inhaber des Keys Mitglied ist; danach erhält der
  Key 403.

## Kontingente

Ein Kontingent regelt, wie viel jemand das System nutzen darf. Ein Gruppenleiter teilt es einer
Gruppe oder einer Person zu; Keys werden gegen ein Kontingent abgerechnet. Ein Key ohne
Kontingent ist unbegrenzt (nur Gruppenleiter und Administratoren). Einem bestehenden Key nimmt sein
Kontingent nur der Inhaber selbst wieder (ab Gruppenleiter) oder der Betreiber auf der Kommandozeile;
Gruppenleiter dürfen fremde Keys lediglich auf ihre eigenen Kontingente setzen. Ein Kontingent ohne
alle Mengengrenzen wirkt wie unbegrenzt und darf daher einem fremden Key nicht zugewiesen werden.

**Mit Löschfrist gilt ein Kontingent höchstens zwölf Monate ab dem Anlegen:** Ohne `--until` endet es mit dem Tag in zwölf Monaten, ein späteres Ende
wird abgelehnt. Systeme im Dauerbetrieb bekommen einen Key ohne Kontingent. So braucht kein
Kontingent Nutzungsdaten, die älter als die Löschfrist von 13 Monaten sind (siehe unten).
Kontingente, die länger gelten, enden beim Start spätestens zwölf Monate nach ihrem Anlegen. Ohne
Löschfrist gibt es keine Höchstdauer.

**Die Grenzen eines Gruppenkontingents gelten je Mitglied:** Bei 20 000 Token am Tag hat jedes
Mitglied 20 000, nicht alle zusammen. Mehrere Keys derselben Person teilen sich ihren Anteil. Mit
`--shared` (in der Oberfläche „für die Gruppe gemeinsam“) gelten sie für alle Mitglieder
zusammen; gezählt wird dann zusätzlich je Person, damit der Verbrauch sichtbar bleibt.

```sh
# Team: 20 000 Token am Tag, 60 Anfragen in der Stunde, nur werktags 8-18 Uhr,
# nur zwei Modelle, bis Mitte Februar
omega-proxy --as lea quota create ki-team --group ki-team \
  --tokens-day 20000 --requests-hour 60 \
  --weekly mo-fr --time 08:00-18:00 --until 2027-02-15 \
  --models ollama/qwen3:0.6b,vllm/qwen2.5-0.5b

omega-proxy --as lea quota list
omega-proxy --as lea quota show 1     # Verbrauch je Person und Zeitraum
omega-proxy --as lea quota remove 1   # nur ohne zugeordnete Keys
```

- Grenzen: `--tokens-{hour,day,week,month,total}` und `--requests-{hour,day,week,month,total}`.
  Die Zeiträume sind Kalenderzeiträume in Ortszeit: Ein Tageskontingent beginnt um Mitternacht
  neu, ein Wochenkontingent am Montag.
- `--from`/`--until` begrenzen die Gültigkeit, `--weekly`/`--time` die Nutzungszeiten,
  `--models` die Modelle.
- Abrechnung: Eine Anfrage darf starten, solange das Kontingent nicht ausgeschöpft ist. Sie
  zählt beim Start; erreicht sie die Engine nicht (Modell unbekannt oder nicht ladbar, oder
  der Client bricht ab, während die Anfrage in der Warteschlange steht), wird sie
  zurückgebucht. Ihre Token werden nach der Antwort gebucht. Die letzte Anfrage kann ein
  Token-Kontingent also leicht überschreiten.
- Abbrüche: Erhält der Client die Antwort nicht vollständig (Abbruch durch den Client oder
  abgerissene Verbindung zur Engine), zählt die Anfrage. Ihre Eingabetoken zählen, soweit die
  Engine sie bis dahin gemeldet hat (meist erst am Ende). Die Ausgabetoken schätzt der Proxy
  aus den gestreamten Stücken, die schon beim Client waren (ein Stück gilt als ein Token), oder
  nimmt die gemeldete Zahl, wenn sie höher ist. Die Zeile in `usage` ist dann als `aborted`
  markiert.
- Token kommen aus `usage` (OpenAI-Format; bei Streaming fordert der Proxy sie immer an —
  `stream_options.include_usage` lässt sich von Clients nicht abschalten, auch nicht durch
  `stream`-Werte wie `"true"` oder `1`), aus
  `prompt_eval_count`/`eval_count` (Ollama) und aus `tokens_evaluated`/`tokens_predicted` (eigene
  Endpunkte von llama-server wie `/completion`).
- Bleibt `usage` in der Antwort ganz aus (eine Engine hält sich nicht an `include_usage`), werden
  die Eingabetoken nicht gebucht; die Ausgabetoken schätzt der Proxy bei gestreamten Antworten
  wie bei einem Abbruch. Die Anfrage selbst zählt.
- Antworten: 429 bei ausgeschöpftem Kontingent (mit dem Zeitpunkt, ab dem es wieder geht), 403
  außerhalb von Gültigkeit oder Nutzungszeiten und bei nicht freigegebenen Modellen.
- Gezählt werden nur Anfragen an ein Modell; Modelllisten und `/api/show` zählen nicht.

### Datenhaltung der Nutzung

- `usage`: eine Zeile je Anfrage (Zeitpunkt, Key, Kontingent, Engine, Modell, Pfad, Status,
  Token, Dauer), ohne Inhalte; nur für den laufenden Tag.
- `usage_summary`: Kurz nach Mitternacht fasst der Proxy die Anfragen der vergangenen Tage je Tag,
  Key, Person, Kontingent, Engine und Modell zusammen (Anfragen, davon beantwortet und
  abgebrochen, Token von Anfrage und Antwort, Dauer) und löscht die Einzelzeilen. Liegt eine
  Woche ganz vor den letzten 30 Tagen, werden ihre Tage zu einer Woche; die 30 Tage der Seite
  Nutzung bleiben so tagesgenau. Eine Woche endet spätestens am Monatsende, damit
  Monatsübersichten und Top-Listen genau bleiben. Beim Start holt der Proxy Liegengebliebenes
  nach. Top-Liste, Modellanteile und DSGVO-Auskunft lesen Einzelzeilen und Zusammenfassungen.
- `usage_waits`: die Wartezeiten zusammengefasster Anfragen je Stunde, ohne Personen: Anzahl,
  Summe, Minimum und Maximum genau, die Verteilung auf zwei Stellen gerundet (Median auf etwa
  5 % genau).
- `usage_counters`: Anfragen und Token je Key und je Kontingent und Person für jeden Zeitraum
  (`hour:2026-11-20T12`, `day:2026-11-20`, `week:2026-W47`, `month:2026-11`, `total`). Gegen
  diese Zähler wird geprüft; Prüfen und Zählen geschehen in einer Transaktion, damit
  gleichzeitige Anfragen eine Grenze nicht gemeinsam überschreiten.
- `usage_months`: je abgelaufenem Monat eine Übersicht für die Seite Nutzung, ohne Personen:
  Anfragen und Token je Tag und je Stunde, Wartezeiten und Anteile der Modelle. Der Proxy prüft
  beim Start und danach jede Nacht, ob ein Monat fehlt; so entsteht kurz nach Mitternacht am
  Ersten die Übersicht des Vormonats, und Monate, in denen er nicht lief, werden nachgeholt.
  Die Top-Liste der Personen eines Monats kommt weiter aus `usage` und `usage_summary` und
  verschwindet, sobald diese für den Monat gelöscht sind.
- **Löschfrist** (nur mit `expire_usage = true` unter `[privacy]`, sonst löscht der Proxy nichts
  von selbst): Der Proxy löscht spätestens stündlich, was älter
  als 13 Monate ist: Einzelzeilen, Zusammenfassungen und die Zähler der Keys
  und Kontingente für Zeiträume davor; dazu alle Zähler der Kontingente, die davor abgelaufen
  sind, und der Keys, die davor widerrufen wurden. Die Zähler des Systems, die Wartezeiten je
  Stunde und die Monatsübersichten sind ohne Personen und bleiben.
- `omega-proxy usage prune --older-than-days N` löscht alte Einzelzeilen und Zusammenfassungen,
  die davor beginnen. Die Zähler und damit die Kontingentstände bleiben erhalten, ebenso die
  Wartezeiten je Stunde und die Monatsübersichten.

## Aufzeichnung für Debugging

Anfragen und Antworten werden grundsätzlich nicht gespeichert. Als Ausnahme kann ein Benutzer für
einen **eigenen** Key die nächsten N Anfragen samt Antworten aufzeichnen lassen:

```sh
omega-proxy --as mueller recording start 12 --count 40   # Key 12, höchstens 100, höchstens 7 Tage
omega-proxy --as mueller key list                          # "zeichnet auf: noch 23 von 40"
omega-proxy --as mueller recording stop 12                 # vorzeitig beenden
omega-proxy --as mueller recording list
omega-proxy --as mueller recording download 7 --out aufzeichnung.jsonl
```

- Die Aufzeichnung endet, wenn N erreicht ist, der Benutzer sie stoppt oder die Höchstdauer
  abläuft. Gleichzeitige Anfragen erzeugen nie mehr als N Einträge.
- Jeder Eintrag (Zeitpunkt, Modell, Endpunkt, Status, Abbruch, Anfrage im Original, Antwort) ist
  verschlüsselt (XChaCha20-Poly1305). Jede Aufzeichnung hat einen eigenen Schlüssel, der mit dem
  Hauptschlüssel aus `recording.key_file` verschlüsselt in der Datenbank liegt. Den Hauptschlüssel
  legt der Proxy beim ersten Start an; er gehört nicht neben die Datenbank in ein Backup.
- Gestreamte Antworten setzt der Proxy zusammen (`content`, bei Denkmodellen `thinking`, dazu
  der letzte Chunk mit den Token-Zahlen). Anfrage und Antwort sind je auf `max_entry_kb`
  begrenzt; längere werden abgeschnitten und als `truncated` markiert.
- Am Ende liegt die Aufzeichnung `ready_secs` (eine Stunde) bereit. Der Inhaber erhält eine
  Benachrichtigung ohne Inhalte mit Link; bis es einen Mailversand gibt, steht sie im
  Postausgang (`omega-proxy --as ADMIN outbox list`).
- Herunterladen darf nur der Inhaber des Keys, auch Gruppenleiter, Administratoren und der Betreiber
  nicht. Zehn Minuten nach dem ersten vollständigen Download in der Oberfläche werden Einträge
  und Schlüssel gelöscht (falls der Download doch nicht ankam), auf der Kommandozeile sofort,
  sonst nach Ablauf der Frist. Bricht der Download ab, bleibt die Aufzeichnung für einen neuen
  Versuch.
- Starten, Ende, Bereitstellung, Download und Löschung stehen im Audit-Log, Inhalte nie.

## Super-Keys

Super-Keys (`omega-proxy key create NAME --super`) dürfen immer: Sie haben kein Kontingent und
übergehen Modellbeschränkungen, exklusive Nutzung (Gruppen) und Modellzeitfenster. Fehlt ihnen
der Platz, verdrängen sie notfalls auch gepinnte Modelle, aber erst, wenn ungepinnte nicht
reichen; der Proxy lädt das gepinnte Modell danach von selbst wieder. Ihr Verbrauch wird beim Key
gezählt. Verliert ein Administrator die Rolle, widerruft der Proxy alle seine Super-Keys; das
steht mit der Anzahl im Audit-Log, und sie kehren mit einer späteren Rückkehr zur Rolle nicht
zurück.

## Uncensored Modelle

Für Forschung und Sicherheitstests lassen sich Modelle ohne Inhaltsfilter freigeben, etwa für
Red Teams in abgesprochenen und erlaubten Penetrationstests. Wofür sie genutzt werden dürfen,
legt der Betreiber fest; der Proxy trennt sie von den übrigen Modellen, verlangt einen Zweck und
hält alles im Audit-Log fest.

- **Markieren:** Administratoren markieren Modelle auf der Seite „Uncensored“ (unter „Rechner &
  Modelle“) als uncensored. Sie tragen überall ein dunkelrotes Label „uncensored“, ebenso die Keys
  und Kontingente dafür.
- **Getrennte Keys:** Uncensored Modelle erreicht nur ein uncensored Key, und ein uncensored Key
  erreicht nur sie — bei Anfragen, `/api/show` und in allen Modelllisten. Normale Keys bekommen
  für ein uncensored Modell dieselbe Antwort wie für ein nicht freigegebenes. Super-Keys dürfen
  wie immer alles. Wird ein Modell nachträglich markiert, erreichen es normale Keys sofort nicht
  mehr, auch wenn es in einem normalen Kontingent steht.
- **Erlaubnis für Gruppenleiter:** Auf derselben Seite erlauben Administratoren einzelnen Gruppenleitern,
  uncensored Kontingente und eigene uncensored Keys anzulegen. Wird die Erlaubnis entzogen,
  bleiben ihre Kontingente gültig; sie können aber keine neuen anlegen, und ihre eigenen
  uncensored Keys (ohne Kontingent oder am eigenen Kontingent) gelten ab sofort nicht mehr.
- **Kontingente:** Ein uncensored Kontingent gibt nur uncensored Modelle frei, ein normales
  keine. Wer eines anlegt, bekommt den Hinweis und gibt den Grund an; er steht im Audit-Log und
  in der Mail an die Personen, denen das Kontingent zugeteilt ist.
- **Keys:** Gegen ein zugeteiltes uncensored Kontingent legt sich jeder selbst einen uncensored
  Key an, nach dem Hinweis und mit Bestätigung durch Passkey oder Authenticator-App; wer keines
  davon hat, richtet es zuerst ein. Administratoren und Gruppenleiter mit Erlaubnis legen sich auch
  eigene uncensored Keys ohne Kontingent an, mit Zweck; Gruppenleiter bestätigen das ebenfalls,
  Administratoren nicht. Uncensored Keys gibt es nur für sich selbst, nie für andere. User und
  Gruppenleiter bekommen nach dem Anlegen eine Mail (`uncensored-key.txt`), dass der Key nur für den
  genannten Zweck genutzt werden darf. Ein Key wechselt nie die Art: Ein uncensored Key kommt nur
  an uncensored Kontingente, ein normaler nur an normale.
- **Sichtbarkeit:** Die uncensored Modelle sehen Administratoren, Gruppenleiter mit Erlaubnis und wer
  ein zeitlich gültiges uncensored Kontingent zugeteilt hat. Allen anderen fehlen sie in den
  Listen der Oberfläche; der öffentliche Zeitplan nennt sie nie.
- Markieren, Erlaubnis, Kontingente und Keys samt Zweck und Art der Bestätigung stehen im
  Audit-Log, ebenso gescheiterte Bestätigungen. Fehlversuche zählen wie bei der Anmeldung.

## Modellkatalog

Auf der Seite „Modellkatalog“ (Administration) steht für jedes angebotene Modell, was es als
**Eingabe** versteht (Text, Bild, Video, Audio), was es als **Ausgabe** erzeugt (Text, Embedding,
Relevanz, Bild, Audio) und wofür es gedacht ist (**Einsatzzweck**, je Sprache ein kurzer Satz bis 120
Zeichen; fehlt eine Sprache, gilt der Text in der Sprache der Installation). Alle
Angemeldeten sehen das unter „Endpunkte“ auf der Seite API-Keys: Modalitäten als Icons
(links Eingabe, rechts Ausgabe), den Einsatzzweck unter dem Namen und Filter wie „Verstehen
Bilder“ oder „Embeddings“. Clients finden es in `GET /openai-api/v1/models`.

Die Engines schlagen Ein- und Ausgabe vor; der Proxy fragt neue Modelle einmal in der Minute ab,
„Alle neu erkennen“ fragt alle sofort erneut:

| Engine | Woher | Wann |
|---|---|---|
| Ollama | `capabilities` aus `/api/show` (`vision` → Bild, `audio` → Audio, `embedding` → Embedding) | ohne das Modell zu laden |
| llama.cpp | `modalities` aus `/props?model=…` (`vision`, `audio`) | nur, solange das Modell geladen ist; der Router lädt es für die Frage sonst womöglich |
| vLLM | Der Agent liest die `config.json` des Modells (`architectures`, `vision_config`, `audio_config`) und erkennt Embedding-Modelle an `--task embed` oder `--runner pooling`, Reranker an `--task score` oder einer Architektur `…ForSequenceClassification` | sobald die Datei da ist: im Modellverzeichnis, wenn der Befehl einen Pfad nennt, sonst im Cache von Hugging Face (`HF_HUB_CACHE`, `HF_HOME/hub`, `~/.cache/huggingface/hub`) |

- „Bearbeiten“ öffnet einen Dialog mit Ein- und Ausgabe und einem Feld je Sprache für den
  Einsatzzweck. Was ein Administrator dort festlegt, gilt statt der Erkennung („von Hand“); ein
  grüner Punkt zeigt, was die Engine erkannt hat. Stimmt die Auswahl mit der Erkennung überein
  oder wird sie zurückgesetzt, gilt wieder die Erkennung, und spätere Erkennungen schlagen durch.
- Ohne Erkennung (älteres Ollama, ein llama.cpp-Modell, das noch nie geladen war, vLLM im
  Container oder ein älterer Agent) steht das Modell als „unbekannt“ da, bis jemand die
  Modalitäten von Hand einträgt.
- Bei vLLM schließt der Proxy aus den Architekturen: Qwen2-/2.5-/3-VL, LLaVA-OneVision,
  InternVL und ähnliche verstehen auch Video, Whisper nur Audio. Wird eine Instanz mit
  `--limit-mm-per-prompt` eingeschränkt, sieht er das nicht; dann von Hand anpassen.
- **Relevanz** ist die Ausgabe eines Rerankers: Er bekommt eine Frage und Dokumente als Text und
  liefert je Dokument einen Wert, wie gut es passt. Angesprochen wird er über den Endpunkt der
  Engine (etwa `/llamacpp/v1/rerank`), nicht über `/openai-api/v1`, weil die OpenAI-API keinen
  dafür kennt. llama.cpp verrät in `/props` nicht, ob es mit `--reranking` läuft; solche Modelle
  von Hand eintragen.
- Änderungen stehen im Audit-Log (`model.info`).

## Zeitplan

Pins, exklusive Nutzung und Modellzeitfenster liegen in einem gemeinsamen Zeitplan. Jeder
Eintrag gilt dauerhaft, von-bis oder wöchentlich (`--weekly mo,mi --time 08:00-11:15`, auch über
Mitternacht wie `22:00-02:00`, ohne `--time` ganztags); wöchentliche Einträge lassen sich mit
`--from`/`--until` auf einen Zeitraum begrenzen. `--every 2` wiederholt nur jede
zweite Woche, gezählt ab der Woche von `--from` (für 14-tägige Termine). Jeder Eintrag merkt sich,
wer ihn angelegt hat; in der Oberfläche lassen sich eigene Einträge bearbeiten.

**Pin:** Das Modell ist garantiert im Speicher. Der Proxy lädt es selbst, schon
`pin_preload_secs` vor Beginn, und verdrängt es nie; fehlt einer Anfrage deshalb der Platz,
weicht er auf einen anderen Rechner aus oder lässt sie warten.

**Exklusiv:** Nur die genannten Keys dürfen das System nutzen; alle anderen erhalten 403 mit
dem Ende der Reservierung und der Anmerkung. Modelllisten bleiben abrufbar.

**Modellzeitfenster:** Nur die genannten Modelle sind verfügbar; Anfragen an andere erhalten 403.

**Super-Keys** dürfen trotz exklusiver Nutzung und Modellzeitfenster alles (siehe unten).

```sh
# Pin: dauerhaft, einmalig, wöchentlich in einem Zeitraum
omega-proxy schedule pin vllm/qwen2.5-0.5b --note "Chatbot Intranet"
omega-proxy schedule pin ollama/qwen3:0.6b --node gpu1 --from "2026-11-24 08:00" --until "2026-11-24 12:00"
omega-proxy schedule pin llamacpp/qwen3-0.6b --weekly mo,mi --time 08:00-11:15 \
  --from 2026-10-01 --until 2027-02-15 --note "Workshop KI"

# Schulung: nur die Gruppe ki-team und lea
omega-proxy schedule exclusive --groups ki-team --users lea --from "2027-02-03 09:00" \
  --until "2027-02-03 11:00" --note "Schulung KI"

# Dienstags nur diese beiden Modelle
omega-proxy schedule window --models ollama/qwen3:0.6b,vllm/qwen2.5-0.5b --weekly di --time 14:00-17:30

omega-proxy schedule list
omega-proxy schedule remove <id>
```

- Zeitangaben: `"JJJJ-MM-TT HH:MM"`, `"JJJJ-MM-TT"` (Tagesbeginn) oder relativ (`+30s`, `+10m`,
  `+2h`, `+7d`), in der Zeitzone des Servers. Wochentage: `mo,di,mi,do,fr,sa,so`, auch `mo-fr`.
- `--node` ist nur bei Pins nötig, und nur wenn mehrere Rechner das Modell anbieten.
- Beim Anlegen prüft der Proxy den ganzen Zeitplan und lehnt einen Eintrag mit Zeitpunkt und
  beteiligten Einträgen ab, wenn
  - die gleichzeitig gepinnten Modelle eines Rechners nicht in seinen Speicher passen,
  - sich zwei exklusive Einträge oder zwei Modellzeitfenster überschneiden,
  - ein gepinntes Modell in einem Modellzeitfenster nicht verfügbar wäre.
- Der laufende Proxy liest den Zeitplan alle 5 s neu; ein Neustart ist nicht nötig.
- `/omega/status` zeigt je Rechner die gepinnten Modelle und bei jedem geladenen Modell `pinned`.
- Exklusive Nutzung gilt für Gruppen (`--groups`), Personen (`--users`) und einzelne Keys
  (`--keys`).
- Den Zeitplan pflegen Administratoren.

## Rechner aus dem Pool nehmen

Ein Rechner außerhalb des Pools bekommt keine neuen Anfragen, und der Proxy lädt dort nichts.
Laufende Anfragen enden normal, danach entlädt der Proxy die Modelle, damit der Rechner frei ist.
Pins auf dem Rechner ruhen solange; Modelle, die nur er anbietet, beantwortet der Proxy mit 503
und dem Grund, und sie fehlen in den Modelllisten.

- **Sofort**, bis man ihn wieder aufnimmt: auf „Rechner & Modelle“ oder
  `omega-proxy --as admin pool out gpu1 --reason "Treiber-Update"`, zurück mit `pool in gpu1`,
  Übersicht mit `pool list`. Das bleibt über einen Neustart des Proxys erhalten.
- **Geplant** als Wartung im Zeitplan, einmalig oder wöchentlich:
  `omega-proxy --as admin schedule maintenance gpu2 --from "2027-03-02 07:00" --until "2027-03-02 09:00"`.
  Pins auf dem Rechner, die in die Wartung fallen, lehnt der Proxy ab, ebenso eine Wartung über
  bestehenden Pins.

## Mails

Mit `[mail]` in der Konfiguration verschickt der Proxy Mails über einen SMTP-Server: ein Relay,
das den Rechner ohne Anmeldung annimmt, oder einen Mailanbieter mit Anmeldung:

```toml
[mail]
smtp_server = "smtp.example.org"
encryption = "starttls"   # "none" | "opportunistic" | "starttls" | "tls"
username = "proxy@example.org"
password_file = "/etc/omega/smtp-password"   # nur das Passwort; root:omega, 0640
from = "Omega AI Proxy <proxy@example.org>"
```

- `encryption`: `"starttls"` verlangt STARTTLS und bricht sonst ab (Port 587), `"tls"`
  verschlüsselt von Anfang an (Port 465). `"opportunistic"` nutzt STARTTLS nur, wenn der Server
  es anbietet; wer die Verbindung stören kann, erzwingt damit Klartext. Ohne Angabe gilt das
  veraltete `starttls` (`true` wie `"opportunistic"`, `false` wie `"none"`), ohne beides
  `"opportunistic"`. Ohne `smtp_port` 465 bei `"tls"`, 587 bei `"starttls"`, sonst 25.
- `username` mit `password_file` (oder `password`): Anmeldung am Server, nur mit `"starttls"`
  oder `"tls"`, sonst startet der Proxy nicht. Die Datei liest er beim Start; ein Zeilenende am
  Schluss zählt nicht zum Passwort.
- Ausprobieren mit `omega-proxy mail test ADRESSE`; die Mail nennt Server, Port und Verschlüsselung.

Jede Mail kommt zuerst in den Postausgang; ein Hintergrunddienst
verschickt sie sofort und versucht es bei Fehlern mit wachsendem Abstand bis zu acht Mal.
Versandte Mails werden nach 30 Tagen gelöscht. Mails, die nicht rausgehen, zeigt der Postausgang
auf der Seite „Audit-Log“ und `omega-proxy outbox list` mit dem letzten Fehler.

| Vorlage | Wann |
|---|---|
| `magic-link.txt` | Anmeldelink angefordert („Link per Mail“ auf der Anmeldeseite) |
| `confirm-email.txt` | lokale Registrierung mit `auth.verify_email`: Link zum Bestätigen der Adresse (in der Sprache, in der sich die Person registriert) |
| `registered.txt` | Registrierung abgeschlossen (Passkey bzw. App und Wiederherstellungscodes eingerichtet) |
| `security.txt` | Passkey oder Authenticator-App hinzugefügt oder entfernt, neue Wiederherstellungscodes, Anmeldung neu eingerichtet oder von Administratoren zurückgesetzt |
| `group-added.txt` | in eine Gruppe aufgenommen, mit Konto |
| `group-invite.txt` | in eine Gruppe aufgenommen, noch ohne Konto: Bitte, sich anzumelden (Adresse aus dem Verzeichnis) |
| `quota-granted.txt` | Kontingent der Person oder ihrer Gruppe zugeteilt (an alle Mitglieder mit Konto) |
| `recording-ready.txt` | Aufzeichnung für Debugging liegt bereit |
| `uncensored-key.txt` | User oder Gruppenleiter hat sich einen uncensored Key angelegt: Hinweis auf den erlaubten Zweck |

- Die Vorlagen liegen je Sprache in `mail.templates/<sprache>/` (im Debian-Paket
  `/var/lib/omega/mail/de/` und `…/en/`). Jede Mail geht in der Sprache des Empfängers (siehe
  „Sprachen“), Einladungen an Personen ohne Konto in der der Installation. Fehlende Vorlagen legt
  der Proxy beim Start mit dem Standardtext an; bearbeitete bleiben bei Updates erhalten und
  gelten ohne Neustart. Wer den Standardtext zurück will, löscht die Datei und startet neu
  (oder `omega-proxy mail templates`). Deutsche Vorlagen direkt in `mail.templates` aus
  früheren Versionen gelten weiter, solange es unter `de/` keine gibt.
- Aufbau: Zeilen mit `#` am Anfang sind Kommentare und nennen die Platzhalter, dann
  `Betreff: …` (oder `Subject: …`), eine Leerzeile und der Text. Platzhalter stehen in `{{…}}`,
  immer verfügbar ist `{{url}}` (die Oberfläche). Fehlt die Zeile mit dem Betreff, nimmt der
  Proxy den Standardtext und schreibt eine Warnung ins Log.
- Bearbeiten im Debian-Paket: `sudo -u omega nano /var/lib/omega/mail/de/group-invite.txt`.
- Während der Registrierung gibt es keine einzelnen Hinweise je Passkey oder App, sondern am Ende
  eine Bestätigung mit allem, was eingerichtet ist.
- Magic Link: Der Link gilt 15 Minuten und einmal, für dasselbe Konto gibt es höchstens einen pro
  Minute. Das Token steht hinter `#`, damit es nicht in Logs landet und Link-Scanner der
  Mailsysteme es beim Abrufen nicht verbrauchen. Ohne eingerichtete Anmeldung führt auch der
  Link zuerst zur Registrierung. Im Postausgang erscheinen solche Mails ohne Text, nach dem
  Versand wird der Text gelöscht.
- Ohne `[mail]` bleiben die Mails im Postausgang; `magic_link` und `verify_email` in `[auth]`
  verlangen `[mail]`.

```sh
sudo -u omega omega-proxy -c /etc/omega/config.toml mail test ich@example.org
sudo -u omega omega-proxy -c /etc/omega/config.toml outbox list
```

## DSGVO: Auskunft und Löschung

Administratoren finden beides in der Oberfläche unter „DSGVO“, auf der Kommandozeile unter
`omega-proxy --as admin gdpr`.

- **Datenauskunft** (Art. 15): eine druckbare HTML-Seite ohne Skripte und externe Quellen mit
  allem, was der Proxy über die Person speichert: Konto, Gruppen, Kontingente, Keys, Sitzungen,
  jede Anfrage mit ihren Metadaten, Zähler, Aufzeichnungen (Metadaten), Zeitplan, Audit-Log und
  Benachrichtigungen. Namen und E-Mail-Adressen anderer Personen sind geschwärzt, Notizen
  fremder Zeitplaneinträge fehlen. Jede Auskunft steht im Audit-Log.
  `omega-proxy --as admin gdpr report anna > auskunft-anna.html`
- **Löschung** (Art. 17): löscht Konto, Keys, Sitzungen, Anfragen, Zähler, Aufzeichnungen,
  Mitgliedschaften und Benachrichtigungen der Person. Gruppen und Kontingente, die sie für
  andere verwaltet, gehen an die löschende Person über; im Audit-Log werden Name und E-Mail durch
  „[gelöschte Person]“ ersetzt; aus exklusiven Zeitplaneinträgen wird sie entfernt. Die
  Oberfläche fragt zweimal nach (Ja/Nein, dann das Wort LÖSCHEN), die API verlangt
  `{"confirm": "LÖSCHEN"}`. Administratoren können nicht gelöscht werden.
  `omega-proxy --as admin gdpr delete anna --confirm LÖSCHEN`

## Weboberfläche

Unter `http://server:8000/omega/` (ein Browser auf `/` wird dorthin umgeleitet; Ollama-Clients
bekommen auf `/` weiter die Ollama-API). Die Seiten folgen den UI-Mockups: Übersicht, API-Keys
mit Aufzeichnung, Konto, Gruppen und Kontingente, Rechner und Modelle, Modellkatalog, Zeitplan, Benutzer,
Audit-Log mit Löschen alter Metadaten und Postausgang, öffentliches Dashboard mit dem Zeitplan
zum Lesen. Die Navigation richtet sich nach der Rolle.

- HTML, CSS, JavaScript und die Schriften (IBM Plex, SIL Open Font License) sind ins Programm
  eingebettet. Eine Content-Security-Policy erlaubt dem Browser nur Anfragen an den Proxy selbst.
- „Anwendungen“ erzeugt Konfigurationen für Open WebUI, Continue, Aider, opencode, LibreChat,
  Python (OpenAI-SDK) und curl: Anwendung und Modell wählen, die Datei ansehen, kopieren oder
  herunterladen. Alle sprechen `/openai-api/v1`; statt des Keys steht ein Platzhalter darin.
- Die Anmeldeseite bietet an, was `auth.methods` erlaubt (siehe unten), dazu Wiederherstellungscodes,
  sobald Passkey oder Authenticator-App erlaubt sind.
- Die Sitzung liegt in einem HttpOnly-Cookie (`SameSite=Strict`, hinter HTTPS
  `secure_cookie = true`); Änderungen brauchen zusätzlich die Kopfzeile `X-Omega-CSRF`.

```toml
[ui]
session_days = 7
secure_cookie = false    # hinter einem HTTPS-Reverse-Proxy einschalten
subtitle = "Beispiel GmbH"  # Zeile unter „Omega AI Proxy“; ohne Wert keine
```

### Anmeldung und Registrierung

```toml
[auth]
methods = ["passkey", "totp", "magic_link", "password"]
registration = "local"     # "ldap" | "local" | "none"
verify_email = true        # nur mit "local", braucht [mail]
min_password_length = 10
```

- `methods`: was die Anmeldeseite anbietet. Mit `"password"` genügt das Passwort allein, Passkey
  und App sind dann freiwillig. Ohne `"password"` dient das Passwort nur der ersten Anmeldung
  (Registrierung, Startpasswort, nach dem Zurücksetzen durch einen Administrator): Wer noch
  nichts eingerichtet hat, bekommt eine Sitzung, in der er Passkey oder App einrichtet und die
  Wiederherstellungscodes herunterlädt; wer schon eingerichtet ist, kommt mit dem Passwort nicht
  hinein. Erlaubt `methods` weder Passkey noch App, gibt es nichts einzurichten.
- `totp_password`: Mit der Authenticator-App meldet man sich mit Passwort und Code an, denn der
  sechsstellige Code allein ließe sich über viele Konten verteilt erraten. Geprüft wird erst der
  Code, dann das Passwort (eigenes oder aus dem Verzeichnis). Wer noch kein eigenes Passwort hat
  (etwa nach dem Einrichten über einen Anmeldelink), meldet sich mit Passkey oder Link an und
  legt unter „Konto & Sicherheit“ eines fest. Passkeys brauchen kein Passwort. Ohne Angabe ist
  das an, außer `[ldap]` ist unverschlüsselt (`encryption = "none"`): Dann ginge das Passwort bei
  jeder Anmeldung im Klartext ans Verzeichnis, also reicht der Code allein, und das Passwort geht
  nur bei der Registrierung einmal übers Netz. Mit `totp_password = false` gilt das immer; dann
  besser Passkeys nahelegen.
- Passwörter: Konten mit eigenem Passwort in der Datenbank (Argon2 mit eigenem Salz je Passwort)
  prüft der Proxy selbst, alle anderen das LDAP. Das eigene Passwort ändert man unter „Konto &
  Sicherheit“ mit dem bisherigen; danach enden die anderen Sitzungen. Administratoren setzen
  Startpasswörter beim Anlegen oder mit `omega-proxy user password NAME` (Standardeingabe); setzt
  jemand anderes das Passwort, enden alle Sitzungen der Person.
- `registration = "ldap"`: Wer sich zum ersten Mal mit dem Passwort aus dem Verzeichnis anmeldet,
  wird registriert (E-Mail aus dem Verzeichnis). Braucht `[ldap]`.
- `registration = "local"`: „Registrieren“ auf der Anmeldeseite mit Benutzername, E-Mail-Adresse
  und zweimal dem Passwort. Solange sich `first_admin` nicht registriert hat, darf sich nur
  `first_admin` registrieren. Ein von einem Administrator angelegtes, nie benutztes Konto ohne
  Passwort übernimmt, wer sich mit seinem Namen und seiner hinterlegten Adresse registriert; ohne
  hinterlegte Adresse lässt es sich nicht übernehmen. Jede Adresse gehört zu höchstens einem
  Konto. Namen brauchen mindestens 3 Zeichen mit einem Buchstaben; Namen von Systemakteuren
  (`system`, `cli` …) und Wörter des Audit-Logs (`key`, `quota`, `gruppe` …) sind reserviert,
  auch für Konten, die Administratoren anlegen.
- `verify_email = true`: Das Konto entsteht erst, wenn die Person den Link aus der Mail
  (Vorlage `confirm-email.txt`) öffnet und ihr Passwort noch einmal eingibt; er gilt 24 Stunden. Bis dahin bleiben Name und Adresse
  frei, unbestätigte Registrierungen verfallen von selbst.
- `registration = "none"`: Konten legen nur Administratoren an.
- Ohne `[auth]` gilt das bisherige Verhalten: Passkey und App, Magic Link mit `[mail]`,
  Registrierung über `[ldap]`, falls vorhanden. Das veraltete `ui.password_login = true` nimmt
  `"password"` in `methods` auf, solange `methods` nicht gesetzt ist.
- Der Proxy prüft beim Start, ob die Angaben zusammenpassen (etwa `magic_link` ohne `[mail]`),
  und startet sonst nicht.
- Der tägliche LDAP-Abgleich prüft nur Konten, die aus dem Verzeichnis stammen, und deaktiviert,
  wer dort nicht mehr steht. Fehlt mehr als die Hälfte, ändert er nichts und warnt im Log (meist
  fehlt dem Dienstkonto ein Leserecht oder `base_dn`/`user_filter` passen nicht mehr). Konten,
  die er deaktiviert hat, aktiviert er wieder, sobald das Verzeichnis sie wieder führt oder die
  Person sich dort anmeldet; von Hand deaktivierte bleiben es.

Ausprobieren mit drei simulierten Rechnern: `tests/multispark/start.sh --demo && tests/multispark/demo.sh`,
dann `http://127.0.0.1:8000/omega/` mit `admin`, `dozent` oder `student` (Passwort `1234`); im
Demobetrieb ist die lokale Registrierung eingeschaltet, die Texte sind die des Hochschulmodus.
Rendertest aller Seiten und Abläufe: `cd tests/ui && npm install && npm test`.

## Sprachen

Oberfläche, Mails, Fehlermeldungen der API und der Inferenz-Endpunkte sowie die DSGVO-Auskunft
gibt es auf Deutsch und Englisch.

- **Installation:** `language` oben in der Konfiguration (`"de"` oder `"en"`). Ohne Angabe gilt
  die Sprache des Systems wie bei der Kommandozeile; als Dienst ist das die Locale, die systemd
  ihm mitgibt (meist aus `/etc/locale.conf` bzw. `/etc/default/locale`), ohne eine Englisch. Wer
  sichergehen will, setzt `language`; `omega-proxy init` und die Konfiguration des Pakets tun das. Sie gilt auf der Anmeldeseite, für alle, die keine eigene Sprache gewählt haben, für
  Einladungen an Personen ohne Konto und im laufenden Dienst (`serve`) für Log, Audit-Log und
  Ereignisse der Engines. `omega-proxy init` schlägt die Sprache des Systems vor.
- **Kommandozeile:** Alle Befehle außer `serve` sprechen die Sprache des Systems: Deutsch, wenn
  `LC_ALL`, `LC_MESSAGES` oder `LANG` mit `de` beginnt, sonst Englisch. Das gilt für die Hilfe
  (`--help`), Ausgaben, Meldungen und was sie ins Audit-Log schreiben. Nur Meldungen von clap
  selbst, etwa zu unbekannten Argumenten, bleiben englisch.
- **Jede Person** wählt unter „Konto & Sicherheit“ eine eigene Sprache oder „Standard der
  Installation“; gespeichert in `users.language`, per API `PUT /me/language {"language": "en"}`
  (`null` für den Standard). Sie gilt für die Oberfläche, Mails an die Person und Meldungen an
  ihre Programme (etwa „Kontingent ausgeschöpft“ über ihre API-Keys).
- Vor der Anmeldung lässt sich die Sprache unten auf der Anmeldeseite umstellen; der Browser
  merkt sie sich.
- Alle Texte stehen je Sprache in einer Datei: `proxy/lang/de.json` und `proxy/lang/en.json`
  (Schlüssel → Text, Platzhalter in `{…}`, Mengen als `….one`/`….other`). Ein Test prüft, dass
  alle Sprachen dieselben Schlüssel und Platzhalter haben. Die Oberfläche lädt sie unter
  `/omega/assets/lang-<code>.json`.
- Die Verwaltungs-API antwortet in der Sprache aus `Accept-Language`, ohne Angabe in der der
  Installation.
- **Wortwahl:** Die Texte sind neutral; die Rolle zum Verwalten von Gruppen und Kontingenten
  heißt dort „Gruppenleiter“ bzw. „Group manager“ (intern weiter `lecturer`). Mit
  `profile = "university"` oben in der Konfiguration gelten die Texte für eine Hochschule:
  Rolle „Lecturer“, Bereich „Lehre“, Verzeichnis und Login der Hochschule. Sie stehen in
  `proxy/lang/<code>.university.json` (nur die abweichenden Schlüssel) und für Einladung,
  Kontingent und Registrierung in `proxy/mail/university/<code>/`. Schon angelegte Mailvorlagen im
  Verzeichnis `mail.templates` bleiben, wie sie sind.
- Weitere Sprache: `proxy/lang/<code>.json` mit allen Schlüsseln anlegen, in `SOURCES` in
  `proxy/src/i18n.rs` eintragen und die Mail-Vorlagen unter `proxy/mail/<code>/` ergänzen
  (`per_lang!` in `proxy/src/mail.rs`).
- **Log und Audit-Log** entstehen in der Sprache der Installation, auch wenn jemand in einer
  anderen Sprache handelt; ihre Texte stehen mit `l!("…", "…")` direkt im Code. Ältere Einträge im
  Audit-Log bleiben in der Sprache, in der sie geschrieben wurden.
- **Agent und Einrichtung:** `omega-agent` und die Assistenten `omega-proxy init` und
  `omega-agent init` sprechen die Sprache des Systems; beim Agenten geht `language` in
  `agent.toml` vor.
- Gespeicherte Gründe am Ende von Aufzeichnungen übersetzt die Oberfläche.

## Verwaltungs-API

Alle Verwaltungsfunktionen gibt es auch als JSON-API unter `/omega/api`, mit denselben Rechten wie
auf der Kommandozeile. Angemeldet wird mit einer **Sitzung**, nicht mit einem API-Key: API-Keys
stecken in Skripten und Anwendungen und sollen nicht zur Verwaltung taugen. Bis das Webfrontend
die Anmeldung übernimmt, legt man Sitzungen auf der Kommandozeile an:

```sh
omega-proxy --as lea session create --days 30   # Token wird nur einmal angezeigt
curl -H "Authorization: Bearer omega-session-…" http://server:8000/omega/api/me
```

| Endpunkt | Zweck |
|---|---|
| `GET /public/dashboard` | öffentliches Dashboard der letzten 24 Stunden und die geladenen Modelle mit ihrer Nutzung (`nodes`), ohne Anmeldung |
| `GET /public/schedule` | Zeitplan zum Lesen, ohne Anmeldung |
| `GET /public/usage?days=30` | Anfragen und Token aller Nutzer je Tag, ohne Anmeldung (öffentliche Ansicht „Nutzung") |
| `GET /me` | persönliches Dashboard (je nach Rolle mit Verwaltung und System), dazu `language`, `language_setting`, `install_language` und `languages` |
| `PUT /me/theme {"theme"}`, `PUT /me/language {"language"}` | Darstellung (`light`, `dark`) und Sprache (`de`, `en` oder `null` für die der Installation) |
| `GET, POST /users`, `PATCH /users/{name}` | Benutzer (Administratoren) |
| `GET, POST /groups`, `GET, DELETE /groups/{name}`, `POST /groups/{name}/members`, `DELETE /groups/{name}/members/{user}` | Gruppen |
| `GET, POST /keys`, `DELETE /keys/{id}`, `PUT /keys/{id}/quota` | Keys; ein uncensored Key mit `"uncensored": true`, `"purpose"` und bei Usern und Gruppenleitern `"confirm": {"code": "123456"}` oder `{"id", "credential"}` aus `POST /me/confirm/passkey` |
| `POST /me/confirm/passkey` | Bestätigung mit Passkey beginnen (Challenge für `confirm`) |
| `GET /uncensored`, `PUT /uncensored/models {"model", "uncensored"}`, `PUT /uncensored/lecturers/{name} {"uncensored"}` | uncensored Modelle und Erlaubnis für Gruppenleiter (Administratoren) |
| `GET /models` | angebotene Modelle mit Rechnern, Speicher, `input`, `output` und `purpose` in der Sprache der Anfrage (alle Angemeldeten) |
| `GET /catalog`, `PUT /catalog {"model", "input", "output", "purposes": {"de": "…", "en": "…"}}`, `POST /catalog/detect` | Modellkatalog: mit Erkennung (`detected`), `manual` und dem Zweck je Sprache (`purposes`); `input` und `output` beide `null` heißt, die Erkennung gilt (Administratoren) |
| `GET, POST /quotas`, `GET, DELETE /quotas/{id}` | Kontingente; uncensored mit `"uncensored": true, "purpose": "…"` |
| `GET, POST /schedule`, `PUT, DELETE /schedule/{id}` | Zeitplan (Administratoren; ändern nur eigene Einträge) |
| `GET, POST /recordings`, `POST /recordings/stop`, `GET /recordings/{id}/download` | Aufzeichnungen (nur Inhaber) |
| `GET /sessions`, `DELETE /sessions/{id}` | eigene Sitzungen |
| `POST /me/password {"password", "current"}` | eigenes Passwort ändern (`current` ist das bisherige) |
| `POST /login/register {"username", "email", "password"}`, `POST /login/confirm {"token", "password"}` | lokale Registrierung und ihre Bestätigung per Mail, ohne Anmeldung |
| `GET /status`, `GET /audit`, `GET /outbox`, `POST /usage/prune` | Betrieb (Administratoren) |
| `GET /audit?limit=100&offset=0&q=…` | Audit-Log seitenweise, neueste zuerst; `q` sucht in Wer, Vorgang und Details |
| `GET /usage/daily?days=30` | Anfragen und Token aller Nutzer je Tag, für die Seite Nutzung (Administratoren) |
| `GET /usage/top?days=30&limit=10` | Top-Nutzer nach Anfragen und Token, für die Seite Nutzung (Administratoren) |
| `GET /usage/wait?days=30` | Wartezeit in der Warteschlange (Minimum, Maximum, Durchschnitt, Median in ms), gesamt und getrennt nach Laden des Modells und Warten auf andere Anfragen, für die Seite Nutzung (Administratoren) |
| `GET /usage/hourly?days=30` | Anfragen, Token und Wartezeit (Minimum, Median, Durchschnitt, Maximum) je Stunde und Tag, für die Detailansicht der Seite Nutzung (Administratoren) |
| `GET /usage/months` | Die Monate mit Monatsübersicht, der jüngste zuerst (Administratoren) |
| `GET /usage/months/{YYYY-MM}` | Monatsübersicht: `days`, `wait`, `models`, `hourly` wie oben über den ganzen Monat, dazu `top`, solange es die Einzelzeilen oder Zusammenfassungen des Monats gibt, sonst `null` (Administratoren) |
| `POST /nodes/{name}/pool {"in_pool": false, "reason": "…"}` | Rechner aus dem Pool nehmen oder wieder aufnehmen (Administratoren) |
| `GET /gdpr/{username}/report`, `POST /gdpr/{username}/delete {"confirm": "LÖSCHEN"}` | DSGVO-Auskunft (HTML) und Löschung (Administratoren); als Bestätigung gilt das Wort jeder Sprache (`LÖSCHEN`, `DELETE`) |

Fehler kommen als `{"error": "…"}` mit 400 (ungültig), 403 (nicht erlaubt) oder 404 (nicht
vorhanden), in der Sprache aus `Accept-Language`. Die Eingaben entsprechen den Optionen der Kommandozeile, z. B.
`POST /quotas {"name": "ki-team", "group": "ki-team", "tokens": {"day": 20000}, "weekly": "mo-fr", "time": "08:00-18:00"}`
oder `POST /schedule {"kind": "pin", "model": "vllm/qwen2.5-0.5b", "until": "+2h"}`.

## Dashboards

- **Öffentlich:** Drei Ansichten, die man oben mit Knöpfen umschaltet: **Auslastung** (`#/public`),
  **Nutzung** (`#/public/nutzung`) und **Zeitplan** (`#/public/kalender`). Bei der Auslastung nimmt der Proxy alle
  `dashboard.sample_secs` (60 s) je Rechner belegten Speicher, geladene Modelle, laufende und
  wartende Anfragen auf und zählt systemweit Anfragen und Token je Stunde. Darunter stehen je
  Rechner die gerade geladenen Modelle mit Namen, wie auf der Statusseite, und je Modell eine
  Ampel: rot, solange Anfragen laufen, warten oder das Modell lädt; gelb, wenn die letzte Anfrage
  weniger als 5 Minuten zurückliegt; grün danach. Wer nur etwas ausprobieren will, sieht so, welches
  Modell ohne Ladezeit antwortet und ob ein anderes Modell jemandem sein gerade genutztes verdrängen
  könnte. Uncensored Modelle erscheinen ohne Namen. Die Nutzung zeigt
  dieselben Systemzähler als Balken je Tag über die letzten 30 Tage, dieselben Diagramme wie die
  Admin-Seite Nutzung. Der Zeitplan ist
  derselbe Kalender wie in der Verwaltung, nur zum Lesen. Personenbezogene Daten enthält das
  öffentliche Dashboard nicht: bei einer exklusiven Nutzung stehen weder Namen noch Anmerkung im
  öffentlichen Plan, dort steht nur, wie viele Personen und Schlüssel zugelassen sind. Gruppen
  werden namentlich genannt, weil Gruppen ohnehin sichtbar sind. Proben bleiben
  `dashboard.retention_days` (90 Tage) erhalten. Dieselben Knöpfe gibt es auf der Anmeldeseite;
  dort schalten sie nur die Ansicht, ohne die Adresse zu ändern.
- **Persönlich (`/me`):** User sehen ihre Keys und Kontingente mit Verbrauch, Gruppenleiter zusätzlich
  ihre Gruppen und den Verbrauch ihrer Kontingente je Person, Administratoren zusätzlich das
  ganze System.
- **Nutzung (`#/usage`, Administratoren):** Zwei Balkendiagramme über die letzten 30 Tage, je ein
  Balken je Tag: die Anzahl der Anfragen aller Nutzer und die Zahl der Token pro Tag. Darunter
  Kennzahlen für die Gesamtzeit (Anfragen und Token gesamt, Anfragen je Tag, stärkster Tag), die
  Wartezeit in der Warteschlange (kürzeste, längste, Durchschnitt, Median; gemessen vom Eintritt
  in den Scheduler, bis das Modell geladen und frei war), gesamt und nach Ursache getrennt: Laden
  des Modells (samt Entladen verdrängter Modelle, auch wenn eine andere Anfrage das Laden
  angestoßen hat) und Warten auf andere Anfragen (belegte Modelle, Mindestverweildauer,
  unbekannter Speicher). Je Ursache zählen nur Anfragen, die tatsächlich darauf gewartet haben;
  Anfragen, die beim Warten aufgaben, fehlen. Darunter zwei horizontale Balkendiagramme
  nebeneinander mit den Top 10 Personen: die meisten Anfragen
  und die meisten Token, jeweils über die letzten 30 Tage. Gezählt wird aus den Anfrage-Metadaten
  (Keys ohne Inhaber fehlen); die Tages-Diagramme sind aggregierte Systemwerte ohne Personen,
  die Top-Liste bleibt deshalb Administratoren vorbehalten. Oben schalten zwei Knöpfe zwischen
  dieser einfachen Ansicht und der **detaillierten** (`#/usage/detail`) um: drei Heatmaps für
  Anfragen, Token und Wartezeit, je eine Spalte für jeden der letzten 30 Tage und eine Zeile für
  jede Stunde. Hohe Werte leuchten hell orange, niedrige sind fast schwarz, der Wert steht im
  Tooltip. Bei der Wartezeit (Laden und andere Anfragen zusammen) lässt sich zwischen Minimum,
  Median, Durchschnitt und Maximum umschalten; Stunden ohne gemessene Anfrage bleiben leer.

## Metriken für Prometheus

Mit `[metrics]` gibt es unter `/metrics` Metriken im Textformat von Prometheus. Abgerufen wird
mit einem eigenen Token, nicht mit einem API-Key; ohne `[metrics]` antwortet der Endpunkt mit 404.

```toml
[metrics]
token_file = "/etc/omega/metrics-token"   # nur das Token, mindestens 16 Zeichen
```

```yaml
# prometheus.yml
scrape_configs:
  - job_name: omega
    scheme: https
    authorization:
      credentials_file: /etc/prometheus/omega-token
    static_configs:
      - targets: ["ai.example.org"]
```

Personen kommen nicht vor: Labels sind Rechner (`node`), Engine, Modell, Karte und Status, nie
Keys, Benutzer oder Kontingente.

| Metrik | Art | Inhalt |
|---|---|---|
| `omega_node_in_pool{node}` | gauge | 1 im Pool, 0 herausgenommen oder in Wartung |
| `omega_node_budget_bytes{node}` | gauge | Speicher für Modelle; fehlt, solange unbekannt |
| `omega_node_planned_bytes{node}` | gauge | geladene und ladende Modelle laut Buchhaltung des Proxys |
| `omega_node_free_bytes{node}` | gauge | tatsächlich frei laut Agent; fehlt ohne Agent |
| `omega_gpu_memory_total_bytes`, `omega_gpu_memory_used_bytes{node,gpu,name}` | gauge | je Karte laut Agent |
| `omega_model_loaded{node,engine,model,state}` | gauge | 1 je Modell auf dem Rechner (`loaded`, `loading`, `unloading`) |
| `omega_model_memory_bytes`, `omega_model_in_flight`, `omega_model_waiting`, `omega_model_pinned{node,engine,model}` | gauge | Speicher, laufende und wartende Anfragen, Pin |
| `omega_requests_total{engine,model,status}` | counter | Anfragen an Modelle nach Status der Antwort |
| `omega_requests_aborted_total{engine,model}` | counter | Antwort nicht vollständig beim Client |
| `omega_tokens_total{engine,model,kind}` | counter | Token, `prompt` und `completion` |
| `omega_request_duration_seconds{engine,model}` | histogram | Dauer samt Warten und Streamen |
| `omega_request_wait_seconds{engine,model,reason}` | histogram | Warten im Scheduler: `load` (Laden), `queue` (andere Anfragen) |
| `omega_model_loads_total{node,engine,model,result}` | counter | Ladevorgänge, `ok` oder `failed` |
| `omega_model_load_duration_seconds{node,engine,model}` | histogram | Dauer erfolgreicher Ladevorgänge |
| `omega_model_unloads_total{node,engine,model}` | counter | entladene Modelle |
| `omega_mail_outbox{state}` | gauge | Mails im Postausgang: `pending`, `failed` |
| `omega_users`, `omega_api_keys` | gauge | Konten, die sich anmelden dürfen; nicht widerrufene Keys |
| `omega_build_info{version}`, `omega_start_time_seconds` | gauge | Version und Start des Proxys |

- Zähler und Histogramme zählen seit dem Start des Proxys; Prometheus erkennt den Neustart an
  `omega_start_time_seconds` und rechnet mit `rate()` darüber hinweg.
- Gezählt werden Anfragen, die der Proxy an eine Engine weitergegeben hat, wie in der Nutzung;
  ist die Engine nicht erreichbar, mit Status 502. Ablehnungen davor (fehlender Key, Kontingent,
  Zeitplan, Modell nicht ladbar) zählen nicht.
- Beispiele: Durchsatz `sum by (model) (rate(omega_tokens_total{kind="completion"}[5m]))`,
  Fehler `sum by (status) (rate(omega_requests_total{status!~"2.."}[5m]))`, Wartezeit
  `histogram_quantile(0.9, sum by (le) (rate(omega_request_wait_seconds_bucket[15m])))`,
  gescheiterte Mails `omega_mail_outbox{state="failed"} > 0`.

## Engines einstellen

Die Engines dürfen nichts selbst entladen; das entscheidet der Proxy. Ihre Startparameter kann
er nicht aus der Ferne setzen, er berechnet aber die nötigen Werte je Rechner (Speicher geteilt
durch das kleinste Modell) und prüft im Betrieb, ob die Engines sich daran halten:

```sh
omega-proxy --as admin engines
# gpu1:
#   ollama
#     OLLAMA_HOST=127.0.0.1:11434
#     OLLAMA_KEEP_ALIVE=-1
#     OLLAMA_MAX_LOADED_MODELS=6
#   llamacpp
#     llama-server --host 127.0.0.1 --port 8081 --models-dir <Modellverzeichnis> --no-models-autoload --models-max 6
```

- llama-server: Router-Modus, `--no-models-autoload` und `--models-max` prüft der Proxy über
  `/props`.
- Ollama: Hält Ollama ein Modell nur befristet (fehlendes `OLLAMA_KEEP_ALIVE=-1`), setzt der
  Proxy es auf unbefristet zurück und meldet das.
- Entlädt eine Engine ein Modell von sich aus, steht das als Ereignis mit Hinweis im Status.
- Probleme und Ereignisse zeigen `/omega/status` und `GET /omega/api/status`.

## Modelllisten

`/api/tags`, `/api/ps`, `/v1/models`, `/llamacpp/models`, `/llamacpp/v1/models` und
`/vllm/v1/models` enthalten nur die Modelle, die der Key gerade nutzen darf: Kontingent
(Gültigkeit, Nutzungszeiten, Modelle), Modellzeitfenster und exklusive Nutzung. Auch `/api/show`
gibt es nur für diese Modelle. Super-Keys sehen alles.

## Verhalten im Detail

- Der Proxy setzt bei nativen Ollama-Anfragen `keep_alive: -1` und fordert bei gestreamten
  OpenAI-Anfragen `stream_options.include_usage` an. Sonst bleibt die Anfrage unverändert.
- Ollama liest Feldnamen ohne Rücksicht auf Groß- und Kleinschreibung (`Options` wie `options`);
  Anfragen an Ollama mit Feldnamen, die nicht in Kleinbuchstaben stehen, weist der Proxy mit 400
  ab. Bei llama.cpp gehören `model` und `autoload` nicht in die Query (400), sonst lüde
  llama-server am Scheduler vorbei.
- Statusabfragen ohne Key (`/`, `/api/version`) gehen ohne Body an die Engine.
- `Cookie` und `Accept-Encoding` des Clients gehen nicht an die Engines.
- Von Ollama erreichen Clients nur Inferenz, Modellinformationen und Listen: `/`,
  `/api/version`, `/api/tags`, `/api/ps`, `/api/show`, `/api/generate`, `/api/chat`,
  `/api/embed`, `/api/embeddings` und unter `/v1/` `models`, `chat/completions`, `completions`,
  `embeddings`, `responses` und `messages`. Alles andere (Verwaltung wie `/api/pull`, Konto- und
  Cloud-Routen neuerer Versionen) beantwortet der Proxy mit 403, ebenso
  `/llamacpp/models/load|unload`, `/llamacpp/slots` und die Entwicklerendpunkte von vLLM.
  Andere Methoden als GET, HEAD, POST und OPTIONS weist er mit 405 ab.
- Der Speicherbedarf eines Modells ist die Vorgabe aus `model_memory_mb`, sonst der beim ersten
  Laden gemessene Wert, sonst eine Schätzung aus der Dateigröße. Gemessen wird die Differenz
  beim Agenten; Ollamas eigene Angabe (`/api/ps`) zählt nur ohne Agenten, weil sie zu niedrig ist
  (gemma4:31b auf einer DGX Spark: 28 GB gemeldet, 40 GB belegt).
- Lädt Ollama ein Modell von sich aus neu, weil eine Anfrage ein anderes `num_ctx` mitbringt,
  ändert sich seine Angabe in `/api/ps`. Der Proxy rechnet die Messung dann im selben Verhältnis
  um und meldet es unter `events`. Abhilfe: `OLLAMA_CONTEXT_LENGTH` auf den Kontext der Clients.
- Mit Agent lädt der Proxy nur, wenn danach laut Agent noch `min_free_mb` frei bleiben, auch wenn
  das Budget mehr erlaubt. Sonst verdrängt er, wartet oder lehnt ab. `/omega/status` zeigt den
  tatsächlich freien Speicher als `free_mb`. Rechner mit Unified Memory (DGX Spark) bleiben bei
  vollem Speicher ganz stehen.
- Alle `reconcile_secs` gleicht der Proxy seine Buchhaltung mit den Engines ab, z. B. nach einem
  Absturz oder wenn Ollama ein Modell selbst entladen hat.
- Auf einem Rechner lädt immer nur ein Modell, über alle Engines hinweg: Ollama, llama.cpp und
  vLLM wissen nichts voneinander, und zwei gleichzeitige Ladevorgänge können zusammen mehr Speicher
  belegen, als da ist (eine DGX Spark bleibt dann ganz stehen). Das gilt auch für Instanzen, die
  schon starteten, als der Proxy sie übernahm, etwa nach seinem Neustart.
- Ein Ladevorgang bei Ollama oder llama.cpp dauert höchstens `load_timeout_secs`. Bei vLLM wartet
  der Proxy so lange, wie der Agent den Start über `startup_timeout_secs` erlaubt. Gibt der Proxy
  auf, bricht er das Laden ab (Modell entladen bzw. Instanz stoppen) und gibt erst dann den
  Rechner für weitere Ladevorgänge frei.
- Der Proxy startet auch, wenn ein Rechner nicht erreichbar ist (z. B. ohne VPN). Er lauscht sofort
  und gleicht danach alle Rechner gleichzeitig ab. Ein nicht erreichbarer Rechner bekommt keine
  Anfragen und fehlt in den Modelllisten, bis ihn ein späterer Abgleich wieder erreicht. Ohne
  `memory_total_mb` holt sich der Proxy den Speicher dann beim Agenten; bis dahin lädt er dort
  nichts. `/omega/status` zeigt solange `"budget_mb": null`.
- Beim Beenden (SIGTERM, z. B. durch systemd bei einem Update, oder Strg-C) nimmt der Proxy keine
  neuen Verbindungen mehr an und lässt laufende Anfragen und Streams fertig werden, höchstens
  60 s lang. Danach bricht er sie ab, bevor systemd ihn nach 90 s hart beendet. Token, die bis
  dahin gemeldet waren, werden gebucht.

## vLLM und Agent

Welche vLLM-Instanzen es gibt und wie sie gestartet werden, steht in der Konfiguration des
**Agenten** (`agent.example.de.toml`), nicht in der des Proxys. Der Proxy kann Instanzen nur beim
Namen starten und stoppen; wer das Agent-Token kennt, kann so keine beliebigen Befehle auf dem
Rechner ausführen. Der Proxy erfährt die Instanzen samt Port und Speicherbedarf vom Agenten.

**Speicher:** Woher der Agent den Speicher nimmt, stellt `[memory] source` in seiner
Konfiguration ein; ohne Angabe sucht er selbst und schreibt die Quelle beim Start ins Log:

| Quelle | Wie | automatisch, wenn |
|---|---|---|
| `nvidia` | `nvidia-smi`, alle GPUs zusammen | es Zahlen liefert (eine DGX Spark meldet keine) |
| `amd` | sysfs des amdgpu-Treibers (`mem_info_vram_total`/`_used`), alle Karten zusammen | eine Karte mit mindestens 4 GB eigenem Speicher da ist; kleinere sind meist APUs |
| `macos` | `sysctl hw.memsize` und `iogpu.wired_limit_mb`, `vm_stat` | der Agent auf macOS läuft |
| `meminfo` | `/proc/meminfo` (MemTotal, MemAvailable) | sonst |

- Auf einem Mac ist Gesamt, was die GPU belegen darf: `iogpu.wired_limit_mb`, sonst die
  Vorgabe von macOS (zwei Drittel des Speichers, ab 36 GB drei Viertel). Frei ist das Kleinere
  aus dieser Grenze abzüglich des fest gebundenen Speichers (geladene Modelle, Kern) und dem
  verfügbaren Systemspeicher. Als belegt meldet der Agent nur den fest gebundenen Speicher, dazu
  das Freie eigens (`free_mb`): Metal legt die Modelle dort ab, und andere Programme verändern
  ihn kaum. So misst der Proxy ein Modell auch dann richtig, wenn nebenbei Programme starten oder
  enden.
- AMD-APUs mit gemeinsamem Speicher (etwa Strix Halo) übergeht die Suche, wenn ihr eigener
  Bereich unter 4 GB liegt; dann zählt `/proc/meminfo`. Ist im BIOS ein großer Bereich fest für
  die GPU reserviert, passt `source = "amd"`.
- Intel-GPUs misst der Agent nicht eigens; integrierte laufen über `/proc/meminfo`.
- Mehrere Karten: Der Agent meldet jede einzeln (Nummer, Name, gesamt, belegt) und die Summe.
  Mit `gpus = [0, 1]` unter `[memory]` zählen nur diese Karten, etwa wenn eine für den Desktop
  reserviert ist; fehlt eine davon, meldet der Agent einen Fehler mit den vorhandenen. Auf der
  Seite „Rechner & Modelle“ steht unter dem Balken der Modelle ein Balken je Karte, so breit wie
  ihr Speicher und gefüllt mit dem, was dort belegt ist; `GET /omega/api/status` nennt sie unter
  `gpus`. Welches Modell auf welcher Karte liegt, entscheiden Ollama und llama.cpp selbst (sie
  verteilen große Modelle auf mehrere Karten); der Proxy plant für sie mit der Summe. Einen
  Aufschlag je Karte braucht es nicht: Der Speicher eines Modells wird beim ersten Laden über den
  Agenten gemessen, samt der Puffer auf jeder Karte.
- vLLM-Instanzen bekommen ihre Karten in `agent.toml` (`gpus = [0, 1]`). Der Agent setzt dann
  `CUDA_VISIBLE_DEVICES` und `HIP_VISIBLE_DEVICES` und ersetzt `{gpus}` im Befehl (etwa für
  `docker run --gpus "device={gpus}"`). Der Proxy verteilt `memory_mb` gleichmäßig auf die Karten
  und lädt nur, wenn jede genug frei hat; dafür verdrängt er zuerst Instanzen auf denselben
  Karten, Instanzen auf anderen Karten nicht. Reicht das nicht, zählen Modelle von Ollama und
  llama.cpp mit, deren Lage er nicht kennt; ob danach genug frei ist, prüft er vor dem Laden noch
  einmal beim Agenten und meldet sonst, welcher Karte wie viel fehlt. Läuft die Wartezeit einer
  Anfrage deshalb ab, nennt auch die Antwort an den Client die Karten und den fehlenden Speicher
  (503), statt nur „ausgelastet“. Passt das Modell auch auf einen leeren Rechner nie (Bedarf samt
  `min_free_mb` größer als der Rechner, oder Teil je Karte größer als die Karte), steht das
  zusätzlich als `model.too_large` im Audit-Log und im Journal: Dann ist meist `memory_mb` in
  `agent.toml` zu groß angegeben.
- Ist eine Quelle eingestellt, gilt nur sie; geht sie nicht, meldet der Agent einen Fehler,
  statt still eine andere zu nehmen.

Schnittstelle des Agenten (alle mit `Authorization: Bearer <token>`):

| Endpunkt | Zweck |
|---|---|
| `GET /v1/memory` | gesamter und belegter Speicher |
| `GET /v1/vllm` | Instanzen mit Zustand (`stopped`, `starting`, `running`, `stopping`, `failed`) und, sobald die `config.json` des Modells zu finden ist, `model` (`architectures`, `sub_configs`, `pooling`, `pooling_task`) für den [Modellkatalog](#modellkatalog) |
| `POST /v1/vllm/start` `{"name": …}` | Instanz starten; bereit, sobald ihr `/health` antwortet |
| `POST /v1/vllm/stop` `{"name": …}` | Instanz stoppen; antwortet, wenn der Prozess beendet ist |

- Der Agent startet jede Instanz in einer eigenen Prozessgruppe und beendet beim Stoppen die
  ganze Gruppe (SIGTERM, nach 30 s SIGKILL), damit keine Kindprozesse von vLLM Speicher belegen.
- Scheitert der Start oder stürzt eine Instanz ab, ist sie `failed`. Wartende Anfragen erhalten
  eine kurze Fehlermeldung; die letzten Zeilen des Logs stehen in der Log-Datei der Instanz und
  im Journal des Agenten, nicht bei den Clients des Proxys. Die nächste Anfrage startet sie neu.
- Beim Beenden stoppt der Agent alle Instanzen.
- Muss der Proxy für ein Modell andere verdrängen, reserviert er den Platz sofort für dieses
  Modell. So belegt ihn keine andere wartende Anfrage, und es wird nicht hin- und hergeladen.

## Lokal testen ohne GPU

`tools/fake_vllm.py` verhält sich nach außen wie `vllm serve` (Ladezeit, `/health`, OpenAI-API
mit Streaming und `usage`, ein Kindprozess wie der EngineCore). In der Agent-Konfiguration:

```toml
[[vllm]]
name = "qwen2.5-0.5b"
port = 8101
memory_mb = 600
command = ["python3", "-I", "tools/fake_vllm.py", "--model", "{name}", "--port", "{port}", "--startup-secs", "4"]
```

Mit `--fail` bricht der Start mit einer simulierten Out-of-Memory-Meldung ab.

## Mitarbeiten und Sicherheit

Wie man mitarbeitet, steht in [CONTRIBUTING.md](../CONTRIBUTING.md). Sicherheitslücken bitte
vertraulich melden, wie in [SECURITY.md](../SECURITY.md) beschrieben, nicht als öffentliches Issue.

## Lizenz

Omega AI Proxy steht unter der MIT-Lizenz (`LICENSE`). Die eingebauten Rust-Crates stehen unter
permissiven Lizenzen (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0 u. a.), die webauthn-Crates
unter der MPL-2.0; sie werden unverändert von crates.io genutzt. Die Schriften IBM Plex stehen
unter der SIL Open Font License (`proxy/ui/fonts/OFL.txt`). `packaging/build-deb.sh` sammelt die
Lizenztexte aller Crates mit `tools/third_party_licenses.py` und legt sie mit `LICENSE` als
`THIRD-PARTY-LICENSES` nach `/usr/share/doc/omega-proxy` bzw. `/usr/share/doc/omega-agent`.
