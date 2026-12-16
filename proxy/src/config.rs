use std::{collections::HashMap, path::Path};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Port der Ollama-API an der Wurzel; llama.cpp liegt unter /llamacpp
    pub listen: String,
    #[serde(default = "default_database")]
    pub database: String,
    /// Sprache der Installation: Oberfläche vor der Anmeldung und für alle, die keine eigene
    /// gewählt haben, Mails an sie, Log und Audit-Log des Dienstes. Eingebaut sind "de" und "en";
    /// ohne Angabe gilt die Sprache des Systems (siehe [`Config::install_language`]).
    #[serde(default)]
    pub language: Option<String>,
    /// Wortwahl der Texte: neutral ("general") oder für eine Hochschule ("university": Rolle
    /// Lecturer, Bereich Lehre, Verzeichnis und Passwort der Hochschule)
    #[serde(default)]
    pub profile: Profile,
    /// Benutzername des ersten Administrators; wird beim Start angelegt. Alle weiteren
    /// Administratoren und Lecturer ernennen Administratoren.
    pub first_admin: Option<String>,
    #[serde(default)]
    pub scheduler: SchedulerConfig,
    #[serde(default)]
    pub recording: RecordingConfig,
    #[serde(default)]
    pub dashboard: DashboardConfig,
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default)]
    pub privacy: PrivacyConfig,
    /// Anmeldeverfahren und Registrierung; ohne Abschnitt wie vor seiner Einführung
    #[serde(default, rename = "auth")]
    auth_raw: AuthRaw,
    /// Aus `[auth]` und den übrigen Abschnitten abgeleitet, siehe [`Config::load`]
    #[serde(skip)]
    pub auth: AuthConfig,
    /// Verzeichnis, gegen das sich Benutzer anmelden und in dem Personen gesucht werden
    pub ldap: Option<LdapConfig>,
    /// Versand von E-Mails; ohne bleiben Benachrichtigungen im Postausgang liegen und es gibt
    /// keine Anmeldung per Magic Link
    pub mail: Option<MailConfig>,
    /// Metriken für Prometheus unter /metrics; ohne gibt es den Endpunkt nicht
    pub metrics: Option<MetricsConfig>,
    pub nodes: Vec<NodeConfig>,
}

/// Weboberfläche
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct UiConfig {
    /// Veraltet, ersetzt durch `auth.methods`: true nimmt dort "password" auf, solange
    /// `auth.methods` nicht gesetzt ist. Bleibt erlaubt, damit bestehende Konfigurationen laden.
    pub password_login: bool,
    /// So lange gilt eine Anmeldung im Browser
    pub session_days: u32,
    /// Cookie nur über HTTPS senden; hinter einem HTTPS-Reverse-Proxy einschalten
    pub secure_cookie: bool,
    /// Adresse, unter der die Oberfläche im Browser erreichbar ist. Passkeys sind an ihren
    /// Hostnamen gebunden; ändert er sich, müssen alle ihre Passkeys neu anlegen. Außer für
    /// localhost muss sie mit https:// beginnen.
    pub public_url: String,
    /// Name des Eintrags in der Authenticator-App
    pub totp_issuer: String,
    /// Zeile unter „Omega AI Proxy“ in der Oberfläche, etwa der Name der Einrichtung; ohne Wert
    /// keine
    pub subtitle: Option<String>,
    /// Reverse-Proxys außer dem Loopback, deren `X-Forwarded-For` gilt, als Adresse oder Netz
    /// ("172.16.0.0/12"); etwa wenn der Proxy in einem Container läuft und der Reverse-Proxy über
    /// das Docker-Netz kommt
    pub trusted_proxies: Vec<String>,
}

impl UiConfig {
    /// Ob Kopfzeilen von dieser Adresse über den Client Auskunft geben dürfen: vom Loopback immer,
    /// sonst nur von einem Eintrag in `trusted_proxies`
    pub fn trusts(&self, ip: std::net::IpAddr) -> bool {
        ip.is_loopback()
            || self
                .trusted_proxies
                .iter()
                .any(|net| net_contains(net, ip) == Some(true))
    }

    /// Die eingestellte Zeile unter dem Namen; leer zählt wie nicht gesetzt
    pub fn subtitle(&self) -> Option<&str> {
        self.subtitle
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            password_login: false,
            session_days: 7,
            secure_cookie: false,
            public_url: "http://localhost:8000".into(),
            totp_issuer: "Omega AI Proxy".into(),
            subtitle: None,
            trusted_proxies: Vec::new(),
        }
    }
}

/// Ob `ip` im Netz `net` liegt ("10.0.0.0/8", "fd00::/8" oder eine einzelne Adresse); None,
/// wenn `net` kein Netz ist. IPv4-Adressen in IPv6-Form (::ffff:a.b.c.d) zählen als IPv4.
pub fn net_contains(net: &str, ip: std::net::IpAddr) -> Option<bool> {
    use std::net::IpAddr;
    let (addr, len) = match net.trim().split_once('/') {
        Some((a, l)) => (a.parse::<IpAddr>().ok()?, Some(l.parse::<u8>().ok()?)),
        None => (net.trim().parse::<IpAddr>().ok()?, None),
    };
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    };
    Some(match (addr, ip) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let len = len.unwrap_or(32);
            if len > 32 {
                return None;
            }
            let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
            u32::from(a) & mask == u32::from(b) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let len = len.unwrap_or(128);
            if len > 128 {
                return None;
            }
            let mask = if len == 0 {
                0
            } else {
                u128::MAX << (128 - len)
            };
            u128::from(a) & mask == u128::from(b) & mask
        }
        _ => {
            if len.is_some_and(|l| l > 128) {
                return None;
            }
            false
        }
    })
}

/// Wortwahl der Texte in Oberfläche, Mails und Meldungen
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    #[default]
    General,
    University,
}

/// Ein Anmeldeverfahren, das die Anmeldeseite anbietet
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Passkey,
    Totp,
    MagicLink,
    Password,
}

