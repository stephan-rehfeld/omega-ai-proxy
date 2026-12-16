//! Benachrichtigungen per E-Mail. Jede Mail entsteht aus einer Vorlage und landet zuerst im
//! Postausgang (Tabelle outbox); ein Hintergrunddienst schickt sie über den SMTP-Server und
//! versucht es bei Fehlern mit wachsendem Abstand erneut. Die Vorlagen liegen je Sprache als
//! Textdateien im Verzeichnis `mail.templates/<sprache>/`, wo sie der Betreiber bearbeiten kann;
//! was dort fehlt oder nicht lesbar ist, kommt aus dem Programm. Deutsche Vorlagen direkt in
//! `mail.templates` (aus der Zeit vor den Sprachen) gelten weiter, solange es unter `de/` keine
//! gibt. Jede Mail geht in der Sprache des Empfängers.

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Mailbox, header::ContentType},
    transport::smtp::{
        authentication::Credentials,
        client::{Tls, TlsParameters},
    },
};
use rusqlite::params;

use crate::{
    config::{MailConfig, MailEncryption},
    db::{Db, now},
    i18n::Lang,
};

/// So oft wird eine Mail versucht, bevor sie mit Fehler liegen bleibt
const MAX_ATTEMPTS: i64 = 8;
/// Versandte Mails bleiben so lange im Postausgang, danach werden sie gelöscht
const KEEP_SENT_DAYS: i64 = 30;
/// Ruhe zwischen zwei Durchläufen, wenn niemand den Dienst weckt
const IDLE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    MagicLink,
    ConfirmEmail,
    Registered,
    Security,
    GroupAdded,
    GroupInvite,
    QuotaGranted,
    RecordingReady,
    UncensoredKey,
}

impl Template {
    pub const ALL: [Template; 9] = [
        Template::MagicLink,
        Template::ConfirmEmail,
        Template::Registered,
        Template::Security,
        Template::GroupAdded,
        Template::GroupInvite,
        Template::QuotaGranted,
        Template::RecordingReady,
        Template::UncensoredKey,
    ];

    /// Dateiname ohne Endung
    pub fn name(self) -> &'static str {
        match self {
            Template::MagicLink => "magic-link",
            Template::ConfirmEmail => "confirm-email",
            Template::Registered => "registered",
            Template::Security => "security",
            Template::GroupAdded => "group-added",
            Template::GroupInvite => "group-invite",
            Template::QuotaGranted => "quota-granted",
            Template::RecordingReady => "recording-ready",
            Template::UncensoredKey => "uncensored-key",
        }
    }

    /// Eingebauter Text in der Sprache; im Hochschulmodus die eigene Fassung, falls es eine gibt
    fn builtin(self, lang: Lang) -> &'static str {
        self.university(lang)
            .filter(|_| crate::i18n::university())
            .unwrap_or_else(|| self.general(lang))
    }

    /// Fassung für den Hochschulmodus (Registrierung mit dem Login der Hochschule, Lehrende)
    fn university(self, lang: Lang) -> Option<&'static str> {
        macro_rules! per_lang {
            ($name:literal) => {
                [
                    include_str!(concat!("../mail/university/de/", $name, ".txt")),
                    include_str!(concat!("../mail/university/en/", $name, ".txt")),
                ]
            };
        }
        let texts = match self {
            Template::GroupInvite => per_lang!("group-invite"),
            Template::QuotaGranted => per_lang!("quota-granted"),
            Template::Registered => per_lang!("registered"),
            _ => return None,
        };
        Some(texts.get(lang.index()).copied().unwrap_or(texts[0]))
    }

    /// Eingebauter Text in der Sprache, in der Reihenfolge der Sprachen in `i18n`
    fn general(self, lang: Lang) -> &'static str {
        macro_rules! per_lang {
            ($name:literal) => {
                [
                    include_str!(concat!("../mail/de/", $name, ".txt")),
                    include_str!(concat!("../mail/en/", $name, ".txt")),
                ]
            };
        }
        let texts = match self {
            Template::MagicLink => per_lang!("magic-link"),
            Template::ConfirmEmail => per_lang!("confirm-email"),
            Template::Registered => per_lang!("registered"),
            Template::Security => per_lang!("security"),
            Template::GroupAdded => per_lang!("group-added"),
            Template::GroupInvite => per_lang!("group-invite"),
            Template::QuotaGranted => per_lang!("quota-granted"),
            Template::RecordingReady => per_lang!("recording-ready"),
            Template::UncensoredKey => per_lang!("uncensored-key"),
        };
        texts.get(lang.index()).copied().unwrap_or(texts[0])
    }
}

