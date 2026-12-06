# Changelog

Every release has a section `## X.Y.Z`; `tools/release.sh` and the release workflow take the
release notes from it. English first, German below.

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