/// Woher neue Konten kommen
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Registration {
    /// Bei der ersten Anmeldung mit dem Passwort aus dem Verzeichnis ([ldap])
    Ldap,
    /// Selbst auf der Anmeldeseite mit Benutzername, E-Mail-Adresse und Passwort
    Local,
    /// Gar nicht; Konten legen Administratoren an
    None,
}

/// `[auth]` wie in der Datei; fehlende Werte ergänzt [`Config::load`]
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AuthRaw {
    methods: Option<Vec<Method>>,
    registration: Option<Registration>,
    #[serde(default)]
    verify_email: bool,
    min_password_length: Option<usize>,
    totp_password: Option<bool>,
}

/// Anmeldeverfahren und Registrierung
#[derive(Debug, Clone)]
pub struct AuthConfig {
    /// Was die Anmeldeseite anbietet. Mit "password" ergibt das Passwort allein eine Sitzung;
    /// ohne dient es nur dazu, bei der Registrierung (oder nach dem Zurücksetzen) Passkey oder
    /// Authenticator-App einzurichten.
    pub methods: Vec<Method>,
    pub registration: Registration,
    /// Lokale Registrierung gilt erst, wenn die Person den Link in der Mail geöffnet hat
    pub verify_email: bool,
    pub min_password_length: usize,
    /// Anmeldung mit Authenticator-App nur zusammen mit dem Passwort. Der Code allein ließe sich
    /// über viele Konten verteilt erraten; mit dem Passwort aus einem unverschlüsselten LDAP
    /// ginge dafür bei jeder Anmeldung das Passwort im Klartext übers Netz.
    pub totp_password: bool,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            methods: vec![Method::Passkey, Method::Totp],
            registration: Registration::None,
            verify_email: false,
            min_password_length: DEFAULT_MIN_PASSWORD_LENGTH,
            totp_password: true,
        }
    }
}

const DEFAULT_MIN_PASSWORD_LENGTH: usize = 10;

impl AuthConfig {
    pub fn allows(&self, method: Method) -> bool {
        self.methods.contains(&method)
    }

    /// Passkey oder Authenticator-App sind erlaubt, es gibt also etwas einzurichten
    pub fn second_factor(&self) -> bool {
        self.allows(Method::Passkey) || self.allows(Method::Totp)
    }

    /// Aus `[auth]` und dem Rest der Konfiguration; prüft, ob die Angaben zusammenpassen
    fn resolve(raw: &AuthRaw, config: &Config) -> Result<Self> {
        let mail = config.mail.is_some();
        let mut methods = match &raw.methods {
            Some(m) => m.clone(),
            // Wie vor [auth]: Passkey und App, Magic Link mit Mailversand
            None => {
                let mut m = vec![Method::Passkey, Method::Totp];
                if mail {
                    m.push(Method::MagicLink);
                }
                if config.ui.password_login {
                    m.push(Method::Password);
                }
                m
            }
        };
        methods.dedup();
        if methods.is_empty() {
            bail!(crate::l!(
                "auth.methods darf nicht leer sein",
                "auth.methods must not be empty"
            ));
        }
        if methods.contains(&Method::MagicLink) && !mail {
            bail!(crate::l!(
                "auth.methods enthält magic_link, aber es fehlt [mail]",
                "auth.methods contains magic_link, but [mail] is missing"
            ));
        }
        let registration = raw.registration.unwrap_or(if config.ldap.is_some() {
            Registration::Ldap
        } else {
            Registration::None
        });
        if registration == Registration::Ldap && config.ldap.is_none() {
            bail!(crate::l!(
                "auth.registration = \"ldap\" braucht [ldap]",
                "auth.registration = \"ldap\" requires [ldap]"
            ));
        }
        if raw.verify_email {
            if registration != Registration::Local {
                bail!(crate::l!(
                    "auth.verify_email gilt nur mit auth.registration = \"local\"",
                    "auth.verify_email applies only with auth.registration = \"local\""
                ));
            }
            if !mail {
                bail!(crate::l!(
                    "auth.verify_email braucht [mail]",
                    "auth.verify_email requires [mail]"
                ));
            }
        }
        let min_password_length = raw
            .min_password_length
            .unwrap_or(DEFAULT_MIN_PASSWORD_LENGTH);
        if min_password_length == 0 {
            bail!(crate::l!(
                "auth.min_password_length muss mindestens 1 sein",
                "auth.min_password_length must be at least 1"
            ));
        }
        // Ohne Angabe an, außer das LDAP ist unverschlüsselt: Dann soll das Passwort nur bei
        // der Registrierung einmal übers Netz, nicht bei jeder Anmeldung mit der App
        let plain_ldap = config
            .ldap
            .as_ref()
            .is_some_and(|l| l.encryption == LdapEncryption::None);
        let totp_password = raw.totp_password.unwrap_or(!plain_ldap);
        if totp_password && plain_ldap && methods.contains(&Method::Totp) {
            tracing::warn!(
                "{}",
                crate::l!(
                    "auth.totp_password = true mit unverschlüsseltem LDAP: Jede Anmeldung mit Authenticator-App schickt das Passwort im Klartext an das Verzeichnis",
                    "auth.totp_password = true with unencrypted LDAP: every sign-in with the authenticator app sends the password in plain text to the directory"
                )
            );
        }
        Ok(Self {
            methods,
            registration,
            verify_email: raw.verify_email,
            min_password_length,
            totp_password,
        })
    }
}