/// Vorlagen und die Adresse der Oberfläche für die Links darin
pub struct Templates {
    dir: Option<PathBuf>,
    url: String,
}

impl Default for Templates {
    fn default() -> Self {
        Self::new(None, "http://localhost:8000")
    }
}

impl Templates {
    pub fn new(dir: Option<PathBuf>, public_url: &str) -> Self {
        Self {
            dir,
            url: format!("{}/omega/", public_url.trim_end_matches('/')),
        }
    }

    /// Adresse der Oberfläche, etwa für Links in Mails
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Legt fehlende Vorlagen aller Sprachen mit dem Standardtext an; vorhandene bleiben, wie
    /// sie sind, auch deutsche direkt im Verzeichnis. Gibt die angelegten Dateien zurück.
    pub fn install(&self) -> Result<Vec<PathBuf>> {
        let Some(dir) = &self.dir else {
            return Ok(Vec::new());
        };
        let mut written = Vec::new();
        for lang in Lang::all() {
            let sub = dir.join(lang.code());
            std::fs::create_dir_all(&sub).with_context(|| {
                crate::l!(
                    "Verzeichnis {} anlegen",
                    "creating directory {}",
                    sub.display()
                )
            })?;
            for t in Template::ALL {
                let path = sub.join(format!("{}.txt", t.name()));
                if !path.exists() && !self.legacy(lang, t).is_some_and(|p| p.exists()) {
                    std::fs::write(&path, t.builtin(lang))
                        .with_context(|| crate::l!("{} schreiben", "writing {}", path.display()))?;
                    written.push(path);
                }
            }
        }
        Ok(written)
    }

    /// Deutsche Vorlage aus der Zeit vor den Sprachen, direkt im Verzeichnis
    fn legacy(&self, lang: Lang, t: Template) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        (lang == Lang::DE).then(|| dir.join(format!("{}.txt", t.name())))
    }

    /// Die Datei der Vorlage: die der Sprache, bei Deutsch sonst die alte direkt im Verzeichnis
    fn file(&self, lang: Lang, t: Template) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        let path = dir.join(lang.code()).join(format!("{}.txt", t.name()));
        if path.exists() {
            return Some(path);
        }
        self.legacy(lang, t).filter(|p| p.exists()).or(Some(path))
    }

    /// Betreff und Text in der Sprache; die Datei wird jedes Mal gelesen, damit Änderungen ohne
    /// Neustart gelten
    pub fn render(&self, t: Template, lang: Lang, vars: &[(&str, &str)]) -> (String, String) {
        let file = self.file(lang, t).and_then(|path| {
            match std::fs::read_to_string(&path) {
                Ok(text) => match parse(&text) {
                    Some(parsed) => Some(parsed),
                    None => {
                        tracing::warn!(
                            "{}", crate::l!("Vorlage {} ohne Zeile „Betreff: …“ bzw. „Subject: …“; nehme den Standardtext", "template {} without a line \"Subject: …\" or \"Betreff: …\"; using the default text",
                            path.display()
                        ));
                        None
                    }
                },
                Err(e) => {
                    tracing::warn!("{}", crate::l!("Vorlage {}: {e}; nehme den Standardtext", "template {}: {e}; using the default text", path.display()));
                    None
                }
            }
        });
        let (subject, body) =
            file.unwrap_or_else(|| parse(t.builtin(lang)).expect("eingebaute Vorlage mit Betreff"));
        let mut all = vars.to_vec();
        all.push(("url", &self.url));
        // Zeilenumbrüche im Betreff ergäben kaputte Kopfzeilen
        let subject = fill(&subject, &all).replace(['\r', '\n'], " ");
        (subject, fill(&body, &all))
    }
}

