# Omega AI Proxy

*[English version below](#english)*

**Macht aus einem oder mehreren GPU-Rechnern einen KI-Dienst für viele Menschen:** ein Proxy vor
Ollama, llama.cpp und vLLM mit API-Keys, Kontingenten, Zeitplan und einer Speicherverwaltung,
die Modelle selbst lädt und entlädt. Mit Weboberfläche, auf Deutsch und Englisch.

![Anmeldeseite mit öffentlichem Dashboard: Auslastung der Rechner und Anfragen je Stunde](docs/screenshots/anmeldung.png)

## Worum es geht

Ein starker Rechner wie eine NVIDIA DGX Spark oder ein PC mit großer Grafikkarte kann viele
Modelle bedienen. Sobald ihn mehrere Menschen nutzen sollen, fehlt aber einiges: Wer darf
überhaupt? Wer hat wie viel verbraucht? Welches Modell bleibt geladen, wenn der Speicher knapp
wird? Und wie verhindert man, dass ein Praktikum zur Prüfungszeit alles blockiert?

Der Omega AI Proxy steht vor den Engines und beantwortet genau diese Fragen. Anwendungen
sprechen ihn wie Ollama oder wie die OpenAI-API an; er prüft den Key, das Kontingent und den
Zeitplan, lädt das Modell auf einem passenden Rechner und zählt die Token. Inhalte von Anfragen
und Antworten speichert er nicht.

## Was man bekommt

**Für alle, die Modelle nutzen**

- **Eine Adresse für alles:** `/openai-api/v1` erreicht die Modelle aller Engines und Rechner
  mit einem Key. Die Ollama-API und die Endpunkte der einzelnen Engines bleiben daneben erhalten.
- **Fertige Konfigurationen** für Open WebUI, Continue, Aider, opencode, LibreChat, Python und
  curl: Anwendung und Modell wählen, Datei herunterladen.
- **Welches Modell wofür:** Zu jedem Modell steht, was es versteht (Text, Bild, Video, Audio),
  was es erzeugt (Text, Embedding …) und wofür es gedacht ist; die Engines melden das selbst,
  Administratoren ergänzen es im Modellkatalog.
- **Eigene API-Keys** anlegen, den eigenen Verbrauch sehen, bei Bedarf die nächsten Anfragen
  eines Keys zum Debuggen verschlüsselt aufzeichnen.

**Für alle, die den Dienst betreiben**

- **Speicherverwaltung:** Der Proxy misst, wie viel Speicher ein Modell braucht, lädt es auf dem
  Rechner mit dem meisten Platz, verdrängt ungenutzte Modelle und lässt Anfragen warten, statt
  einen Rechner zu überladen. Mehrere Rechner, mehrere Grafikkarten, Unified Memory.
- **Kontingente** für Gruppen und Personen: Token und Anfragen je Stunde, Tag, Woche, Monat,
  dazu Nutzungszeiten und freigegebene Modelle.
- **Zeitplan:** Modelle für eine Vorlesung oder einen Chatbot garantiert im Speicher halten,
  einen Rechner für eine Prüfung exklusiv reservieren, Wartungsfenster planen.
- **Anmeldung** mit Passkey, Authenticator-App, Link per Mail oder Passwort; Konten über ein
  Verzeichnis (LDAP), Selbstregistrierung oder nur durch Administratoren.
- **Betrieb:** Audit-Log, Dashboards zur Nutzung, Metriken für Prometheus, DSGVO-Auskunft und
  -Löschung, Debian-Pakete und ein Assistent für die Einrichtung.

## Wofür man ihn einsetzt

- **Hochschule und Lehre:** Studierende eines Praktikums bekommen über ihre Gruppe ein
  Kontingent, Lehrende verwalten ihre Gruppen selbst, das Modell für die Vorlesung ist pünktlich
  geladen, und zur Klausur gehört der Rechner einem Kurs. Entstanden ist der Proxy genau dafür,
  an der Fakultät EFI der TH Nürnberg.
- **Firma und Team:** Ein oder mehrere GPU-Server für alle, Anmeldung über das vorhandene
  Verzeichnis, Coding-Assistenten wie Continue oder Aider gegen eigene Modelle statt gegen eine
  Cloud.
- **Homelab:** Ein Rechner im Heimnetz für die Familie oder die eigenen Projekte, Anmeldung mit
  Passwort, ohne HTTPS und ohne Mailserver.

## Einblicke

| | |
|---|---|
| ![Rechner & Modelle: geladene Modelle je Rechner als Balken, mit Engine und Speicher](docs/screenshots/rechner.png) | ![Anwendungen: Konfiguration für Continue mit dem gewählten Modell](docs/screenshots/anwendungen.png) |
| **Rechner & Modelle:** was wo geladen ist und wie viel Speicher es belegt | **Anwendungen:** fertige Konfigurationen für Chat-Oberflächen und Coding-Assistenten |
| ![Zeitplan: Pins, exklusive Nutzung, Modellzeitfenster und Wartung im Wochenkalender](docs/screenshots/zeitplan.png) | ![Nutzung: Anfragen und Token je Tag, Wartezeiten und Top-Nutzer](docs/screenshots/nutzung.png) |
| **Zeitplan:** Pins, exklusive Nutzung, Modellzeitfenster und Wartung | **Nutzung:** Anfragen, Token und Wartezeiten der letzten 30 Tage |

## In 10 Minuten auf einer DGX Spark

Für eine DGX Spark mit DGX OS, Internetzugang und einem Konto mit `sudo`. Die Zeiten sind grobe
Richtwerte; das Herunterladen der Modelle kommt dazu und hängt von Modell und Leitung ab.

**1. Ollama installieren (2 Minuten).** Der Proxy entscheidet, wann Modelle entladen werden;
Ollama lauscht deshalb nur lokal und hält Modelle, bis er sie entlädt.

```sh
curl -fsSL https://ollama.com/install.sh | sh
sudo systemctl edit ollama
#   [Service]
#   Environment="OLLAMA_HOST=127.0.0.1:11434"
#   Environment="OLLAMA_KEEP_ALIVE=-1"
sudo systemctl restart ollama
ollama pull qwen3:8b        # oder ein anderes Modell; dauert je nach Größe länger
```

**2. Werkzeuge zum Bauen (1 Minute).**

```sh
sudo apt install -y build-essential dpkg-dev git
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
. "$HOME/.cargo/env"
```

**3. Optional: llama.cpp mit llama-server (etwa 10 Minuten, nicht in den 10 Minuten oben).**
Neben Ollama kann der Proxy GGUF-Dateien mit llama-server bedienen. Er läuft im Router-Modus:
Alle Dateien eines Verzeichnisses sind Modelle, geladen und entladen werden sie nur auf
Anweisung des Proxys. Gebaut wird mit CUDA für die Grafik der Spark; das Kompilieren dauert.

```sh
sudo apt install -y cmake libcurl4-openssl-dev
git clone https://github.com/ggml-org/llama.cpp
cd llama.cpp
# nvcc liegt unter /usr/local/cuda/bin; fehlt es im PATH: export PATH=/usr/local/cuda/bin:$PATH
cmake -B build -DGGML_CUDA=ON -DCMAKE_CUDA_ARCHITECTURES=native -DBUILD_SHARED_LIBS=OFF
cmake --build build --config Release -j --target llama-server
sudo install -m 0755 build/bin/llama-server /usr/local/bin/llama-server
cd ..
```

Ein Modell hineinlegen: Der Name im Proxy ist der Dateiname ohne `.gguf`, hier
`llamacpp/qwen3-8b`. Den genauen Dateinamen zeigt die Modellseite bei Hugging Face.

```sh
sudo mkdir -p /srv/models/gguf
sudo curl -L -o /srv/models/gguf/qwen3-8b.gguf \
  https://huggingface.co/Qwen/Qwen3-8B-GGUF/resolve/main/Qwen3-8B-Q4_K_M.gguf
```

Als Dienst mit eigenem Benutzer, nur lokal erreichbar:

```sh
sudo useradd --system --no-create-home --shell /usr/sbin/nologin llama
sudo tee /etc/systemd/system/llama-server.service > /dev/null <<'UNIT'
[Unit]
Description=llama-server (Router-Modus für den Omega AI Proxy)
After=network-online.target

[Service]
User=llama
ExecStart=/usr/local/bin/llama-server --host 127.0.0.1 --port 8081 \
  --models-dir /srv/models/gguf --no-models-autoload --models-max 4
Restart=on-failure

[Install]
WantedBy=multi-user.target
UNIT
sudo systemctl daemon-reload
sudo systemctl enable --now llama-server
curl -s http://127.0.0.1:8081/models     # listet qwen3-8b
```

`--models-max` muss mindestens so groß sein, wie Modelle gleichzeitig in den Speicher passen;
den passenden Wert nennt `sudo -u omega omega-proxy -c /etc/omega/config.toml engines` nach
der Einrichtung. Weitere Modelle: Datei nach `/srv/models/gguf` legen, der Proxy findet sie beim
nächsten Abgleich.

**4. Pakete bauen und installieren (5 Minuten).** Gebaut wird auf der Spark selbst, für arm64.

```sh
git clone https://github.com/stephan-rehfeld/omega-ai-proxy.git
cd omega-ai-proxy
packaging/build-deb.sh
sudo apt install ./target/debian/omega-agent_*.deb ./target/debian/omega-proxy_*.deb
```

**5. Agent starten (wenige Sekunden).** Er meldet dem Proxy den Speicher; auf der Spark mit ihrem
Unified Memory über `/proc/meminfo`, das erkennt er selbst.

```sh
sudo systemctl enable --now omega-agent
```

**6. Einrichten (2 Minuten).** Der Assistent findet Ollama, llama-server und den Agenten samt Token, fragt nach
dem Einsatz, der Adresse und dem ersten Administrator und schreibt die Konfiguration.

```sh
sudo omega-proxy init
sudo systemctl enable --now omega-proxy
```

- **Im Heimnetz** („Heimnetz, Anmeldung mit Passwort, ohne HTTPS“) ist die Oberfläche danach
  unter `http://<name-der-spark>:8000/omega/` erreichbar.
- **Mit HTTPS** lauscht der Proxy nur lokal; davor gehört ein Reverse-Proxy, etwa Caddy, der das
  Zertifikat selbst holt:
  ```sh
  sudo apt install -y caddy
  printf 'ai.example.org {\n\treverse_proxy 127.0.0.1:8000\n}\n' | sudo tee /etc/caddy/Caddyfile
  sudo systemctl reload caddy
  ```

**7. Loslegen.** Die Oberfläche öffnen, als der Administrator registrieren, den du im Assistenten
angegeben hast, unter „API-Keys“ einen Key anlegen und unter „Anwendungen“ die Konfiguration für
die eigene Anwendung herunterladen. Oder gleich ausprobieren:

```sh
curl http://<name-der-spark>:8000/openai-api/v1/chat/completions \
  -H "Authorization: Bearer DEIN-API-KEY" -H "Content-Type: application/json" \
  -d '{"model": "ollama/qwen3:8b", "messages": [{"role": "user", "content": "Hallo!"}]}'
```

**8. Sichern.** Alles, was sich nicht neu herstellen lässt, steht in drei Stellen:

| Was | Inhalt | Wie sichern |
|---|---|---|
| `/var/lib/omega/omega.db` | Konten, Gruppen, Kontingente, Keys (nur als Hash), Zeitplan, Nutzung, Audit-Log, Aufzeichnungen (verschlüsselt) | im laufenden Betrieb mit `sqlite3 … ".backup …"`, nicht mit `cp` |
| `/etc/omega/` | `config.toml`, `agent.toml`, `agent.env` (Token des Agenten), je nach Einrichtung `smtp-password`, `metrics-token` | als Archiv; enthält Geheimnisse |
| `/var/lib/omega/recording.key` | Hauptschlüssel der Aufzeichnungen und der Geheimnisse der Authenticator-Apps; ohne ihn startet der Proxy nicht mehr | **getrennt** von der Datenbank, sonst lassen sich Aufzeichnungen aus dem Backup entschlüsseln |

```sh
sudo apt install -y sqlite3
sudo install -d -m 0700 /root/omega-backup
sudo sqlite3 /var/lib/omega/omega.db ".backup '/root/omega-backup/omega.db'"
sudo tar czf /root/omega-backup/etc-omega.tar.gz -C / etc/omega var/lib/omega/mail
# recording.key ändert sich nie: einmal woanders ablegen, etwa im Passwortmanager
sudo cat /var/lib/omega/recording.key
```

Nicht nötig sind die Modelle (lassen sich neu laden), die Logs und `/var/cache/omega-agent`.
Bearbeitete Mailvorlagen liegen in `/var/lib/omega/mail/` und sind oben im Archiv. Passkeys
gelten nur für den Hostnamen aus `public_url`; nach einer Wiederherstellung auf einem anderen
Namen müssen alle sie neu einrichten. Wiederherstellen und Docker: siehe
[Handbuch](docs/handbuch.md#sichern-und-wiederherstellen).

**Wie es weitergeht**

- Weitere Sparks oder GPU-Rechner: dort nur `omega-agent` installieren und
  `sudo omega-agent init` ausführen; es gibt den Abschnitt für die Konfiguration des Proxys aus.
- vLLM-Instanzen, etwa mit dem NVIDIA-Container für die Spark, kommen in
  `/etc/omega/agent.toml` (Beispiele in [`agent.example.de.toml`](agent.example.de.toml)).
- llama-server erst nach der Einrichtung dazugenommen: beim Rechner in
  `/etc/omega/config.toml` die Zeile `llamacpp = { url = "http://127.0.0.1:8081" }` ergänzen oder
  `sudo omega-proxy init` erneut ausführen, dann `sudo systemctl restart omega-proxy`.
- Kontingente, Zeitplan, LDAP, Mail und Metriken: siehe [Handbuch](docs/handbuch.md).

## Große Modelle mit vLLM: Qwen3.8 Flash Next und Kolibri 1

So laufen zwei große Modelle auf einer DGX Spark: **Qwen3.8 Flash Next** (NVIDIAs FP4-Fassung für
eine einzelne Spark, belegt etwa 100 GB) und **Kolibri 1** von Aleph Alpha (etwa 86 GB). Beide
laufen als Container, die der Agent startet und stoppt; im Proxy ist nichts einzutragen, er
erfährt die Instanzen vom Agenten.

> **Beide passen nicht gleichzeitig in die 128 GB der Spark.** Der Proxy verdrängt das eine, um
> das andere zu laden, und das dauert jedes Mal einige Minuten. Für den Alltag eines davon mit
> einem Pin im Zeitplan geladen halten und das andere nur gezielt nutzen.

**1. Images holen.** DGX OS bringt Docker und das NVIDIA Container Toolkit mit; der Agent darf
Docker nutzen (das Paket nimmt `omega-agent` in die Gruppe `docker` auf).

```sh
docker pull eugr/spark-vllm-b12x:latest      # vLLM mit b12x-Kerneln für die Spark (Qwen)
docker pull vllm/vllm-openai:v0.33.0         # offizielles vLLM, kann Kolibri ab 0.33 ohne Plugin
docker image inspect eugr/spark-vllm-b12x:latest vllm/vllm-openai:v0.33.0 \
  --format '{{.RepoTags}} {{.Architecture}}'   # beide müssen arm64 sein
```

**2. Verzeichnisse anlegen.** Die Modelle liegen als Cache von Hugging Face unter
`/srv/models/hf`, die Container legen kompilierte Kernel in `/var/cache/omega-agent` ab.

```sh
sudo install -d -o omega-agent -g omega-agent -m 0755 /srv/models/hf \
  /var/cache/omega-agent/vllm /var/cache/omega-agent/flashinfer \
  /var/cache/omega-agent/triton /var/cache/omega-agent/b12x
df -h /srv/models          # etwa 180 GB frei?
```

**3. Modelle herunterladen (je nach Leitung eine bis mehrere Stunden).** Dafür braucht es `hf`
von Hugging Face. Die Container laufen mit `HF_HUB_OFFLINE=1`, die Modelle müssen also vorher
vollständig da sein.

> **Direkt in den Cache laden, nicht in ein anderes Verzeichnis und dann verschieben.** Neuere
> Versionen von `hf` legen die Gewichte in einen gemeinsamen Ordner `hub/blobs`; die Dateien im
> Modellordner sind nur Links dorthin (`../../../blobs/…`). Wer nur den Modellordner verschiebt,
> hat danach Links ins Leere, und vLLM bricht beim Laden mit `FileNotFoundError` ab.

```sh
sudo apt install -y pipx && pipx install huggingface_hub && pipx ensurepath   # danach neue Shell
sudo chown -R "$USER" /srv/models/hf                                         # vorübergehend dir
HF_HOME=/srv/models/hf hf download nvidia/Qwen3.8-Flash-Next-FP4-Local       # ~102 GB, alle Dateien
HF_HOME=/srv/models/hf hf download Aleph-Alpha/Kolibri-1                     # ~78 GB
sudo chown -R omega-agent:omega-agent /srv/models/hf                         # zurück an den Agenten

# Prüfen: Größe stimmt, und die beiden find-Befehle geben nichts aus (keine Links ins Leere)
du -shL /srv/models/hf/hub/models--*/snapshots
find -L /srv/models/hf/hub/models--nvidia--Qwen3.8-Flash-Next-FP4-Local/snapshots -type l
find -L /srv/models/hf/hub/models--Aleph-Alpha--Kolibri-1/snapshots -type l
```

Bricht ein Download ab, denselben Befehl noch einmal ausführen; `hf` lädt nur, was fehlt.

**4. Instanzen beim Agenten eintragen.** In `/etc/omega/agent.toml` anhängen und den Agenten neu
starten. Qwen lauscht über `--network host` direkt auf `127.0.0.1:8110`, Kolibri über eine
Portfreigabe auf `127.0.0.1:8120`; beide Ports müssen frei sein.

```toml
[[vllm]]
name = "qwen3.8-flash-next"
port = 8110
# --gpu-memory-utilization 0.8; nach dem ersten Start mit dem gemessenen Wert ersetzen
memory_mb = 100000
# Erster Start kompiliert Kernel; danach senken
startup_timeout_secs = 3600
command = [
  "docker", "run", "--rm", "--name", "vllm-{name}",
  "--gpus", "all", "--ipc", "host", "--network", "host", "--shm-size=16g",
  "--ulimit", "memlock=-1", "--ulimit", "stack=67108864",
  "--security-opt", "seccomp=unconfined", "--security-opt", "apparmor=unconfined",
  "-v", "/srv/models/hf:/root/.cache/huggingface",
  "-v", "/var/cache/omega-agent/vllm:/root/.cache/vllm",
  "-v", "/var/cache/omega-agent/flashinfer:/root/.cache/flashinfer",
  "-v", "/var/cache/omega-agent/triton:/root/.triton",
  "-v", "/var/cache/omega-agent/b12x:/root/.cache/b12x",
  "-e", "HF_HUB_OFFLINE=1",
  "-e", "VLLM_PLE_TABLE_MEMORY=disk", "-e", "B12X_DISK_BACKEND=io_uring",
  "-e", "CUTE_DSL_ARCH=sm_121a", "-e", "SAFETENSORS_FAST_GPU=1",
  "-e", "VLLM_WORKER_MULTIPROC_METHOD=spawn", "-e", "VLLM_SSM_CONV_STATE_LAYOUT=DS",
  "-e", "VLLM_USE_AOT_COMPILE=1", "-e", "VLLM_USE_MEGA_AOT_ARTIFACT=1",
  "-e", "VLLM_USE_V2_MODEL_RUNNER=1", "-e", "B12X_POLICY_MODE=auto",
  "-e", "VLLM_MXFP8_LM_HEAD=1", "-e", "VLLM_B12X_MOE_FP4_LAYER_MAX_INPUT_SCALE=w13",
  "-e", "VLLM_B12X_MOE_FP4_FORCE_A16=1", "-e", "B12X_W4A16_A4_PREFILL=1",
  "eugr/spark-vllm-b12x:latest",
  "vllm", "serve", "nvidia/Qwen3.8-Flash-Next-FP4-Local",
  "--served-model-name", "{name}", "--host", "127.0.0.1", "--port", "{port}",
  "--tensor-parallel-size", "1", "--pipeline-parallel-size", "1",
  "--mamba-cache-mode", "align", "--enable-prefix-caching", "--enable-chunked-prefill",
  "--dtype", "bfloat16", "--kv-cache-dtype", "fp8", "--quantization", "modelopt_mixed",
  "--block-size", "16", "--load-format", "b12x",
  "--max-model-len", "262144", "--max-num-seqs", "8", "--max-num-batched-tokens", "4096",
  "--speculative-config", '{"method":"mtp","num_speculative_tokens":4}',
  "--gdn-decode-kernel", "b12x", "--linear-backend", "b12x", "--moe-backend", "b12x",
  "--no-enable-flashinfer-autotune", "--mm-encoder-tp-mode", "data",
  "--reasoning-parser", "qwen3", "--tool-call-parser", "qwen3_xml", "--enable-auto-tool-choice",
  "--compilation-config", '{"pass_config":{"fuse_act_quant":true}}',
  "--gpu-memory-utilization", "0.8",
]
stop_command = ["docker", "stop", "--time", "60", "vllm-{name}"]

[[vllm]]
name = "kolibri-1"
port = 8120
# Anteil laut --gpu-memory-utilization (0.70 von ~120 GiB)
memory_mb = 86000
# Erster Start: Laden ~7,5 min plus Kompilieren
startup_timeout_secs = 1800
command = ["docker", "run", "--rm", "--name", "vllm-{name}", "--gpus", "all", "--ipc=host",
           "-p", "127.0.0.1:{port}:8000", "-v", "/srv/models/hf:/root/.cache/huggingface",
           "-v", "/var/cache/omega-agent/vllm:/root/.cache/vllm",
           "-v", "/var/cache/omega-agent/flashinfer:/root/.cache/flashinfer",
           "-v", "/var/cache/omega-agent/triton:/root/.triton",
           "-v", "/var/cache/omega-agent/b12x:/root/.cache/b12x",
           "-e", "HF_HUB_OFFLINE=1", "-e", "VLLM_USE_DEEP_GEMM=0",
           "vllm/vllm-openai:v0.33.0",
           "--model", "Aleph-Alpha/Kolibri-1", "--served-model-name", "{name}",
           "--kv-cache-dtype", "fp8", "--gpu-memory-utilization", "0.70",
           "--max-model-len", "262144", "--max-num-seqs", "8",
           "--enable-prefix-caching", "--enable-prompt-tokens-details",
           "--reasoning-parser", "hf", "--tool-call-parser", "hf", "--enable-auto-tool-choice"]
stop_command = ["docker", "stop", "vllm-{name}"]
```

```sh
sudo systemctl restart omega-agent
```

**5. Erster Start.** Die erste Anfrage an ein Modell startet seinen Container. Beim allerersten
Mal kompilieren die Container ihre Kernel, deshalb die langen `startup_timeout_secs`; danach
liegen sie in `/var/cache/omega-agent`, und Qwen ist in etwa 4 bis 5 Minuten bereit, Kolibri in
etwa 8. Wer zusehen will: `sudo tail -f /var/log/omega-agent/qwen3.8-flash-next.log`.

```sh
curl -m 3600 http://<name-der-spark>:8000/openai-api/v1/chat/completions \
  -H "Authorization: Bearer DEIN-API-KEY" -H "Content-Type: application/json" \
  -d '{"model": "vllm/qwen3.8-flash-next", "messages": [{"role": "user", "content": "Hallo!"}],
       "chat_template_kwargs": {"enable_thinking": false}}'
```

- `memory_mb` ist eine Schätzung aus `--gpu-memory-utilization`. Nach dem ersten Start zeigt
  „Rechner & Modelle“, was die Instanz tatsächlich belegt; diesen Wert eintragen.
- `chat_template_kwargs` mit `enable_thinking: false` schaltet das Nachdenken von Qwen ab, wenn
  eine Anwendung schnelle, kurze Antworten braucht.
- Läuft ein Container nicht an, steht der Grund am Ende von
  `/var/log/omega-agent/<name>.log`.

## Andere Rechner und Wege

- **Andere Linux-Rechner** (amd64 oder arm64, NVIDIA, AMD oder nur CPU): wie oben, die Pakete
  werden für die Architektur des Rechners gebaut.
- **Ohne Paket:** `cargo build --release` und `omega-proxy init` im gewünschten Verzeichnis.
- **Fertige Pakete und Docker:** Zu jeder Version gibt es auf GitHub Debian-Pakete und Binaries
  für amd64 und arm64 sowie das Image `ghcr.io/stephan-rehfeld/omega-proxy`; `docker/compose.yml` startet
  Proxy und Ollama ([Handbuch](docs/handbuch.md#docker)).
- **Fertige Konfigurationen** für Heimnetz, HTTPS mit Mail, Verzeichnis und Team liegen in
  [`examples/de/`](examples/de/README.md).

**Noch nicht auf echter Hardware erprobt** sind das Docker-Image, AMD-Grafikkarten und mehrere
GPUs je Rechner. Der Code dafür ist getestet, im Betrieb läuft der Proxy aber bisher auf DGX
Sparks. Rückmeldungen dazu sind willkommen.

## Dokumentation

| | |
|---|---|
| [Handbuch](docs/handbuch.md) ([English](docs/handbook.md)) | alle Funktionen, Einstellungen, Kommandozeile und Verwaltungs-API |
| [Beispielkonfigurationen](examples/de/README.md) ([English](examples/README.md)) | Heimnetz, HTTPS mit Mail, Verzeichnis, Team |
| [config.example.de.toml](config.example.de.toml), [agent.example.de.toml](agent.example.de.toml) | alle Einstellungen mit Erklärung ([English](config.example.toml), [English](agent.example.toml)) |
| [CHANGELOG.md](CHANGELOG.md) | was sich in welcher Version geändert hat |
| [CONTRIBUTING.md](CONTRIBUTING.md) | mitarbeiten, bauen und testen |
| [SECURITY.md](SECURITY.md) | Sicherheitslücken vertraulich melden |

## Lizenz

MIT, siehe [LICENSE](LICENSE). Die eingebauten Bibliotheken und Schriften stehen unter eigenen,
freien Lizenzen; Einzelheiten im [Handbuch](docs/handbuch.md#lizenz).

## Entstehung

Diese Software wurde agentisch entwickelt, mit Claude (Opus 5.5 und Fable 5.2), Grok (Grok 4.7)
und opencode (Qwen3.8 Flash Next).

---

<a id="english"></a>

# Omega AI Proxy (English)

**Turns one or more GPU machines into an AI service for many people:** a proxy in front of
Ollama, llama.cpp and vLLM with API keys, quotas, a schedule and memory management that loads
and unloads models by itself. With a web interface in English and German.

![Sign-in page with the public dashboard: machine utilisation and requests per hour](docs/screenshots/anmeldung-en.png)

## What it is about

A powerful machine such as an NVIDIA DGX Spark or a PC with a large graphics card can serve many
models. As soon as several people are supposed to use it, a few things are missing: Who may use
it at all? Who has used how much? Which model stays loaded when memory runs short? And how do
you keep a lab course from blocking everything during exams?

The Omega AI Proxy sits in front of the engines and answers exactly these questions.
Applications talk to it like Ollama or like the OpenAI API; it checks the key, the quota and the
schedule, loads the model on a suitable machine and counts the tokens. It does not store the
contents of requests and responses.

## What you get

**For everyone who uses models**

- **One address for everything:** `/openai-api/v1` reaches the models of all engines and
  machines with one key. The Ollama API and the endpoints of the individual engines remain
  available alongside.
- **Ready-made configurations** for Open WebUI, Continue, Aider, opencode, LibreChat, Python and
  curl: choose the application and the model, download the file.
- **Your own API keys:** create them, see your own usage and, if needed, record the next requests
  of a key, encrypted, for debugging.

**For everyone who runs the service**

- **Memory management:** the proxy measures how much memory a model needs, loads it on the
  machine with the most room, evicts unused models and lets requests wait instead of overloading
  a machine. Several machines, several graphics cards, unified memory.
- **Quotas** for groups and people: tokens and requests per hour, day, week and month, plus usage
  times and permitted models.
- **Schedule:** keep models for a lecture or a chatbot guaranteed in memory, reserve a machine
  exclusively for an exam, plan maintenance windows.
- **Sign-in** with passkey, authenticator app, link by mail or password; accounts from a
  directory (LDAP), self-registration or created by administrators only.
- **Operations:** audit log, usage dashboards, Prometheus metrics, GDPR report and deletion,
  Debian packages and a setup wizard.

## What to use it for

- **University and teaching:** students in a lab course get a quota through their group,
  lecturers manage their groups themselves, the model for the lecture is loaded on time, and
  during the exam the machine belongs to one course. The proxy was built for exactly this, at
  the Faculty EFI of TH Nürnberg.
- **Company and team:** one or more GPU servers for everyone, sign-in through the existing
  directory, coding assistants such as Continue or Aider against your own models instead of a
  cloud.
- **Homelab:** one machine on the home network for the family or your own projects, sign-in with
  a password, without HTTPS and without a mail server.

## A look inside

| | |
|---|---|
| ![Machines & models: loaded models per machine as bars, with engine and memory](docs/screenshots/rechner-en.png) | ![Applications: configuration for Continue with the chosen model](docs/screenshots/anwendungen-en.png) |
| **Machines & models:** what is loaded where and how much memory it uses | **Applications:** ready-made configurations for chat interfaces and coding assistants |
| ![Schedule: pins, exclusive use, model windows and maintenance in the weekly calendar](docs/screenshots/zeitplan-en.png) | ![Usage: requests and tokens per day, waiting times and top users](docs/screenshots/nutzung-en.png) |
| **Schedule:** pins, exclusive use, model windows and maintenance | **Usage:** requests, tokens and waiting times of the last 30 days |

## Up and running on a DGX Spark in 10 minutes

For a DGX Spark with DGX OS, internet access and an account with `sudo`. The times are rough
estimates; downloading the models comes on top and depends on the model and the connection.

**1. Install Ollama (2 minutes).** The proxy decides when models are unloaded; Ollama therefore
listens only locally and keeps models until the proxy unloads them.

```sh
curl -fsSL https://ollama.com/install.sh | sh
sudo systemctl edit ollama
#   [Service]
#   Environment="OLLAMA_HOST=127.0.0.1:11434"
#   Environment="OLLAMA_KEEP_ALIVE=-1"
sudo systemctl restart ollama
ollama pull qwen3:8b        # or another model; takes longer depending on its size
```

**2. Build tools (1 minute).**

```sh
sudo apt install -y build-essential dpkg-dev git
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
. "$HOME/.cargo/env"
```

**3. Optional: llama.cpp with llama-server (about 10 minutes, not included in the 10 minutes
above).** Besides Ollama, the proxy can serve GGUF files with llama-server. It runs in router
mode: every file in a directory is a model, and models are loaded and unloaded only when the
proxy says so. It is built with CUDA for the Spark's GPU; compiling takes a while.

```sh
sudo apt install -y cmake libcurl4-openssl-dev
git clone https://github.com/ggml-org/llama.cpp
cd llama.cpp
# nvcc lives in /usr/local/cuda/bin; if it is not in your PATH: export PATH=/usr/local/cuda/bin:$PATH
cmake -B build -DGGML_CUDA=ON -DCMAKE_CUDA_ARCHITECTURES=native -DBUILD_SHARED_LIBS=OFF
cmake --build build --config Release -j --target llama-server
sudo install -m 0755 build/bin/llama-server /usr/local/bin/llama-server
cd ..
```

Add a model: in the proxy, its name is the file name without `.gguf`, here `llamacpp/qwen3-8b`.
The exact file name is shown on the model's page at Hugging Face.

```sh
sudo mkdir -p /srv/models/gguf
sudo curl -L -o /srv/models/gguf/qwen3-8b.gguf \
  https://huggingface.co/Qwen/Qwen3-8B-GGUF/resolve/main/Qwen3-8B-Q4_K_M.gguf
```

As a service with its own user, reachable only locally:

```sh
sudo useradd --system --no-create-home --shell /usr/sbin/nologin llama
sudo tee /etc/systemd/system/llama-server.service > /dev/null <<'UNIT'
[Unit]
Description=llama-server (router mode for the Omega AI Proxy)
After=network-online.target

[Service]
User=llama
ExecStart=/usr/local/bin/llama-server --host 127.0.0.1 --port 8081 \
  --models-dir /srv/models/gguf --no-models-autoload --models-max 4
Restart=on-failure

[Install]
WantedBy=multi-user.target
UNIT
sudo systemctl daemon-reload
sudo systemctl enable --now llama-server
curl -s http://127.0.0.1:8081/models     # lists qwen3-8b
```

`--models-max` must be at least as large as the number of models that fit into memory at the
same time; after the setup, `sudo -u omega omega-proxy -c /etc/omega/config.toml engines` shows
the right value. More models: put the file into `/srv/models/gguf`, the proxy finds it at its
next reconciliation.

**4. Build and install the packages (5 minutes).** They are built on the Spark itself, for
arm64.

```sh
git clone https://github.com/stephan-rehfeld/omega-ai-proxy.git
cd omega-ai-proxy
packaging/build-deb.sh
sudo apt install ./target/debian/omega-agent_*.deb ./target/debian/omega-proxy_*.deb
```

**5. Start the agent (a few seconds).** It reports the memory to the proxy; on the Spark with its
unified memory through `/proc/meminfo`, which it detects by itself.

```sh
sudo systemctl enable --now omega-agent
```

**6. Set up (2 minutes).** The wizard finds Ollama, llama-server and the agent including its
token, asks for the kind of deployment, the address and the first administrator, and writes the
configuration.

```sh
sudo omega-proxy init
sudo systemctl enable --now omega-proxy
```

- **On the home network** ("home network, sign-in with password, without HTTPS"; the wizard
  speaks the system language) the interface is then available at
  `http://<name-of-the-spark>:8000/omega/`.
- **With HTTPS** the proxy listens only locally; put a reverse proxy in front of it, for example
  Caddy, which obtains the certificate by itself:
  ```sh
  sudo apt install -y caddy
  printf 'ai.example.org {\n\treverse_proxy 127.0.0.1:8000\n}\n' | sudo tee /etc/caddy/Caddyfile
  sudo systemctl reload caddy
  ```

**7. Get started.** Open the interface, register as the administrator you entered in the wizard,
create a key under "API keys" and download the configuration for your application under
"Applications". Or try it right away:

```sh
curl http://<name-of-the-spark>:8000/openai-api/v1/chat/completions \
  -H "Authorization: Bearer YOUR-API-KEY" -H "Content-Type: application/json" \
  -d '{"model": "ollama/qwen3:8b", "messages": [{"role": "user", "content": "Hello!"}]}'
```

**8. Back up.** Everything that cannot be recreated is in three places:

| What | Content | How to back up |
|---|---|---|
| `/var/lib/omega/omega.db` | accounts, groups, quotas, keys (only as hashes), schedule, usage, audit log, recordings (encrypted) | while running with `sqlite3 … ".backup …"`, not with `cp` |
| `/etc/omega/` | `config.toml`, `agent.toml`, `agent.env` (the agent's token), depending on the setup `smtp-password`, `metrics-token` | as an archive; contains secrets |
| `/var/lib/omega/recording.key` | master key of the recordings and of the authenticator app secrets; without it the proxy no longer starts | **separately** from the database, otherwise recordings in the backup can be decrypted |

```sh
sudo apt install -y sqlite3
sudo install -d -m 0700 /root/omega-backup
sudo sqlite3 /var/lib/omega/omega.db ".backup '/root/omega-backup/omega.db'"
sudo tar czf /root/omega-backup/etc-omega.tar.gz -C / etc/omega var/lib/omega/mail
# recording.key never changes: store it once somewhere else, for example in a password manager
sudo cat /var/lib/omega/recording.key
```

Not needed: the models (they can be downloaded again), the logs and `/var/cache/omega-agent`.
Edited mail templates are in `/var/lib/omega/mail/` and included in the archive above. Passkeys
only work for the host name from `public_url`; after restoring under a different name, everyone
has to set them up again. Restoring and Docker: see the
[handbook](docs/handbook.md#backup-and-restore).

**What comes next**

- More Sparks or GPU machines: install only `omega-agent` there and run `sudo omega-agent init`;
  it prints the section for the proxy's configuration.
- vLLM instances, for example with the NVIDIA container for the Spark, go into
  `/etc/omega/agent.toml` (examples in [`agent.example.toml`](agent.example.toml)).
- llama-server added only after the setup: add the line
  `llamacpp = { url = "http://127.0.0.1:8081" }` to the machine in `/etc/omega/config.toml` or
  run `sudo omega-proxy init` again, then `sudo systemctl restart omega-proxy`.
- Quotas, schedule, LDAP, mail and metrics: see the [handbook](docs/handbook.md).

## Large models with vLLM: Qwen3.8 Flash Next and Kolibri 1

This is how two large models run on a DGX Spark: **Qwen3.8 Flash Next** (NVIDIA's FP4 version
for a single Spark, uses about 100 GB) and **Kolibri 1** by Aleph Alpha (about 86 GB). Both run
as containers that the agent starts and stops; nothing needs to be added to the proxy, which
learns about the instances from the agent.

> **Both do not fit into the Spark's 128 GB at the same time.** The proxy evicts one to load the
> other, and that takes several minutes each time. For everyday use, keep one of them loaded with
> a pin in the schedule and use the other only on purpose.

**1. Pull the images.** DGX OS comes with Docker and the NVIDIA Container Toolkit; the agent may
use Docker (the package adds `omega-agent` to the `docker` group).

```sh
docker pull eugr/spark-vllm-b12x:latest      # vLLM with b12x kernels for the Spark (Qwen)
docker pull vllm/vllm-openai:v0.33.0         # official vLLM, runs Kolibri without a plugin from 0.33
docker image inspect eugr/spark-vllm-b12x:latest vllm/vllm-openai:v0.33.0 \
  --format '{{.RepoTags}} {{.Architecture}}'   # both must be arm64
```

**2. Create the directories.** The models live as a Hugging Face cache in `/srv/models/hf`; the
containers store compiled kernels in `/var/cache/omega-agent`.

```sh
sudo install -d -o omega-agent -g omega-agent -m 0755 /srv/models/hf \
  /var/cache/omega-agent/vllm /var/cache/omega-agent/flashinfer \
  /var/cache/omega-agent/triton /var/cache/omega-agent/b12x
df -h /srv/models          # about 180 GB free?
```

**3. Download the models (one to several hours, depending on the connection).** This needs `hf`
from Hugging Face. The containers run with `HF_HUB_OFFLINE=1`, so the models must be complete
beforehand.

> **Download directly into the cache; do not download elsewhere and move it.** Newer versions of
> `hf` put the weights into a shared `hub/blobs` folder; the files in the model folder are only
> links to it (`../../../blobs/…`). Moving only the model folder leaves links pointing nowhere,
> and vLLM aborts while loading with `FileNotFoundError`.

```sh
sudo apt install -y pipx && pipx install huggingface_hub && pipx ensurepath   # then open a new shell
sudo chown -R "$USER" /srv/models/hf                                         # temporarily yours
HF_HOME=/srv/models/hf hf download nvidia/Qwen3.8-Flash-Next-FP4-Local       # ~102 GB, all files
HF_HOME=/srv/models/hf hf download Aleph-Alpha/Kolibri-1                     # ~78 GB
sudo chown -R omega-agent:omega-agent /srv/models/hf                         # back to the agent

# Check: the sizes are right, and both find commands print nothing (no links pointing nowhere)
du -shL /srv/models/hf/hub/models--*/snapshots
find -L /srv/models/hf/hub/models--nvidia--Qwen3.8-Flash-Next-FP4-Local/snapshots -type l
find -L /srv/models/hf/hub/models--Aleph-Alpha--Kolibri-1/snapshots -type l
```

If a download aborts, run the same command again; `hf` only fetches what is missing.

**4. Add the instances to the agent.** Append to `/etc/omega/agent.toml` and restart the agent.
Qwen listens directly on `127.0.0.1:8110` through `--network host`, Kolibri on `127.0.0.1:8120`
through a port mapping; both ports must be free.

```toml
[[vllm]]
name = "qwen3.8-flash-next"
port = 8110
# --gpu-memory-utilization 0.8; replace with the measured value after the first start
memory_mb = 100000
# The first start compiles kernels; lower it afterwards
startup_timeout_secs = 3600
command = [
  "docker", "run", "--rm", "--name", "vllm-{name}",
  "--gpus", "all", "--ipc", "host", "--network", "host", "--shm-size=16g",
  "--ulimit", "memlock=-1", "--ulimit", "stack=67108864",
  "--security-opt", "seccomp=unconfined", "--security-opt", "apparmor=unconfined",
  "-v", "/srv/models/hf:/root/.cache/huggingface",
  "-v", "/var/cache/omega-agent/vllm:/root/.cache/vllm",
  "-v", "/var/cache/omega-agent/flashinfer:/root/.cache/flashinfer",
  "-v", "/var/cache/omega-agent/triton:/root/.triton",
  "-v", "/var/cache/omega-agent/b12x:/root/.cache/b12x",
  "-e", "HF_HUB_OFFLINE=1",
  "-e", "VLLM_PLE_TABLE_MEMORY=disk", "-e", "B12X_DISK_BACKEND=io_uring",
  "-e", "CUTE_DSL_ARCH=sm_121a", "-e", "SAFETENSORS_FAST_GPU=1",
  "-e", "VLLM_WORKER_MULTIPROC_METHOD=spawn", "-e", "VLLM_SSM_CONV_STATE_LAYOUT=DS",
  "-e", "VLLM_USE_AOT_COMPILE=1", "-e", "VLLM_USE_MEGA_AOT_ARTIFACT=1",
  "-e", "VLLM_USE_V2_MODEL_RUNNER=1", "-e", "B12X_POLICY_MODE=auto",
  "-e", "VLLM_MXFP8_LM_HEAD=1", "-e", "VLLM_B12X_MOE_FP4_LAYER_MAX_INPUT_SCALE=w13",
  "-e", "VLLM_B12X_MOE_FP4_FORCE_A16=1", "-e", "B12X_W4A16_A4_PREFILL=1",
  "eugr/spark-vllm-b12x:latest",
  "vllm", "serve", "nvidia/Qwen3.8-Flash-Next-FP4-Local",
  "--served-model-name", "{name}", "--host", "127.0.0.1", "--port", "{port}",
  "--tensor-parallel-size", "1", "--pipeline-parallel-size", "1",
  "--mamba-cache-mode", "align", "--enable-prefix-caching", "--enable-chunked-prefill",
  "--dtype", "bfloat16", "--kv-cache-dtype", "fp8", "--quantization", "modelopt_mixed",
  "--block-size", "16", "--load-format", "b12x",
  "--max-model-len", "262144", "--max-num-seqs", "8", "--max-num-batched-tokens", "4096",
  "--speculative-config", '{"method":"mtp","num_speculative_tokens":4}',
  "--gdn-decode-kernel", "b12x", "--linear-backend", "b12x", "--moe-backend", "b12x",
  "--no-enable-flashinfer-autotune", "--mm-encoder-tp-mode", "data",
  "--reasoning-parser", "qwen3", "--tool-call-parser", "qwen3_xml", "--enable-auto-tool-choice",
  "--compilation-config", '{"pass_config":{"fuse_act_quant":true}}',
  "--gpu-memory-utilization", "0.8",
]
stop_command = ["docker", "stop", "--time", "60", "vllm-{name}"]

[[vllm]]
name = "kolibri-1"
port = 8120
# Share according to --gpu-memory-utilization (0.70 of ~120 GiB)
memory_mb = 86000
# First start: loading ~7.5 min plus compiling
startup_timeout_secs = 1800
command = ["docker", "run", "--rm", "--name", "vllm-{name}", "--gpus", "all", "--ipc=host",
           "-p", "127.0.0.1:{port}:8000", "-v", "/srv/models/hf:/root/.cache/huggingface",
           "-v", "/var/cache/omega-agent/vllm:/root/.cache/vllm",
           "-v", "/var/cache/omega-agent/flashinfer:/root/.cache/flashinfer",
           "-v", "/var/cache/omega-agent/triton:/root/.triton",
           "-v", "/var/cache/omega-agent/b12x:/root/.cache/b12x",
           "-e", "HF_HUB_OFFLINE=1", "-e", "VLLM_USE_DEEP_GEMM=0",
           "vllm/vllm-openai:v0.33.0",
           "--model", "Aleph-Alpha/Kolibri-1", "--served-model-name", "{name}",
           "--kv-cache-dtype", "fp8", "--gpu-memory-utilization", "0.70",
           "--max-model-len", "262144", "--max-num-seqs", "8",
           "--enable-prefix-caching", "--enable-prompt-tokens-details",
           "--reasoning-parser", "hf", "--tool-call-parser", "hf", "--enable-auto-tool-choice"]
stop_command = ["docker", "stop", "vllm-{name}"]
```

```sh
sudo systemctl restart omega-agent
```

**5. First start.** The first request to a model starts its container. On the very first start
the containers compile their kernels, hence the long `startup_timeout_secs`; afterwards they are
kept in `/var/cache/omega-agent`, and Qwen is ready in about 4 to 5 minutes, Kolibri in about 8.
To watch: `sudo tail -f /var/log/omega-agent/qwen3.8-flash-next.log`.

```sh
curl -m 3600 http://<name-of-the-spark>:8000/openai-api/v1/chat/completions \
  -H "Authorization: Bearer YOUR-API-KEY" -H "Content-Type: application/json" \
  -d '{"model": "vllm/qwen3.8-flash-next", "messages": [{"role": "user", "content": "Hello!"}],
       "chat_template_kwargs": {"enable_thinking": false}}'
```

- `memory_mb` is an estimate from `--gpu-memory-utilization`. After the first start, "Machines &
  models" shows what the instance actually uses; enter that value.
- `chat_template_kwargs` with `enable_thinking: false` turns off Qwen's thinking when an
  application needs quick, short answers.
- If a container does not start, the reason is at the end of `/var/log/omega-agent/<name>.log`.

## Other machines and ways

- **Other Linux machines** (amd64 or arm64, NVIDIA, AMD or CPU only): as above; the packages are
  built for the machine's architecture.
- **Without a package:** `cargo build --release` and `omega-proxy init` in the directory of your
  choice.
- **Ready-made packages and Docker:** every release on GitHub comes with Debian packages and
  binaries for amd64 and arm64 and the image `ghcr.io/stephan-rehfeld/omega-proxy`; `docker/compose.yml`
  starts proxy and Ollama ([handbook](docs/handbook.md#docker)).
- **Ready-made configurations** for home network, HTTPS with mail, directory and team are in
  [`examples/`](examples/README.md).

**Not yet tried on real hardware:** the Docker image, AMD graphics cards and several GPUs per
machine. The code for them is tested, but so far the proxy runs in production on DGX Sparks.
Reports are welcome.

## Documentation

| | |
|---|---|
| [Handbook](docs/handbook.md) ([Deutsch](docs/handbuch.md)) | all functions, settings, command line and management API |
| [Example configurations](examples/README.md) ([Deutsch](examples/de/README.md)) | home network, HTTPS with mail, directory, team |
| [config.example.toml](config.example.toml), [agent.example.toml](agent.example.toml) | all settings with explanations ([Deutsch](config.example.de.toml), [Deutsch](agent.example.de.toml)) |
| [CHANGELOG.md](CHANGELOG.md) | what changed in which version |
| [CONTRIBUTING.md](CONTRIBUTING.md) | contributing, building and testing (German and English) |
| [SECURITY.md](SECURITY.md) | reporting vulnerabilities privately (German and English) |

## License

MIT, see [LICENSE](LICENSE). The bundled libraries and fonts are under their own free licenses;
details in the [handbook](docs/handbook.md#license).

## How it was made

This software was developed agentically, with Claude (Opus 5.5 and Fable 5.2), Grok (Grok 4.7)
and opencode (Qwen3.8 Flash Next).