/// Versand von E-Mails über einen SMTP-Server: ohne Anmeldung (etwa ein internes Relay, das
/// den Rechner freigeschaltet hat) oder mit Benutzername und Passwort
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct MailConfig {
    pub smtp_server: String,
    /// Ohne Angabe 465 bei "tls", 587 bei "starttls", sonst 25; siehe [`MailConfig::port`]
    pub smtp_port: Option<u16>,
    /// Absender, etwa "Omega AI Proxy <noreply@example.org>"
    pub from: String,
    /// Verzeichnis mit den Vorlagen der Mails; fehlende legt der Proxy beim Start mit dem
    /// Standardtext an, geänderte bleiben, wie sie sind
    #[serde(default = "default_mail_templates")]
    pub templates: String,
    /// Verschlüsselung; ohne Angabe wie das veraltete `starttls`, siehe [`MailConfig::encryption`]
    pub encryption: Option<MailEncryption>,
    /// Veraltet, ersetzt durch `encryption`: true wie "opportunistic", false wie "none"
    pub starttls: Option<bool>,
    /// Anmeldung am SMTP-Server; nur zusammen mit einem Passwort und nur verschlüsselt
    pub username: Option<String>,
    /// Passwort direkt in der Konfiguration; besser `password_file`
    pub password: Option<Secret>,
    /// Datei, die nur das Passwort enthält; wird beim Laden der Konfiguration gelesen
    pub password_file: Option<String>,
}

/// Verschlüsselung der Verbindung zum SMTP-Server
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MailEncryption {
    /// Unverschlüsselt
    None,
    /// STARTTLS, wenn der Server es anbietet, sonst unverschlüsselt. Wer die Verbindung
    /// stören kann, erzwingt so den Klartext; nur für Gateways ohne Anmeldung.
    Opportunistic,
    /// STARTTLS ist Pflicht; ohne bricht der Versand ab (meist Port 587)
    Starttls,
    /// TLS von Anfang an (meist Port 465)
    Tls,
}

impl MailEncryption {
    pub fn as_str(self) -> &'static str {
        match self {
            MailEncryption::None => "none",
            MailEncryption::Opportunistic => "opportunistic",
            MailEncryption::Starttls => "starttls",
            MailEncryption::Tls => "tls",
        }
    }
}

/// Metriken für Prometheus. Abgerufen wird mit einem eigenen Token, nicht mit einem API-Key:
/// Ein Key gehört nicht in die Konfiguration von Prometheus.
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct MetricsConfig {
    /// Token direkt in der Konfiguration; besser `token_file`
    pub token: Option<Secret>,
    /// Datei, die nur das Token enthält; wird beim Laden gelesen
    pub token_file: Option<String>,
}

impl MetricsConfig {
    /// Das Token, nach [`MetricsConfig::resolve`] immer gesetzt
    pub fn token(&self) -> &str {
        self.token.as_ref().map_or("", |t| t.0.as_str())
    }

    fn resolve(&mut self) -> Result<()> {
        if let Some(path) = &self.token_file {
            if self.token.is_some() {
                bail!(crate::l!(
                    "metrics.token und metrics.token_file nicht beide angeben",
                    "do not give both metrics.token and metrics.token_file"
                ));
            }
            let text = std::fs::read_to_string(path).with_context(|| {
                crate::l!(
                    "metrics.token_file {path} lesen",
                    "reading metrics.token_file {path}"
                )
            })?;
            self.token = Some(Secret(text.trim().to_string()));
        }
        match &self.token {
            None => bail!(crate::l!(
                "[metrics] braucht token oder token_file",
                "[metrics] requires token or token_file"
            )),
            Some(t) if t.0.trim().len() < 16 => {
                bail!(crate::l!(
                    "metrics.token ist zu kurz; etwa `openssl rand -hex 32` nehmen",
                    "metrics.token is too short; use for example `openssl rand -hex 32`"
                ))
            }
            Some(_) => Ok(()),
        }
    }
}

/// Ein Geheimnis aus der Konfiguration, das in keiner Debug-Ausgabe erscheint
#[derive(Deserialize, Clone)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("\"***\"")
    }
}

impl MailConfig {
    /// Wie bisher ohne Angabe: STARTTLS, wenn angeboten
    pub fn encryption(&self) -> MailEncryption {
        self.encryption.unwrap_or(match self.starttls {
            Some(false) => MailEncryption::None,
            _ => MailEncryption::Opportunistic,
        })
    }

    pub fn port(&self) -> u16 {
        self.smtp_port.unwrap_or(match self.encryption() {
            MailEncryption::Tls => 465,
            MailEncryption::Starttls => 587,
            _ => 25,
        })
    }

    /// Benutzername und Passwort, falls der Server eine Anmeldung verlangt
    pub fn credentials(&self) -> Option<(&str, &str)> {
        Some((
            self.username.as_deref()?,
            self.password.as_ref()?.0.as_str(),
        ))
    }

    /// Prüft die Angaben und liest `password_file`
    fn resolve(&mut self) -> Result<()> {
        if self.encryption.is_some() && self.starttls.is_some() {
            bail!(crate::l!(
                "mail.starttls ist veraltet; nur mail.encryption angeben",
                "mail.starttls is deprecated; give only mail.encryption"
            ));
        }
        if let Some(path) = &self.password_file {
            if self.password.is_some() {
                bail!(crate::l!(
                    "mail.password und mail.password_file nicht beide angeben",
                    "do not give both mail.password and mail.password_file"
                ));
            }
            let text = std::fs::read_to_string(path).with_context(|| {
                crate::l!(
                    "mail.password_file {path} lesen",
                    "reading mail.password_file {path}"
                )
            })?;
            let password = text.trim_end_matches(['\r', '\n']).to_string();
            if password.is_empty() {
                bail!(crate::l!(
                    "mail.password_file {path} ist leer",
                    "mail.password_file {path} is empty"
                ));
            }
            self.password = Some(Secret(password));
        }
        if self.username.is_some() != self.password.is_some() {
            bail!(crate::l!(
                "mail.username und mail.password (oder password_file) nur gemeinsam angeben",
                "give mail.username and mail.password (or password_file) only together"
            ));
        }
        // Sonst ginge das Passwort im Klartext übers Netz
        if self.username.is_some()
            && !matches!(
                self.encryption(),
                MailEncryption::Starttls | MailEncryption::Tls
            )
        {
            bail!(crate::l!(
                "Anmeldung am SMTP-Server nur mit mail.encryption = \"starttls\" oder \"tls\"",
                "authentication at the SMTP server only with mail.encryption = \"starttls\" or \"tls\""
            ));
        }
        Ok(())
    }
}