/// Kommentare (#) am Anfang überspringen, dann „Betreff: …“ (oder „Subject: …“), dann der Text
fn parse(text: &str) -> Option<(String, String)> {
    let mut lines = text
        .lines()
        .skip_while(|l| l.starts_with('#') || l.trim().is_empty());
    let first = lines.next()?;
    let subject = first
        .strip_prefix("Betreff:")
        .or_else(|| first.strip_prefix("Subject:"))?
        .trim()
        .to_string();
    let body: Vec<&str> = lines.skip_while(|l| l.trim().is_empty()).collect();
    Some((subject, body.join("\n").trim_end().to_string() + "\n"))
}

/// Ersetzt {{name}} durch den Wert; unbekannte Platzhalter bleiben stehen
fn fill(text: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) => {
                let key = after[..end].trim();
                match vars.iter().find(|(k, _)| *k == key) {
                    Some((_, v)) => out.push_str(v),
                    None => out.push_str(&rest[start..start + 2 + end + 2]),
                }
                rest = &after[end + 2..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Verbindung zum SMTP-Server und Absender
pub struct Sender {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
}

impl Sender {
    pub fn new(cfg: &MailConfig) -> Result<Self> {
        let from = cfg.from.parse().with_context(|| {
            crate::l!(
                "mail.from ist keine Adresse: {}",
                "mail.from is not an address: {}",
                cfg.from
            )
        })?;
        // Opportunistic für interne Gateways, die Mails des freigeschalteten
        // Rechners ohne Anmeldung annehmen: verschlüsselt, wenn möglich (die Mails enthalten
        // Anmeldelinks). Mit Anmeldung ist TLS Pflicht, das prüft die Konfiguration.
        let params = || {
            TlsParameters::new(cfg.smtp_server.clone()).with_context(|| {
                crate::l!(
                    "TLS für den SMTP-Server einrichten",
                    "setting up TLS for the SMTP server"
                )
            })
        };
        let tls = match cfg.encryption() {
            MailEncryption::None => Tls::None,
            MailEncryption::Opportunistic => Tls::Opportunistic(params()?),
            MailEncryption::Starttls => Tls::Required(params()?),
            MailEncryption::Tls => Tls::Wrapper(params()?),
        };
        let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&cfg.smtp_server)
            .port(cfg.port())
            .tls(tls)
            .timeout(Some(Duration::from_secs(30)));
        if let Some((user, password)) = cfg.credentials() {
            builder = builder.credentials(Credentials::new(user.to_string(), password.to_string()));
        }
        let transport = builder.build();
        Ok(Self { transport, from })
    }

    pub async fn send(&self, to: &str, subject: &str, body: &str) -> Result<()> {
        let to: Mailbox = to.parse().with_context(|| {
            crate::l!("keine gültige Adresse: {to}", "not a valid address: {to}")
        })?;
        let message = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(subject)
            .header(ContentType::TEXT_PLAIN)
            .body(body.to_string())?;
        self.transport.send(message).await?;
        Ok(())
    }
}

/// Eine Mail, die versandt werden soll
struct Due {
    id: i64,
    to: String,
    subject: String,
    body: String,
    attempts: i64,
    valid_until: Option<i64>,
}

/// Schickt den Postausgang ab, sobald etwas hineinkommt, sonst jede Minute
pub fn spawn(db: Arc<Db>, sender: Sender) {
    let sender = Arc::new(sender);
    crate::spawn_supervised("Postausgang", move || {
        let (db, sender) = (db.clone(), sender.clone());
        async move {
            loop {
                if let Err(e) = deliver(&db, &sender).await {
                    tracing::warn!("{}", crate::l!("Postausgang: {e:#}", "outbox: {e:#}"));
                }
                tokio::select! {
                    _ = db.mail_wakeup.notified() => {}
                    _ = tokio::time::sleep(IDLE) => {}
                }
            }
        }
    });
}

async fn deliver(db: &Db, sender: &Sender) -> Result<()> {
    let t = now();
    let due: Vec<Due> = {
        let conn = db.conn();
        let mut stmt = conn.prepare(
            "SELECT id, to_addr, subject, body, attempts, valid_until FROM outbox
             WHERE sent_at IS NULL AND to_addr IS NOT NULL AND attempts < ?1
               AND coalesce(next_try, 0) <= ?2
             ORDER BY id LIMIT 50",
        )?;
        stmt.query_map(params![MAX_ATTEMPTS, t], |r| {
            Ok(Due {
                id: r.get(0)?,
                to: r.get(1)?,
                subject: r.get(2)?,
                body: r.get(3)?,
                attempts: r.get(4)?,
                valid_until: r.get(5)?,
            })
        })?
        .collect::<Result<_, _>>()?
    };
    for mail in due {
        // Ein abgelaufener Anmeldelink nützt niemandem mehr
        if mail.valid_until.is_some_and(|v| v <= now()) {
            db.conn().execute(
                "UPDATE outbox SET attempts = ?2, error = 'abgelaufen, nicht mehr versandt', body = '' WHERE id = ?1",
                params![mail.id, MAX_ATTEMPTS],
            )?;
            continue;
        }
        match sender.send(&mail.to, &mail.subject, &mail.body).await {
            Ok(()) => {
                // Mails mit Anmeldelink behalten ihren Text nicht
                db.conn().execute(
                    "UPDATE outbox SET sent_at = ?2, error = NULL,
                         body = CASE WHEN valid_until IS NULL THEN body ELSE '' END
                     WHERE id = ?1",
                    params![mail.id, now()],
                )?;
                tracing::info!("{}", crate::l!("Mail {} versandt", "mail {} sent", mail.id));
                tracing::debug!(
                    "{}",
                    crate::l!(
                        "Mail {} an {}: {}",
                        "mail {} to {}: {}",
                        mail.id,
                        mail.to,
                        mail.subject
                    )
                );
            }
            Err(e) => {
                let attempts = mail.attempts + 1;
                let wait = (60i64 << attempts.min(6)).min(3600);
                tracing::warn!(
                    "{}",
                    crate::l!(
                        "Mail {} nicht versandt (Versuch {attempts} von {MAX_ATTEMPTS}): {e:#}",
                        "mail {} not sent (attempt {attempts} of {MAX_ATTEMPTS}): {e:#}",
                        mail.id
                    )
                );
                db.conn().execute(
                    "UPDATE outbox SET attempts = ?2, next_try = ?3, error = ?4 WHERE id = ?1",
                    params![mail.id, attempts, now() + wait, format!("{e:#}")],
                )?;
            }
        }
    }
    db.conn().execute(
        "DELETE FROM outbox WHERE ts < ?1 AND (sent_at IS NOT NULL OR attempts >= ?2)",
        params![now() - KEEP_SENT_DAYS * 86_400, MAX_ATTEMPTS],
    )?;
    Ok(())
}

impl Db {
    /// Legt eine Mail aus der Vorlage in den Postausgang. Ohne Adresse gibt es keine Mail.
    /// `valid_until` kennzeichnet Mails mit Anmeldelink: Nach dieser Zeit werden sie nicht
    /// mehr versandt, ihr Text wird nach dem Versand gelöscht und nie angezeigt.
    /// `lang` ist die Sprache des Empfängers.
    pub fn notify(
        &self,
        to: Option<&str>,
        lang: Lang,
        t: Template,
        vars: &[(&str, &str)],
        valid_until: Option<i64>,
    ) -> Result<()> {
        let Some(to) = to.map(str::trim).filter(|a| !a.is_empty()) else {
            tracing::debug!(
                "{}",
                crate::l!(
                    "Mail {} ohne Adresse, nicht versandt",
                    "mail {} without address, not sent",
                    t.name()
                )
            );
            return Ok(());
        };
        let (subject, body) = self.templates().render(t, lang, vars);
        self.conn().execute(
            "INSERT INTO outbox (ts, to_addr, subject, body, valid_until) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![now(), to, subject, body, valid_until],
        )?;
        self.mail_wakeup.notify_one();
        Ok(())
    }

    pub fn templates(&self) -> &Templates {
        self.templates.get_or_init(Templates::default)
    }
}

/// Zahlen für den Betrieb (Metriken)
pub struct OperationsCounts {
    /// Konten, die sich anmelden dürfen
    pub users: u64,
    /// Nicht widerrufene API-Keys
    pub keys: u64,
    /// Mails, die noch versandt werden
    pub mail_pending: u64,
    /// Mails, bei denen der Versand aufgegeben wurde
    pub mail_failed: u64,
}

impl Db {
    pub fn operations_counts(&self) -> Result<OperationsCounts> {
        let conn = self.conn();
        let count = |sql: &str| -> Result<u64> {
            Ok(conn.query_row(sql, params![MAX_ATTEMPTS], |r| r.get::<_, i64>(0))? as u64)
        };
        Ok(OperationsCounts {
            users: count("SELECT count(*) FROM users WHERE active = 1 AND blocked = 0 AND ?1 > 0")?,
            keys: count("SELECT count(*) FROM api_keys WHERE revoked_at IS NULL AND ?1 > 0")?,
            mail_pending: count(
                "SELECT count(*) FROM outbox WHERE sent_at IS NULL AND to_addr IS NOT NULL AND attempts < ?1",
            )?,
            mail_failed: count(
                "SELECT count(*) FROM outbox WHERE sent_at IS NULL AND attempts >= ?1",
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_templates_parse() {
        for lang in Lang::all() {
            for (t, text) in Template::ALL
                .iter()
                .flat_map(|t| [Some(t.general(lang)), t.university(lang)].map(|x| (t, x)))
                .filter_map(|(t, x)| x.map(|x| (*t, x)))
            {
                let (subject, body) = parse(text).unwrap();
                assert!(!subject.is_empty(), "{} {}", lang.code(), t.name());
                assert!(
                    !body.starts_with('#') && !body.starts_with('\n'),
                    "{} {}",
                    lang.code(),
                    t.name()
                );
            }
        }
        // Jede Sprache hat eigene Vorlagen
        let en = Lang::parse("en").unwrap();
        assert_ne!(
            Template::MagicLink.builtin(en),
            Template::MagicLink.builtin(Lang::DE)
        );
    }

    #[test]
    fn placeholders_are_filled() {
        let vars = [("name", "Müller"), ("group", "KI")];
        assert_eq!(
            fill("Hallo {{name}}, {{ group }} {{unbekannt}} {{offen", &vars),
            "Hallo Müller, KI {{unbekannt}} {{offen"
        );
    }

    #[test]
    fn edited_templates_win_and_broken_ones_fall_back() {
        let dir = std::env::temp_dir().join(format!("omega-mail-{}", rand::random::<u64>()));
        let t = Templates::new(Some(dir.clone()), "https://proxy.example.org/");
        assert_eq!(
            t.install().unwrap().len(),
            Template::ALL.len() * Lang::all().count()
        );
        assert!(t.install().unwrap().is_empty(), "vorhandene bleiben");
        let de = dir.join("de");
        std::fs::write(
            de.join("group-added.txt"),
            "# Kommentar\nBetreff: In {{group}}\n\nHallo {{username}}: {{url}}\n",
        )
        .unwrap();
        let (subject, body) = t.render(
            Template::GroupAdded,
            Lang::DE,
            &[("group", "KI\nBcc: x"), ("username", "mueller")],
        );
        assert_eq!(subject, "In KI Bcc: x");
        assert_eq!(body, "Hallo mueller: https://proxy.example.org/omega/\n");
        std::fs::write(de.join("group-added.txt"), "kein Betreff").unwrap();
        let (subject, _) = t.render(Template::GroupAdded, Lang::DE, &[("group", "KI")]);
        assert_eq!(subject, "Du bist jetzt in der Gruppe KI");
        let en = Lang::parse("en").unwrap();
        std::fs::write(
            dir.join("en").join("group-added.txt"),
            "Subject: Into {{group}}\n\nHi\n",
        )
        .unwrap();
        let (subject, _) = t.render(Template::GroupAdded, en, &[("group", "AI")]);
        assert_eq!(subject, "Into AI");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_german_templates_still_count() {
        let dir = std::env::temp_dir().join(format!("omega-mail-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("group-added.txt"),
            "Betreff: Alt {{group}}\n\nText\n",
        )
        .unwrap();
        let t = Templates::new(Some(dir.clone()), "https://proxy.example.org/");
        let written = t.install().unwrap();
        assert!(
            !written.contains(&dir.join("de").join("group-added.txt")),
            "keine zweite deutsche"
        );
        let (subject, _) = t.render(Template::GroupAdded, Lang::DE, &[("group", "KI")]);
        assert_eq!(subject, "Alt KI");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sender_builds_for_every_encryption() {
        // Der TLS-Anbieter von rustls muss ohne weitere Einrichtung bereitstehen
        for encryption in [
            MailEncryption::None,
            MailEncryption::Opportunistic,
            MailEncryption::Starttls,
            MailEncryption::Tls,
        ] {
            let login = matches!(encryption, MailEncryption::Starttls | MailEncryption::Tls);
            let cfg = MailConfig {
                smtp_server: "mail.example.org".into(),
                smtp_port: None,
                from: "Omega <noreply@example.org>".into(),
                templates: "mail".into(),
                encryption: Some(encryption),
                starttls: None,
                username: login.then(|| "proxy".into()),
                password: login.then(|| crate::config::Secret("geheim".into())),
                password_file: None,
            };
            assert!(Sender::new(&cfg).is_ok(), "{}", encryption.as_str());
        }
    }

    #[test]
    fn operations_counts_mails_and_accounts() {
        let db = Db::open(":memory:").unwrap();
        db.ensure_admin("chefin").unwrap();
        db.notify(
            Some("a@example.org"),
            Lang::DE,
            Template::GroupAdded,
            &[("group", "KI")],
            None,
        )
        .unwrap();
        db.notify(
            Some("b@example.org"),
            Lang::DE,
            Template::GroupAdded,
            &[("group", "KI")],
            None,
        )
        .unwrap();
        db.conn()
            .execute(
                "UPDATE outbox SET attempts = ?1 WHERE to_addr = 'b@example.org'",
                params![MAX_ATTEMPTS],
            )
            .unwrap();
        let c = db.operations_counts().unwrap();
        assert_eq!(
            (c.users, c.keys, c.mail_pending, c.mail_failed),
            (1, 0, 1, 1)
        );
    }

    fn config(server: &str, from: &str, encryption: MailEncryption) -> MailConfig {
        MailConfig {
            smtp_server: server.into(),
            smtp_port: Some(1),
            from: from.into(),
            templates: "mail".into(),
            encryption: Some(encryption),
            starttls: None,
            username: None,
            password: None,
            password_file: None,
        }
    }

    #[test]
    fn sender_rejects_bad_settings() {
        let err = Sender::new(&config("127.0.0.1", "keine adresse", MailEncryption::None))
            .err()
            .unwrap();
        assert!(format!("{err:#}").contains("keine adresse"), "{err:#}");
    }

    #[tokio::test]
    async fn invalid_recipient_is_an_error_before_sending() {
        let sender = Sender::new(&config(
            "127.0.0.1",
            "noreply@example.org",
            MailEncryption::None,
        ))
        .unwrap();
        let err = sender.send("kein empfänger", "Betreff", "Text").await;
        assert!(format!("{:#}", err.unwrap_err()).contains("kein empfänger"));
    }

    #[tokio::test]
    async fn expired_links_are_dropped_and_failures_retried_later() {
        let db = Db::open(":memory:").unwrap();
        let vars = [("username", "anna"), ("link", "x"), ("minutes", "15")];
        db.notify(
            Some("alt@example.org"),
            Lang::DE,
            Template::MagicLink,
            &vars,
            Some(now() - 1),
        )
        .unwrap();
        db.notify(
            Some("neu@example.org"),
            Lang::DE,
            Template::MagicLink,
            &vars,
            Some(now() + 600),
        )
        .unwrap();
        // Port 1: niemand nimmt an
        let sender = Sender::new(&config(
            "127.0.0.1",
            "noreply@example.org",
            MailEncryption::None,
        ))
        .unwrap();
        deliver(&db, &sender).await.unwrap();
        let rows: Vec<(String, i64, Option<String>, String)> = db
            .conn()
            .prepare("SELECT to_addr, attempts, error, body FROM outbox ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows[0].1, MAX_ATTEMPTS);
        assert_eq!(
            rows[0].2.as_deref(),
            Some("abgelaufen, nicht mehr versandt")
        );
        assert_eq!(rows[0].3, "", "Text des Links gelöscht");
        assert_eq!(rows[1].1, 1, "ein Versuch");
        assert!(rows[1].2.is_some(), "mit Fehler");
        // Der nächste Versuch kommt erst später
        deliver(&db, &sender).await.unwrap();
        let attempts: i64 = db
            .conn()
            .query_row(
                "SELECT attempts FROM outbox WHERE to_addr = 'neu@example.org'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(attempts, 1);
    }

    #[test]
    fn templates_without_directory_and_unreadable_ones() {
        let t = Templates::new(None, "https://proxy.example.org");
        assert!(t.install().unwrap().is_empty());
        let (subject, _) = t.render(Template::GroupAdded, Lang::DE, &[("group", "KI")]);
        assert_eq!(subject, "Du bist jetzt in der Gruppe KI");
        // Eine Vorlage, die ein Verzeichnis ist, lässt sich nicht lesen: Standardtext
        let dir = std::env::temp_dir().join(format!("omega-mail-{}", rand::random::<u64>()));
        std::fs::create_dir_all(dir.join("de").join("group-added.txt")).unwrap();
        let t = Templates::new(Some(dir.clone()), "https://proxy.example.org");
        let (subject, _) = t.render(Template::GroupAdded, Lang::DE, &[("group", "KI")]);
        assert_eq!(subject, "Du bist jetzt in der Gruppe KI");
        // Liegt eine Datei, wo ein Verzeichnis hin soll, scheitert das Anlegen
        let file = dir.join("datei");
        std::fs::write(&file, "").unwrap();
        let err = Templates::new(Some(file), "https://proxy.example.org")
            .install()
            .unwrap_err();
        assert!(format!("{err:#}").contains("datei"), "{err:#}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn notify_needs_an_address() {
        let db = Db::open(":memory:").unwrap();
        db.notify(None, Lang::DE, Template::GroupAdded, &[], None)
            .unwrap();
        db.notify(
            Some("a@example.org"),
            Lang::DE,
            Template::GroupAdded,
            &[("group", "KI")],
            None,
        )
        .unwrap();
        let mails = db.outbox().unwrap();
        assert_eq!(mails.len(), 1);
        assert_eq!(mails[0].subject, "Du bist jetzt in der Gruppe KI");
    }
}
