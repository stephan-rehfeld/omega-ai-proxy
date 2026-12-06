# Sicherheit / Security

[Deutsch](#deutsch) · [English](#english)

## Deutsch

### Sicherheitslücken melden

Bitte melde Sicherheitslücken **vertraulich per Mail** an
**Stephan Rehfeld <stephan.rehfeld@th-nuernberg.de>** und nicht als öffentliches Issue.

Hilfreich sind:

- betroffene Version oder Commit und Komponente (`omega-proxy`, `omega-agent`, Weboberfläche,
  Debian-Paket),
- die Schritte, mit denen sich das Problem nachvollziehen lässt, und die nötige Konfiguration,
- was ein Angreifer damit erreichen kann, und von wo aus (ohne Konto, mit API-Key, als User,
  als Gruppenleiter, im selben Netz wie der Agent …),
- falls vorhanden, ein Vorschlag zur Behebung.

Du bekommst so bald wie möglich eine Antwort. Bitte veröffentliche Einzelheiten erst, wenn eine
Korrektur bereitsteht oder wir uns auf einen Zeitpunkt geeinigt haben.

### Unterstützte Versionen

Korrekturen gibt es für den aktuellen Stand von `main` und die jeweils neueste Version. Ältere
Versionen bekommen keine eigenen Korrekturen; bitte aktualisieren.

### Was dazugehört

Proxy, Agent, Weboberfläche, Verwaltungs-API, die Debian-Pakete und die mitgelieferten
Beispielkonfigurationen. Lücken in Ollama, llama.cpp oder vLLM selbst bitte an deren Projekte
melden; betrifft eine davon den Proxy (etwa ein Weg an der Erlaubnis- oder Sperrliste vorbei), gehört sie hierher.

### Annahmen für den Betrieb

Der Proxy ist für diesen Aufbau gedacht; wer davon abweicht, muss selbst absichern:

- **Engines nur lokal.** Ollama, llama-server und die vLLM-Instanzen lauschen auf `127.0.0.1`
  (auf weiteren Rechnern siehe unten). Sie prüfen keine Keys; über das Netz erreichbar liefe
  jede Anfrage am Proxy vorbei.
- **Agent nur für den Proxy.** Lauscht der Agent im Netz (weitere Rechner), muss eine Firewall
  den Port auf die Adresse des Proxys beschränken. Das Token des Agenten ist ein Geheimnis.
  Ohne `listen` lauscht er nur auf `127.0.0.1`.
- **Mehrere Rechner:** Auf weiteren Rechnern lauschen die Engines zwangsläufig im Netz, weil der
  Proxy sie dort direkt anspricht. Zwischen den Rechnern gehen dann Prompts, Antworten und das
  Token des Agenten unverschlüsselt über HTTP. Das gehört in ein eigenes Netz oder einen Tunnel
  (etwa WireGuard), und die Firewall jedes weiteren Rechners lässt Agent und Engines nur von der
  Adresse des Proxys zu.
- **HTTPS über einen Reverse-Proxy**, der die Clientadresse in `X-Forwarded-For` anhängt;
  sonst zählen Fehlversuche bei der Anmeldung für alle Clients gemeinsam. Der Proxy glaubt der
  Kopfzeile nur vom Loopback und von `ui.trusted_proxies` (etwa dem Docker-Netz); dort darf
  kein Client direkt hinkommen. Ohne HTTPS gibt es keine Passkeys und kein sicheres
  Sitzungs-Cookie.
- **Geheimnisse in Dateien mit passenden Rechten:** `config.toml` (`root:omega`, `0640`),
  Passwortdateien für SMTP und Metriken, `recording.key`. Der Schlüssel der Aufzeichnungen gehört
  nicht in dasselbe Backup wie die Datenbank.
- **Verschlüsselung zu LDAP und SMTP:** Mit `encryption = "none"` gehen Passwörter bzw. Mails im
  Klartext über das Netz; das ist nur für Server gedacht, die nichts anderes können.

### Was keine Sicherheitslücke ist

- **Kontingente sind eine Regel für faire Nutzung, keine Schutzgrenze.** Gleichzeitige
  Anfragen können ein Kontingent knapp überschreiten (die letzte Anfrage darf starten, ihre Token
  zählen danach). Wer das gezielt ausreizt, verstößt gegen die Nutzungsregeln, nicht gegen eine
  Sicherheitsgarantie.
- **Erste Registrierung:** Mit `auth.registration = "local"` registriert sich `first_admin` als
  Erstes auf der Anmeldeseite. Die Oberfläche erst dann öffentlich erreichbar machen, wenn das
  geschehen ist.
- **Namen bei lokaler Registrierung:** Ein vorab angelegtes Konto übernimmt nur, wer sich mit
  dessen hinterlegter Adresse registriert (und mit `auth.verify_email` den Link aus der Mail samt
  Passwort bestätigt). Gruppenmitglieder trägt man dagegen über den Benutzernamen ein, auch bevor
  die Person ein Konto hat: Mitglied wird, wer sich zuerst unter diesem Namen registriert. Ohne
  Verzeichnis prüft niemand, wem ein Name gehört; Mitglieder also erst eintragen, wenn sie ein
  Konto haben.
- **Uncensored Modelle** sind absichtlich ohne Inhaltsfilter; wofür sie genutzt werden dürfen,
  legt der Betreiber fest. Der Proxy trennt sie, verlangt einen Zweck und protokolliert.
- Angriffe, die schon Zugriff auf den Server, die Datenbank oder die Konfiguration voraussetzen.

## English

### Reporting a vulnerability

Please report security vulnerabilities **privately by email** to
**Stephan Rehfeld <stephan.rehfeld@th-nuernberg.de>**, not as a public issue.

Helpful details:

- affected version or commit and component (`omega-proxy`, `omega-agent`, web UI, Debian
  package),
- steps and configuration to reproduce the problem,
- what an attacker can achieve and from where (no account, with an API key, as a user, as a
  group manager, in the same network as the agent …),
- a suggested fix, if you have one.

You will get a reply as soon as possible. Please do not publish details until a fix is available
or we have agreed on a date.

### Supported versions

Fixes are made for the current state of `main` and the latest release. Older versions do not
receive separate fixes; please upgrade.

### Scope

Proxy, agent, web UI, management API, the Debian packages and the shipped example
configurations. Please report vulnerabilities in Ollama, llama.cpp or vLLM themselves to those
projects; if one of them affects the proxy (for example a way around its allow or block list), it belongs
here.

### Deployment assumptions

The proxy is designed for this setup; deviations need their own protection:

- **Engines only on localhost.** Ollama, llama-server and the vLLM instances listen on
  `127.0.0.1` (for additional machines see below). They do not check keys; reachable over the
  network, every request would bypass the proxy.
- **Agent only for the proxy.** If the agent listens on the network (additional machines), a
  firewall must restrict its port to the proxy's address. The agent token is a secret. Without
  `listen` it listens only on `127.0.0.1`.
- **Several machines:** on additional machines the engines necessarily listen on the network,
  because the proxy talks to them there directly. Prompts, responses and the agent token then
  travel between the machines unencrypted over HTTP. This belongs in a separate network or a
  tunnel (for example WireGuard), and the firewall of every additional machine admits agent and
  engines only from the proxy's address.
- **HTTPS through a reverse proxy** that appends the client address to `X-Forwarded-For`;
  otherwise failed sign-ins are counted for all clients together. The proxy believes the header
  only from loopback and from `ui.trusted_proxies` (such as the Docker network); no client may
  connect directly from there. Without HTTPS there are no passkeys and no secure session cookie.
- **Secrets in files with proper permissions:** `config.toml` (`root:omega`, `0640`), password
  files for SMTP and metrics, `recording.key`. The recording key does not belong in the same
  backup as the database.
- **Encryption to LDAP and SMTP:** with `encryption = "none"`, passwords or mails travel in
  plain text; this is only meant for servers that cannot do anything else.

### Not considered a vulnerability

- **Quotas are a fair-use rule, not a security boundary.** Concurrent requests can exceed a
  quota slightly (the last request may start; its tokens are counted afterwards). Deliberately
  exploiting this violates the usage rules, not a security guarantee.
- **First registration:** with `auth.registration = "local"`, `first_admin` registers first on
  the sign-in page. Only make the UI publicly reachable after that has happened.
- **Names with local registration:** a pre-created account is taken over only by someone who
  registers with its stored address (and, with `auth.verify_email`, confirms the link from the
  mail together with the password). Group members, however, are added by username, even before
  the person has an account: whoever registers first under that name becomes the member. Without
  a directory nobody checks who a name belongs to; so add members only once they have an account.
- **Uncensored models** intentionally have no content filter; the operator decides what they may
  be used for. The proxy separates them, requires a purpose and keeps an audit log.
- Attacks that already require access to the server, the database or the configuration.
