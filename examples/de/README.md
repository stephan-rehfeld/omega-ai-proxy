# Beispielkonfigurationen

Fertige Konfigurationen für typische Einsätze. Eine davon als `config.toml` kopieren (beim
Debian-Paket nach `/etc/omega/config.toml`), die Werte mit `example.org`, `ERSETZEN` und die
Speicherangaben anpassen und den Proxy starten. Alle Einstellungen mit Erklärung stehen in
[`config.example.de.toml`](../../config.example.de.toml). Dies ist die deutsche Fassung der
[Beispiele](../README.md); die Einstellungen sind dieselben.

| Datei | Für | Anmeldung | Neue Konten | HTTPS | Mail |
|---|---|---|---|---|---|
| [`homelab-passwort.toml`](homelab-passwort.toml) | ein Rechner im Heimnetz | Passwort, optional App | selbst registrieren | nein | nein |
| [`homelab-https-mail.toml`](homelab-https-mail.toml) | ein Rechner, von unterwegs erreichbar | Passkey, App, Link per Mail | selbst registrieren, Adresse per Mail bestätigen | ja | Mailanbieter mit Anmeldung |
| [`ldap.toml`](ldap.toml) | Organisation mit Verzeichnis | Passkey, App, Link per Mail | erste Anmeldung mit Verzeichnis-Passwort | ja | internes Relay |
| [`team-mehrere-rechner.toml`](team-mehrere-rechner.toml) | Team mit zwei GPU-Servern | Passkey, App | nur Administratoren, mit Startpasswort | ja | nein |

## Erster Start

`first_admin` ist immer Administrator. Mit `registration = "local"` registriert sich dieses
Konto als Erstes auf der Anmeldeseite („Registrieren“), vorher niemand sonst. Mit `"ldap"` meldet
es sich mit dem Passwort aus dem Verzeichnis an. Mit `"none"` bekommt es ein Startpasswort auf
der Kommandozeile:

```sh
omega-proxy -c config.toml user password admin   # Passwort von der Standardeingabe
```

## HTTPS mit Caddy

Passkeys und das sichere Sitzungs-Cookie brauchen HTTPS. Caddy holt das Zertifikat selbst und
hängt die Clientadresse an `X-Forwarded-For` an, die der Proxy für die Sperre nach
Fehlversuchen braucht:

```caddyfile
ai.example.org {
	reverse_proxy 127.0.0.1:8000
}
```

Im Heimnetz ohne öffentlichen Namen geht `tls internal`; dann muss jeder Browser der
Zertifizierungsstelle von Caddy vertrauen. Ohne HTTPS bleibt `homelab-passwort.toml`.