fn default_mail_templates() -> String {
    "mail".into()
}

/// Anmeldung über ein Verzeichnis (LDAP). Der Proxy sucht den Eintrag der Person und meldet sich
/// mit dessen DN und ihrem Passwort beim Server an; wer sich zum ersten Mal anmeldet, wird dabei
/// registriert.
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct LdapConfig {
    /// Name oder Adresse des Servers
    pub server: String,
    /// Ohne Angabe 389, bei `ldaps` 636
    pub port: Option<u16>,
    pub encryption: LdapEncryption,
    /// Ab hier wird nach Personen gesucht
    pub base_dn: String,
    /// Suchfilter; `{username}` wird durch den (maskierten) Benutzernamen ersetzt
    #[serde(default = "default_user_filter")]
    pub user_filter: String,
    /// Konto für die Suche; ohne wird anonym gesucht
    pub bind_dn: Option<String>,
    pub bind_password: Option<String>,
    /// Attribut mit dem Benutzernamen
    #[serde(default = "default_username_attribute")]
    pub username_attribute: String,
    /// Attribut mit dem Anzeigenamen
    #[serde(default = "default_name_attribute")]
    pub name_attribute: String,
    /// Attribut mit der E-Mail-Adresse
    #[serde(default = "default_mail_attribute")]
    pub mail_attribute: String,
    /// Suche nach Personen (etwa beim Aufnehmen in eine Gruppe): Jedes eingegebene Wort muss am
    /// Anfang eines dieser Attribute stehen.
    #[serde(default = "default_search_attributes")]
    pub search_attributes: Vec<String>,
    /// Schränkt die Suche nach Personen zusätzlich ein
    #[serde(default = "default_person_filter")]
    pub person_filter: String,
    /// Höchstzahl der Treffer einer Suche
    #[serde(default = "default_search_limit")]
    pub search_limit: i32,
    /// Zertifikat des Servers prüfen; nur zum Testen abschalten
    #[serde(default = "default_true")]
    pub tls_verify: bool,
    #[serde(default = "default_ldap_timeout")]
    pub timeout_secs: u64,
}

/// Verschlüsselung der Verbindung zum LDAP-Server
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LdapEncryption {
    /// Unverschlüsselt: Passwörter gehen im Klartext über das Netz
    None,
    /// ldap:// und danach StartTLS
    Starttls,
    /// TLS von Anfang an (ldaps://)
    Ldaps,
}

impl LdapEncryption {
    pub fn as_str(self) -> &'static str {
        match self {
            LdapEncryption::None => "none",
            LdapEncryption::Starttls => "starttls",
            LdapEncryption::Ldaps => "ldaps",
        }
    }
}

impl LdapConfig {
    pub fn url(&self) -> String {
        let (scheme, port) = match self.encryption {
            LdapEncryption::Ldaps => ("ldaps", self.port.unwrap_or(636)),
            _ => ("ldap", self.port.unwrap_or(389)),
        };
        format!("{scheme}://{}:{port}", self.server)
    }
}

fn default_user_filter() -> String {
    "(uid={username})".into()
}

fn default_username_attribute() -> String {
    "uid".into()
}

fn default_name_attribute() -> String {
    "displayName".into()
}

fn default_search_attributes() -> Vec<String> {
    ["uid", "givenName", "sn", "mail"]
        .map(String::from)
        .to_vec()
}

fn default_person_filter() -> String {
    "(objectClass=person)".into()
}

fn default_search_limit() -> i32 {
    20
}

fn default_mail_attribute() -> String {
    "mail".into()
}

fn default_true() -> bool {
    true
}

fn default_ldap_timeout() -> u64 {
    10
}

/// Datenschutz
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(deny_unknown_fields, default)]
pub struct PrivacyConfig {
    /// Nutzungsdaten mit Personenbezug nach `db::USAGE_RETENTION_MONTHS` Monaten löschen; ein
    /// Kontingent gilt dann höchstens `quota::MAX_MONTHS` ab dem Anlegen. Aus, damit eine
    /// private Installation nichts von selbst löscht; etwa für eine Organisation mit
    /// abgestimmter Löschfrist einschalten.
    pub expire_usage: bool,
}

/// Daten für die Dashboards
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct DashboardConfig {
    /// Abstand der Proben der Auslastung
    pub sample_secs: u64,
    /// So lange bleiben die Proben erhalten
    pub retention_days: u32,
}

impl Default for DashboardConfig {
    fn default() -> Self {
        Self {
            sample_secs: 60,
            retention_days: 90,
        }
    }
}

/// Aufzeichnung von Anfragen und Antworten für Debugging
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct RecordingConfig {
    /// Hauptschlüssel, mit dem die Schlüssel der Aufzeichnungen verschlüsselt sind; wird beim
    /// ersten Start angelegt. Er gehört nicht neben die Datenbank in ein Backup.
    pub key_file: String,
    /// Höchstzahl aufgezeichneter Anfragen
    pub max_count: u32,
    /// Höchstdauer einer Aufzeichnung
    pub max_duration_secs: u64,
    /// So lange liegt eine fertige Aufzeichnung zum Herunterladen bereit
    pub ready_secs: u64,
    /// Größte Anfrage bzw. Antwort in einem Eintrag; was darüber hinausgeht, wird abgeschnitten
    pub max_entry_kb: usize,
    /// Veraltet und ohne Wirkung: Der Link in der Benachrichtigung führt jetzt zur Seite der
    /// Keys unter ui.public_url. Bleibt erlaubt, damit bestehende Konfigurationen laden.
    pub download_url: Option<String>,
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self {
            key_file: "recording.key".into(),
            max_count: 100,
            max_duration_secs: 7 * 24 * 3600,
            ready_secs: 3600,
            max_entry_kb: 1024,
            download_url: None,
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct SchedulerConfig {
    /// So lange bleibt ein Modell mindestens geladen, bevor es verdrängt werden darf
    pub min_resident_secs: u64,
    /// Maximale Wartezeit einer Anfrage auf ihr Modell
    pub max_wait_secs: u64,
    /// Abgleich mit dem tatsächlichen Zustand der Engines
    pub reconcile_secs: u64,
    /// Ausgangswert, wenn für ein Modell weder Messung noch Dateigröße bekannt ist
    pub default_model_mb: u64,
    /// Aufschlag auf die Dateigröße für KV-Cache und Puffer, solange nicht gemessen
    pub size_factor: f64,
    /// So lange vor Beginn eines Pins wird das Modell geladen
    pub pin_preload_secs: u64,
    /// So viel Speicher muss laut Agent nach dem Laden noch frei sein. Schützt Rechner mit
    /// Unified Memory, die bei vollem Speicher ganz stehen bleiben.
    pub min_free_mb: u64,
    /// Obergrenze für das Laden eines Modells bei Ollama und llama.cpp; vLLM begrenzt der
    /// Agent über startup_timeout_secs. Ohne diese Grenze hält ein hängendes Laden die
    /// Lade-Sperre des Rechners und damit alle weiteren Ladevorgänge dort fest.
    pub load_timeout_secs: u64,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            min_resident_secs: 120,
            max_wait_secs: 300,
            reconcile_secs: 15,
            default_model_mb: 4000,
            size_factor: 1.2,
            pin_preload_secs: 300,
            min_free_mb: 4000,
            load_timeout_secs: 900,
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    pub name: String,
    /// Gesamtspeicher; ohne Angabe meldet ihn der Agent
    pub memory_total_mb: Option<u64>,
    /// Bleibt für Betriebssystem und Dienste frei
    #[serde(default)]
    pub memory_reserve_mb: u64,
    pub agent: Option<AgentConfig>,
    pub ollama: Option<EngineConfig>,
    pub llamacpp: Option<EngineConfig>,
    /// Vom Administrator festgelegter Speicherbedarf, z. B. "ollama/qwen3:0.6b" = 900
    #[serde(default)]
    pub model_memory_mb: HashMap<String, u64>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    pub url: String,
    pub token: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    pub url: String,
}

fn default_database() -> String {
    "omega.db".into()
}

impl Config {
    /// Sprache der Installation: `language`, ohne Angabe die des Systems
    pub fn install_language(&self) -> crate::i18n::Lang {
        self.language
            .as_deref()
            .and_then(crate::i18n::Lang::parse)
            .unwrap_or_else(crate::i18n::system_language)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| {
            crate::l!(
                "Konfiguration {} lesen",
                "reading configuration {}",
                path.display()
            )
        })?;
        // Die Sprache gilt schon für die Meldungen beim Prüfen der Konfiguration; ohne Angabe
        // die des Systems
        let lang = toml::from_str::<toml::Table>(&text)
            .ok()
            .and_then(|t| {
                t.get("language")?
                    .as_str()
                    .and_then(crate::i18n::Lang::parse)
            })
            .unwrap_or_else(crate::i18n::system_language);
        crate::i18n::set_install(lang);
        Self::parse(&text)
    }

    /// Liest die Konfiguration aus TOML und prüft sie
    pub fn parse(text: &str) -> Result<Self> {
        let mut config: Config = toml::from_str(text)
            .with_context(|| crate::l!("Konfiguration parsen", "parsing the configuration"))?;
        for net in &config.ui.trusted_proxies {
            if net_contains(net, std::net::Ipv4Addr::LOCALHOST.into()).is_none() {
                bail!(crate::l!(
                    "ui.trusted_proxies: {net:?} ist keine Adresse und kein Netz wie 172.16.0.0/12",
                    "ui.trusted_proxies: {net:?} is neither an address nor a network such as 172.16.0.0/12"
                ));
            }
        }
        if config.nodes.is_empty() {
            bail!(crate::l!(
                "mindestens ein [[nodes]]-Eintrag ist nötig",
                "at least one [[nodes]] entry is required"
            ));
        }
        if let Some(language) = &config.language
            && crate::i18n::Lang::parse(language).is_none()
        {
            bail!(crate::l!(
                "language = {:?}: unbekannte Sprache, eingebaut sind {}",
                "language = {:?}: unknown language, built in are {}",
                language,
                crate::i18n::Lang::all()
                    .map(|l| l.code())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for node in &mut config.nodes {
            if node.memory_total_mb.is_none() && node.agent.is_none() {
                bail!(crate::l!(
                    "Node {}: memory_total_mb oder agent angeben",
                    "node {}: give memory_total_mb or agent",
                    node.name
                ));
            }
            for engine in [&mut node.ollama, &mut node.llamacpp].into_iter().flatten() {
                engine.url = engine.url.trim_end_matches('/').to_string();
            }
            if let Some(agent) = &mut node.agent {
                agent.url = agent.url.trim_end_matches('/').to_string();
            }
        }
        if let Some(mail) = &mut config.mail {
            mail.resolve()?;
        }
        if let Some(metrics) = &mut config.metrics {
            metrics.resolve()?;
        }
        if let Some(ldap) = &config.ldap {
            if !ldap.user_filter.contains("{username}") {
                bail!(crate::l!(
                    "ldap.user_filter muss {{username}} enthalten",
                    "ldap.user_filter must contain {{username}}"
                ));
            }
            if ldap.bind_dn.is_some() != ldap.bind_password.is_some() {
                bail!(crate::l!(
                    "ldap.bind_dn und ldap.bind_password nur gemeinsam angeben",
                    "give ldap.bind_dn and ldap.bind_password only together"
                ));
            }
            if ldap.search_attributes.is_empty() {
                bail!(crate::l!(
                    "ldap.search_attributes darf nicht leer sein",
                    "ldap.search_attributes must not be empty"
                ));
            }
        }
        if config.ui.password_login && config.auth_raw.methods.is_some() {
            bail!(crate::l!(
                "ui.password_login ist veraltet; \"password\" stattdessen in auth.methods aufnehmen",
                "ui.password_login is deprecated; add \"password\" to auth.methods instead"
            ));
        }
        config.auth = AuthConfig::resolve(&config.auth_raw, &config)?;
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_parses() {
        let config: Config = toml::from_str(include_str!("../../config.example.toml")).unwrap();
        let ldap = config.ldap.unwrap();
        assert_eq!(ldap.url(), "ldaps://ldap.example.org:636");
        assert_eq!(ldap.username_attribute, "uid");
    }

    #[test]
    fn only_the_university_config_expires_usage() {
        // Eine eigene Installation löscht nichts von selbst, auch nicht aus dem Paket; nur wer
        // die Löschfrist einschaltet, etwa eine Hochschule
        let example: Config = toml::from_str(include_str!("../../config.example.toml")).unwrap();
        assert!(!example.privacy.expire_usage);
        assert!(!PrivacyConfig::default().expire_usage);
        let package: Config =
            toml::from_str(include_str!("../../packaging/proxy/config.toml")).unwrap();
        assert!(!package.privacy.expire_usage);
        let university = Config::parse(UNIVERSITY).unwrap();
        assert!(university.privacy.expire_usage);
    }

    /// Eine Hochschule mit Löschfrist und Hochschulmodus, wie sie das Paket nicht mitbringt
    const UNIVERSITY: &str = "listen = \"127.0.0.1:8000\"\nprofile = \"university\"\n\
        [ui]\npublic_url = \"https://ai.example.org\"\n\
        [auth]\nmethods = [\"passkey\", \"totp\"]\nregistration = \"ldap\"\n\
        [ldap]\nserver = \"ldap.example.org\"\nencryption = \"ldaps\"\nbase_dn = \"dc=example,dc=org\"\n\
        [privacy]\nexpire_usage = true\n\
        [[nodes]]\nname = \"spark1\"\nmemory_total_mb = 120000\n";

    #[test]
    fn package_config_is_neutral() {
        for text in [
            include_str!("../../packaging/proxy/config.toml"),
            include_str!("../../packaging/proxy/config.de.toml"),
        ] {
            let package = Config::parse(text).unwrap();
            assert_eq!(package.profile, Profile::General);
            for word in ["Hochschul", "ohm", "th-nuernberg", "rehfeld", "EFI"] {
                assert!(!text.contains(word), "{word} in der Paket-Config");
            }
        }
        let university = Config::parse(UNIVERSITY).unwrap();
        assert_eq!(university.profile, Profile::University);
    }

    #[test]
    fn language_is_optional_and_checked() {
        let base = "listen = \"127.0.0.1:8000\"\n[[nodes]]\nname = \"a\"\nmemory_total_mb = 1\n";
        // Ohne Angabe gilt die Sprache des Systems
        assert_eq!(Config::parse(base).unwrap().language, None);
        let en = Config::parse(&format!("language = \"en\"\n{base}")).unwrap();
        assert_eq!(en.install_language(), crate::i18n::Lang::EN);
        assert!(Config::parse(&format!("language = \"fr\"\n{base}")).is_err());
    }

    #[test]
    fn trusted_proxies_by_address_and_network() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert_eq!(net_contains("172.16.0.0/12", ip("172.18.0.1")), Some(true));
        assert_eq!(net_contains("172.16.0.0/12", ip("172.32.0.1")), Some(false));
        assert_eq!(net_contains("10.0.0.5", ip("10.0.0.5")), Some(true));
        assert_eq!(net_contains("fd00::/8", ip("fd12::1")), Some(true));
        assert_eq!(
            net_contains("172.16.0.0/12", ip("::ffff:172.17.0.1")),
            Some(true)
        );
        assert_eq!(net_contains("10.0.0.0/33", ip("10.0.0.1")), None);
        assert_eq!(net_contains("docker", ip("10.0.0.1")), None);
        let ui = UiConfig {
            trusted_proxies: vec!["172.16.0.0/12".into()],
            ..Default::default()
        };
        assert!(ui.trusts(ip("127.0.0.1")) && ui.trusts(ip("172.17.0.1")));
        assert!(!ui.trusts(ip("192.168.1.10")));
        let bad = "listen = \"127.0.0.1:8000\"\n[ui]\ntrusted_proxies = [\"x\"]\n\
                   [[nodes]]\nname = \"a\"\nmemory_total_mb = 1\n";
        assert!(Config::parse(bad).is_err());
    }

    #[test]
    fn ldaps_uses_its_port() {
        let ldap: LdapConfig =
            toml::from_str("server = \"x\"\nencryption = \"ldaps\"\nbase_dn = \"dc=x\"").unwrap();
        assert_eq!(ldap.url(), "ldaps://x:636");
    }

    #[test]
    fn subtitle_blank_counts_as_unset() {
        let ui = |toml: &str| toml::from_str::<UiConfig>(toml).unwrap();
        assert_eq!(ui("").subtitle(), None);
        assert_eq!(ui("subtitle = \"  \"").subtitle(), None);
        assert_eq!(
            ui("subtitle = \" Fakultät AMP \"").subtitle(),
            Some("Fakultät AMP")
        );
    }

    const NODE: &str =
        "listen = \"127.0.0.1:8000\"\n[[nodes]]\nname = \"n\"\nmemory_total_mb = 1000\n";
    const MAIL: &str = "[mail]\nsmtp_server = \"localhost\"\nfrom = \"a@example.org\"\n";
    const LDAP: &str = "[ldap]\nserver = \"x\"\nencryption = \"ldaps\"\nbase_dn = \"dc=x\"\n";

    fn parse(parts: &[&str]) -> Result<Config> {
        Config::parse(&format!("{NODE}{}", parts.concat()))
    }

    fn error(parts: &[&str]) -> String {
        format!("{:#}", parse(parts).unwrap_err())
    }

    #[test]
    fn totp_password_off_by_default_only_with_plain_ldap() {
        assert!(parse(&[]).unwrap().auth.totp_password);
        assert!(parse(&[LDAP]).unwrap().auth.totp_password);
        let plain = LDAP.replace("ldaps", "none");
        assert!(!parse(&[&plain]).unwrap().auth.totp_password);
        // Ausdrücklich gesetzt gilt die Angabe
        let on = format!("{plain}[auth]\ntotp_password = true\n");
        assert!(parse(&[&on]).unwrap().auth.totp_password);
        let off = "[auth]\ntotp_password = false\n";
        assert!(!parse(&[off]).unwrap().auth.totp_password);
    }

    #[test]
    fn auth_defaults_follow_the_other_sections() {
        // Ohne [auth] wie vorher: Passkey und App, Magic Link mit Mail, Registrierung über LDAP
        let plain = parse(&[]).unwrap().auth;
        assert_eq!(plain.methods, [Method::Passkey, Method::Totp]);
        assert_eq!(plain.registration, Registration::None);
        assert_eq!(plain.min_password_length, 10);
        let full = parse(&[MAIL, LDAP]).unwrap().auth;
        assert_eq!(
            full.methods,
            [Method::Passkey, Method::Totp, Method::MagicLink]
        );
        assert_eq!(full.registration, Registration::Ldap);
        // Die veraltete Einstellung nimmt das Passwort auf
        let legacy = parse(&["[ui]\npassword_login = true\n"]).unwrap().auth;
        assert!(legacy.allows(Method::Password));
    }

    #[test]
    fn auth_section_is_read() {
        let auth = parse(&[
            MAIL,
            "[auth]\nmethods = [\"password\", \"magic_link\"]\nregistration = \"local\"\nverify_email = true\nmin_password_length = 12\n",
        ])
        .unwrap()
        .auth;
        assert_eq!(auth.methods, [Method::Password, Method::MagicLink]);
        assert_eq!(auth.registration, Registration::Local);
        assert!(auth.verify_email);
        assert_eq!(auth.min_password_length, 12);
        assert!(!auth.second_factor());
    }

    #[test]
    fn auth_combinations_are_checked() {
        assert!(error(&["[auth]\nmethods = []\n"]).contains("leer"));
        assert!(error(&["[auth]\nmethods = [\"magic_link\"]\n"]).contains("[mail]"));
        assert!(error(&["[auth]\nregistration = \"ldap\"\n"]).contains("[ldap]"));
        assert!(
            error(&["[auth]\nregistration = \"local\"\nverify_email = true\n"]).contains("[mail]")
        );
        assert!(error(&[MAIL, "[auth]\nverify_email = true\n"]).contains("local"));
        assert!(error(&["[auth]\nmethods = [\"sms\"]\n"]).contains("parsen"));
        assert!(
            error(&["[ui]\npassword_login = true\n[auth]\nmethods = [\"passkey\"]\n"])
                .contains("veraltet")
        );
    }

    #[test]
    fn shipped_configs_load() {
        let examples = [
            include_str!("../../config.example.toml"),
            include_str!("../../config.example.de.toml"),
            include_str!("../../packaging/proxy/config.toml"),
            include_str!("../../packaging/proxy/config.de.toml"),
            UNIVERSITY,
            include_str!("../../examples/homelab-password.toml"),
            include_str!("../../examples/homelab-https-mail.toml"),
            include_str!("../../examples/ldap.toml"),
            include_str!("../../examples/team-multiple-machines.toml"),
            include_str!("../../examples/de/homelab-passwort.toml"),
            include_str!("../../examples/de/homelab-https-mail.toml"),
            include_str!("../../examples/de/ldap.toml"),
            include_str!("../../examples/de/team-mehrere-rechner.toml"),
        ];
        for text in examples {
            // Die Passwortdatei gibt es nur auf dem Server
            let text = text.replace(
                "password_file = \"/etc/omega/smtp-password\"",
                "password = \"x\"",
            );
            let config = Config::parse(&text).unwrap();
            // Mit Passkeys muss die Adresse https:// sein, sonst startet der Proxy nicht
            crate::auth::Auth::new(&config.ui, config.auth.allows(Method::Passkey)).unwrap();
        }
    }

    #[test]
    fn mail_encryption_and_login() {
        let mail = |extra: &str| parse(&[&format!("{MAIL}{extra}")]).map(|c| c.mail.unwrap());
        // Bisheriges Verhalten: ohne Angabe STARTTLS, wenn angeboten, Port 25
        let old = mail("").unwrap();
        assert_eq!(
            (old.encryption(), old.port()),
            (MailEncryption::Opportunistic, 25)
        );
        let off = mail("starttls = false\n").unwrap();
        assert_eq!(off.encryption(), MailEncryption::None);
        assert_eq!(mail("encryption = \"tls\"\n").unwrap().port(), 465);
        assert_eq!(mail("encryption = \"starttls\"\n").unwrap().port(), 587);
        assert_eq!(
            mail("encryption = \"starttls\"\nsmtp_port = 2525\n")
                .unwrap()
                .port(),
            2525
        );
        // Passwort aus einer Datei, ohne Zeilenende; in Debug-Ausgaben verborgen
        let file = std::env::temp_dir().join(format!("omega-smtp-{}", rand::random::<u64>()));
        std::fs::write(&file, "geheim\n").unwrap();
        let login = mail(&format!(
            "encryption = \"tls\"\nusername = \"proxy\"\npassword_file = \"{}\"\n",
            file.display()
        ))
        .unwrap();
        assert_eq!(login.credentials(), Some(("proxy", "geheim")));
        assert!(!format!("{login:?}").contains("geheim"));
        let _ = std::fs::remove_file(&file);
        let err = |extra: &str| format!("{:#}", mail(extra).unwrap_err());
        assert!(err("encryption = \"none\"\nstarttls = true\n").contains("veraltet"));
        assert!(err("encryption = \"tls\"\nusername = \"proxy\"\n").contains("gemeinsam"));
        assert!(err("username = \"proxy\"\npassword = \"x\"\n").contains("starttls"));
        assert!(
            err(
                "encryption = \"tls\"\nusername = \"p\"\npassword = \"x\"\npassword_file = \"/x\"\n"
            )
            .contains("beide")
        );
        assert!(err("password_file = \"/gibt/es/nicht\"\n").contains("lesen"));
    }

    #[test]
    fn metrics_need_a_proper_token() {
        let metrics =
            |extra: &str| parse(&[&format!("[metrics]\n{extra}")]).map(|c| c.metrics.unwrap());
        let m = metrics("token = \"0123456789abcdef0123\"\n").unwrap();
        assert_eq!(m.token(), "0123456789abcdef0123");
        assert!(!format!("{m:?}").contains("0123456789"));
        let err = |extra: &str| format!("{:#}", metrics(extra).unwrap_err());
        assert!(err("").contains("token oder token_file"));
        assert!(err("token = \"kurz\"\n").contains("zu kurz"));
        let file = std::env::temp_dir().join(format!("omega-metrics-{}", rand::random::<u64>()));
        std::fs::write(&file, "aaaaaaaaaaaaaaaaaaaaaaaa\n").unwrap();
        let m = metrics(&format!("token_file = \"{}\"\n", file.display())).unwrap();
        assert_eq!(m.token(), "aaaaaaaaaaaaaaaaaaaaaaaa");
        let _ = std::fs::remove_file(file);
        assert!(parse(&[]).unwrap().metrics.is_none());
    }

    #[test]
    fn networks_of_the_other_family_never_match() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        // IPv6: Präfix über 128 ist ungültig, /0 umfasst alles
        assert_eq!(net_contains("fd00::/129", ip("fd00::1")), None);
        assert_eq!(net_contains("::/0", ip("2001:db8::1")), Some(true));
        assert_eq!(net_contains("0.0.0.0/0", ip("192.168.1.1")), Some(true));
        // Netz und Adresse verschiedener Familie: kein Treffer, ungültige Länge bleibt ungültig
        assert_eq!(net_contains("fd00::/8", ip("10.0.0.1")), Some(false));
        assert_eq!(net_contains("10.0.0.0/8", ip("fd00::1")), Some(false));
        assert_eq!(net_contains("fd00::/200", ip("10.0.0.1")), None);
    }

    #[test]
    fn mail_encryption_names_match_the_config_values() {
        for (name, enc) in [
            ("none", MailEncryption::None),
            ("opportunistic", MailEncryption::Opportunistic),
            ("starttls", MailEncryption::Starttls),
            ("tls", MailEncryption::Tls),
        ] {
            assert_eq!(enc.as_str(), name);
            // Der Name ist genau der Wert, den die Konfiguration erwartet
            let toml = format!("{MAIL}encryption = \"{name}\"\n");
            assert_eq!(parse(&[&toml]).unwrap().mail.unwrap().encryption(), enc);
        }
    }

    #[test]
    fn broken_settings_are_rejected_with_a_reason() {
        assert!(error(&["[auth]\nmin_password_length = 0\n"]).contains("mindestens 1"));
        assert!(
            error(&["[metrics]\ntoken = \"0123456789abcdef0123\"\ntoken_file = \"/x\"\n"])
                .contains("beide")
        );
        assert!(error(&["[metrics]\ntoken_file = \"/gibt/es/nicht\"\n"]).contains("lesen"));
        let empty = std::env::temp_dir().join(format!("omega-smtp-{}", rand::random::<u64>()));
        std::fs::write(&empty, "\n").unwrap();
        let err = error(&[&format!(
            "{MAIL}encryption = \"tls\"\nusername = \"p\"\npassword_file = \"{}\"\n",
            empty.display()
        )]);
        let _ = std::fs::remove_file(&empty);
        assert!(err.contains("leer"), "{err}");
        // Ohne Rechner, und ein Rechner ohne Speicherangabe und ohne Agent
        let no_nodes = Config::parse("listen = \"127.0.0.1:8000\"\nnodes = []\n").unwrap_err();
        assert!(format!("{no_nodes:#}").contains("[[nodes]]"));
        let bare = Config::parse("listen = \"127.0.0.1:8000\"\n[[nodes]]\nname = \"n\"\n");
        assert!(format!("{:#}", bare.unwrap_err()).contains("memory_total_mb oder agent"));
    }

    #[test]
    fn ldap_settings_are_checked() {
        assert!(parse(&[LDAP]).is_ok());
        assert!(error(&[&format!("{LDAP}user_filter = \"(uid=x)\"\n")]).contains("{username}"));
        assert!(error(&[&format!("{LDAP}bind_dn = \"cn=proxy\"\n")]).contains("gemeinsam"));
        assert!(
            parse(&[&format!(
                "{LDAP}bind_dn = \"cn=proxy\"\nbind_password = \"x\"\n"
            )])
            .is_ok()
        );
        assert!(error(&[&format!("{LDAP}search_attributes = []\n")]).contains("leer"));
    }

    #[test]
    fn config_file_is_read_from_disk() {
        let missing = Config::load(Path::new("/gibt/es/nicht/config.toml")).unwrap_err();
        assert!(format!("{missing:#}").contains("lesen"), "{missing:#}");
        // Mit deutscher Sprache, damit die Sprache der Installation in den Tests deutsch bleibt
        let file =
            std::env::temp_dir().join(format!("omega-config-{}.toml", rand::random::<u64>()));
        std::fs::write(&file, format!("language = \"de\"\n{NODE}")).unwrap();
        let config = Config::load(&file).unwrap();
        let _ = std::fs::remove_file(&file);
        assert_eq!(config.nodes.len(), 1);
        assert_eq!(config.install_language(), crate::i18n::Lang::DE);
    }
}
