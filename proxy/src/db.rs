use std::{
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, bail};
use chrono::{DateTime, Local};
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::{
    accounts::Role,
    quota::{Counter, Denial, Limits, Period, Quota},
    schedule::{self, Entry, Kind, TimeSpec, Weekly},
};

/// So viele Verbindungen nur zum Lesen; dazu kommt die eine zum Schreiben
const READERS: usize = 4;

/// Löschfrist der Nutzungsdaten mit Personenbezug, wenn `privacy.expire_usage` sie
/// einschaltet. Ein Kontingent gilt höchstens `quota::MAX_MONTHS` ab dem Anlegen und
/// braucht damit nichts, was älter ist.
/// Kontingent im Audit-Log, in der Sprache der Installation
fn quota_label(name: String) -> String {
    crate::l!("Kontingent »{name}«", "quota \"{name}\"")
}

pub const USAGE_RETENTION_MONTHS: u32 = 13;

/// SQLite-Datenbank. Geschrieben wird über eine Verbindung hinter einem Mutex; darauf beruhen die
/// atomaren Prüfungen (Kontingent, Aufzeichnung), die Prüfung und Schreiben in einer Sperre
/// erledigen. Lange Lesevorgänge (Auskunft, Dashboards, Audit-Log) und die Prüfung der Keys
/// laufen über eigene Verbindungen, damit sie Anfragen nicht aufhalten; im WAL-Modus lesen sie
/// parallel zum Schreiben.
pub struct Db {
    conn: Mutex<Connection>,
    /// Leer bei ":memory:": jede Verbindung sähe dort eine eigene, leere Datenbank
    readers: Vec<Mutex<Connection>>,
    /// Laut Konfiguration immer Administrator (first_admin)
    pub(crate) config_admin: std::sync::OnceLock<String>,
    /// Vorlagen der Mails; ohne Einstellung die eingebauten
    pub(crate) templates: std::sync::OnceLock<crate::mail::Templates>,
    /// Weckt den Versand, sobald eine Mail im Postausgang liegt
    pub(crate) mail_wakeup: tokio::sync::Notify,
    /// Löschfrist eingeschaltet (privacy.expire_usage); ohne Einstellung aus
    pub(crate) expire_usage: std::sync::OnceLock<bool>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct ApiKey {
    pub id: i64,
    /// Inhaber; ohne Inhaber hat ihn der Betreiber auf dem Server angelegt
    pub user_id: Option<i64>,
    pub name: String,
    pub prefix: String,
    pub revoked: bool,
    /// Super-Keys dürfen unabhängig von allen Einschränkungen immer alles
    pub is_super: bool,
    /// Kontingent, gegen das der Key abgerechnet wird; ohne ist er unbegrenzt
    pub quota_id: Option<i64>,
    /// Erreicht nur uncensored Modelle; normale Keys erreichen sie nie
    pub uncensored: bool,
    /// Bei uncensored: wofür der Key angelegt wurde
    pub purpose: Option<String>,
}

/// Ein angemeldeter Key
#[derive(Clone, Debug)]
pub struct Caller {
    pub key_id: i64,
    pub is_super: bool,
    pub quota_id: Option<i64>,
    /// Inhaber des Keys
    pub user_id: Option<i64>,
    pub is_admin: bool,
    /// Gruppen des Inhabers
    pub groups: Vec<i64>,
    /// Ein uncensored Key: nur uncensored Modelle
    pub uncensored: bool,
}

#[derive(Default)]
pub struct Usage {
    pub key_id: i64,
    pub engine: &'static str,
    pub model: Option<String>,
    pub path: String,
    pub status: u16,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub duration_ms: u64,
    /// Zeit in der Warteschlange des Schedulers, getrennt nach Laden des Modells und Warten auf
    /// andere Anfragen; nur bei Anfragen, die ein Modell reserviert haben
    pub wait_load_ms: Option<u64>,
    pub wait_queue_ms: Option<u64>,
    pub quota_id: Option<i64>,
    pub user_id: Option<i64>,
    /// Der Client hat die Antwort nicht vollständig erhalten; gebucht werden die Token, die die
    /// Engine bis dahin gemeldet hat, bei der Ausgabe mindestens die gestreamten Stücke.
    pub aborted: bool,
    /// Beginn einer gezählten Anfrage; ihre Token werden den Zeiträumen dieses Zeitpunkts gebucht
    pub counted_at: Option<DateTime<Local>>,
}

/// Wessen Verbrauch gezählt wird
#[derive(Clone, Copy)]
pub enum Scope {
    Key(i64),
    /// Kontingent und Benutzer: Die Grenzen eines Gruppenkontingents gelten je Mitglied.
    /// Keys ohne Inhaber zählen unter Benutzer 0.
    Quota(i64, i64),
    /// Alle Anfragen zusammen, für das öffentliche Dashboard
    System,
}

impl Scope {
    fn parts(self) -> (&'static str, i64, i64) {
        match self {
            Scope::Key(id) => ("key", id, 0),
            Scope::Quota(id, user) => ("quota", id, user),
            Scope::System => ("system", 0, 0),
        }
    }
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

fn hash_key(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

impl Db {
    pub fn open(path: &str) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             -- Gelöschtes überschreiben: vernichtete Schlüssel von Aufzeichnungen und geleerte
             -- Mails mit Anmeldelink sollen nicht in freien Seiten der Datei überdauern
             PRAGMA secure_delete = ON;
             CREATE TABLE IF NOT EXISTS api_keys (
                 id INTEGER PRIMARY KEY,
                 name TEXT NOT NULL,
                 key_hash TEXT NOT NULL UNIQUE,
                 prefix TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 revoked_at INTEGER
             );
             CREATE TABLE IF NOT EXISTS usage (
                 id INTEGER PRIMARY KEY,
                 ts INTEGER NOT NULL,
                 key_id INTEGER NOT NULL REFERENCES api_keys(id),
                 engine TEXT NOT NULL,
                 model TEXT,
                 path TEXT NOT NULL,
                 status INTEGER NOT NULL,
                 prompt_tokens INTEGER,
                 completion_tokens INTEGER,
                 duration_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS model_memory (
                 node TEXT NOT NULL,
                 engine TEXT NOT NULL,
                 model TEXT NOT NULL,
                 mb INTEGER NOT NULL,
                 measured_at INTEGER NOT NULL,
                 PRIMARY KEY (node, engine, model)
             );
             CREATE TABLE IF NOT EXISTS schedule (
                 id INTEGER PRIMARY KEY,
                 kind TEXT NOT NULL,
                 node TEXT,
                 engine TEXT,
                 model TEXT,
                 subjects TEXT,
                 valid_from INTEGER,
                 valid_until INTEGER,
                 days TEXT,
                 time_start TEXT,
                 time_end TEXT,
                 every INTEGER NOT NULL DEFAULT 1,
                 note TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 created_by INTEGER
             );
             CREATE TABLE IF NOT EXISTS pool_out (
                 node TEXT PRIMARY KEY,
                 reason TEXT NOT NULL,
                 since INTEGER NOT NULL,
                 by_user TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS quotas (
                 id INTEGER PRIMARY KEY,
                 name TEXT NOT NULL UNIQUE,
                 valid_from INTEGER,
                 valid_until INTEGER,
                 days TEXT,
                 time_start TEXT,
                 time_end TEXT,
                 models TEXT,
                 tokens_hour INTEGER, tokens_day INTEGER, tokens_week INTEGER, tokens_month INTEGER,
                 tokens_total INTEGER,
                 requests_hour INTEGER, requests_day INTEGER, requests_week INTEGER,
                 requests_month INTEGER, requests_total INTEGER,
                 note TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 shared INTEGER NOT NULL DEFAULT 0
             );
             -- Verbrauch je Key bzw. Kontingent und Zeitraum (z. B. day:2026-11-20). Die Zähler
             -- bleiben erhalten, wenn alte Einträge in usage gelöscht werden.
             CREATE TABLE IF NOT EXISTS usage_counters (
                 scope TEXT NOT NULL,
                 scope_id INTEGER NOT NULL,
                 user_id INTEGER NOT NULL DEFAULT 0,
                 period TEXT NOT NULL,
                 requests INTEGER NOT NULL DEFAULT 0,
                 prompt_tokens INTEGER NOT NULL DEFAULT 0,
                 completion_tokens INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (scope, scope_id, user_id, period)
             );
             CREATE TABLE IF NOT EXISTS users (
                 id INTEGER PRIMARY KEY,
                 username TEXT NOT NULL UNIQUE,
                 email TEXT,
                 role TEXT NOT NULL,
                 active INTEGER NOT NULL DEFAULT 1,
                 blocked INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS groups (
                 id INTEGER PRIMARY KEY,
                 name TEXT NOT NULL UNIQUE,
                 owner_id INTEGER REFERENCES users(id),
                 created_at INTEGER NOT NULL
             );
             -- Über den Benutzernamen, damit auch Personen ohne Konto Mitglied sein können
             CREATE TABLE IF NOT EXISTS group_members (
                 group_id INTEGER NOT NULL REFERENCES groups(id),
                 username TEXT NOT NULL,
                 added_at INTEGER NOT NULL,
                 PRIMARY KEY (group_id, username)
             );
             CREATE INDEX IF NOT EXISTS usage_ts ON usage (ts);
             -- Aufzeichnungen für Debugging; die Einträge sind verschlüsselt, der Schlüssel der
             -- Aufzeichnung liegt mit dem Hauptschlüssel verschlüsselt in wrapped_key.
             CREATE TABLE IF NOT EXISTS recordings (
                 id INTEGER PRIMARY KEY,
                 key_id INTEGER NOT NULL REFERENCES api_keys(id),
                 user_id INTEGER NOT NULL REFERENCES users(id),
                 count INTEGER NOT NULL,
                 reserved INTEGER NOT NULL,
                 written INTEGER NOT NULL,
                 started_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 ended_at INTEGER,
                 end_reason TEXT,
                 ready_until INTEGER,
                 downloaded_at INTEGER,
                 deleted_at INTEGER,
                 wrapped_key BLOB
             );
             CREATE TABLE IF NOT EXISTS recording_entries (
                 recording_id INTEGER NOT NULL REFERENCES recordings(id),
                 seq INTEGER NOT NULL,
                 ts INTEGER NOT NULL,
                 data BLOB NOT NULL,
                 PRIMARY KEY (recording_id, seq)
             );
             -- Postausgang der Mails; versandte bleiben eine Weile zur Nachverfolgung
             CREATE TABLE IF NOT EXISTS outbox (
                 id INTEGER PRIMARY KEY,
                 ts INTEGER NOT NULL,
                 to_addr TEXT,
                 subject TEXT NOT NULL,
                 body TEXT NOT NULL,
                 sent_at INTEGER
             );
             -- Proben der Auslastung je Rechner für das öffentliche Dashboard
             CREATE TABLE IF NOT EXISTS utilization (
                 ts INTEGER NOT NULL,
                 node TEXT NOT NULL,
                 budget_mb INTEGER,
                 used_mb INTEGER NOT NULL,
                 loaded INTEGER NOT NULL,
                 in_flight INTEGER NOT NULL,
                 waiting INTEGER NOT NULL,
                 PRIMARY KEY (ts, node)
             );
             -- Die zur Probe geladenen Modelle, für die Ladezeiten auf der Seite Nutzung
             CREATE TABLE IF NOT EXISTS loaded_models (
                 ts INTEGER NOT NULL,
                 node TEXT NOT NULL,
                 engine TEXT NOT NULL,
                 model TEXT NOT NULL,
                 -- Abstand der Proben: so lange zählt das Modell als geladen
                 secs INTEGER NOT NULL,
                 PRIMARY KEY (ts, node, engine, model)
             );
             -- Übersicht eines abgelaufenen Monats für die Seite Nutzung, ohne Personen, als
             -- JSON (siehe months.rs); sie bleibt, wenn Anfragen und Proben gelöscht werden
             CREATE TABLE IF NOT EXISTS usage_months (
                 month TEXT PRIMARY KEY,
                 created_at INTEGER NOT NULL,
                 data TEXT NOT NULL
             );
             -- Anfrage-Metadaten vergangener Tage, zusammengefasst je Tag bzw. Woche (span 'day'
             -- oder 'week'), Key und Modell (siehe rollup.rs); start ist Mitternacht am ersten Tag
             CREATE TABLE IF NOT EXISTS usage_summary (
                 span TEXT NOT NULL,
                 start INTEGER NOT NULL,
                 key_id INTEGER NOT NULL,
                 user_id INTEGER,
                 quota_id INTEGER,
                 engine TEXT NOT NULL,
                 model TEXT,
                 requests INTEGER NOT NULL,
                 answered INTEGER NOT NULL,
                 aborted INTEGER NOT NULL,
                 prompt_tokens INTEGER NOT NULL,
                 completion_tokens INTEGER NOT NULL,
                 duration_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS usage_summary_start ON usage_summary (start);
             -- Wartezeiten zusammengefasster Anfragen je Stunde, ohne Personen, als JSON
             -- (siehe dashboard::Waits)
             CREATE TABLE IF NOT EXISTS usage_waits (
                 hour INTEGER PRIMARY KEY,
                 data TEXT NOT NULL
             );
             -- Sitzungen der Verwaltungs-API; gespeichert ist nur der Hash des Tokens
             CREATE TABLE IF NOT EXISTS sessions (
                 id INTEGER PRIMARY KEY,
                 user_id INTEGER NOT NULL REFERENCES users(id),
                 token_hash TEXT NOT NULL UNIQUE,
                 prefix TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 revoked_at INTEGER,
                 note TEXT NOT NULL
             );
             -- Authenticator-App (TOTP); das Geheimnis ist mit dem Hauptschlüssel verschlüsselt
             CREATE TABLE IF NOT EXISTS totp (
                 user_id INTEGER PRIMARY KEY REFERENCES users(id),
                 secret BLOB NOT NULL,
                 confirmed INTEGER NOT NULL DEFAULT 0,
                 last_step INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL
             );
             -- Passkeys (WebAuthn): öffentlicher Schlüssel und Zähler als JSON von webauthn-rs
             CREATE TABLE IF NOT EXISTS passkeys (
                 id INTEGER PRIMARY KEY,
                 user_id INTEGER NOT NULL REFERENCES users(id),
                 name TEXT NOT NULL,
                 cred_id TEXT NOT NULL UNIQUE,
                 passkey TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 last_used_at INTEGER
             );
             -- Wiederherstellungscodes für verlorene Geräte; gespeichert ist nur der Hash
             CREATE TABLE IF NOT EXISTS recovery_codes (
                 id INTEGER PRIMARY KEY,
                 user_id INTEGER NOT NULL REFERENCES users(id),
                 code_hash TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 used_at INTEGER
             );
             -- Anmeldelinks per Mail; gespeichert ist nur der Hash, jeder gilt einmal
             CREATE TABLE IF NOT EXISTS magic_links (
                 id INTEGER PRIMARY KEY,
                 user_id INTEGER NOT NULL REFERENCES users(id),
                 token_hash TEXT NOT NULL UNIQUE,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 used_at INTEGER
             );
             -- Lokale Registrierungen, die noch auf die Bestätigung per Mail warten; erst dann
             -- entsteht das Konto. Gespeichert sind Hash des Passworts und des Tokens.
             CREATE TABLE IF NOT EXISTS registrations (
                 id INTEGER PRIMARY KEY,
                 username TEXT NOT NULL,
                 email TEXT NOT NULL,
                 password_hash TEXT NOT NULL,
                 token_hash TEXT NOT NULL UNIQUE,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL
             );
             -- Modelle, die ein Administrator als uncensored markiert hat, als engine/modell
             CREATE TABLE IF NOT EXISTS uncensored_models (
                 model TEXT PRIMARY KEY,
                 marked_at INTEGER NOT NULL,
                 marked_by TEXT NOT NULL
             );
             -- Was ein Modell (engine/modell) versteht und erzeugt, siehe modalities.rs: erkannt
             -- (detected_*, detected_at NULL = noch nicht) und von Hand (input/output, NULL =
             -- die Erkennung gilt), je als Liste mit Kommas; dazu der Einsatzzweck
             CREATE TABLE IF NOT EXISTS model_info (
                 model TEXT PRIMARY KEY,
                 detected_in TEXT,
                 detected_out TEXT,
                 detected_via TEXT,
                 detected_raw TEXT,
                 detected_at INTEGER,
                 input TEXT,
                 output TEXT,
                 purpose TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS audit_log (
                 id INTEGER PRIMARY KEY,
                 ts INTEGER NOT NULL,
                 actor TEXT NOT NULL,
                 action TEXT NOT NULL,
                 detail TEXT NOT NULL
             );",
        )?;
        migrate(&conn)?;
        let readers = if path == ":memory:" {
            Vec::new()
        } else {
            (0..READERS)
                .map(|_| {
                    let reader = Connection::open(path)?;
                    reader.execute_batch("PRAGMA query_only = ON;")?;
                    Ok(Mutex::new(reader))
                })
                .collect::<Result<_>>()?
        };
        Ok(Self {
            conn: Mutex::new(conn),
            readers,
            config_admin: Default::default(),
            templates: Default::default(),
            mail_wakeup: Default::default(),
            expire_usage: Default::default(),
        })
    }

    pub(crate) fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Eine Verbindung nur zum Lesen: die erste freie, sonst die erste. Sie sieht, was die
    /// Schreibverbindung zuletzt festgeschrieben hat.
    pub(crate) fn read(&self) -> std::sync::MutexGuard<'_, Connection> {
        let Some(first) = self.readers.first() else {
            return self.conn();
        };
        self.readers
            .iter()
            .find_map(|r| r.try_lock().ok())
            .unwrap_or_else(|| first.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Legt einen Key an und gibt ihn im Klartext zurück. Gespeichert wird nur der Hash.
    pub fn create_key(
        &self,
        actor: &str,
        name: &str,
        is_super: bool,
        quota_id: Option<i64>,
        user_id: Option<i64>,
    ) -> Result<(i64, String)> {
        self.insert_key(actor, name, is_super, quota_id, user_id, None)
    }

    /// Legt einen uncensored Key an. Ob der Inhaber das darf und ob er es bestätigt hat, prüft
    /// die Dienstschicht; hier nur, dass ein Kontingent auch uncensored ist. `note` steht mit
    /// dem Zweck im Audit-Log, etwa womit der Inhaber bestätigt hat.
    pub fn create_uncensored_key(
        &self,
        actor: &str,
        name: &str,
        quota_id: Option<i64>,
        user_id: Option<i64>,
        purpose: Option<&str>,
        note: &str,
    ) -> Result<(i64, String)> {
        self.insert_key(actor, name, false, quota_id, user_id, Some((purpose, note)))
    }

    fn insert_key(
        &self,
        actor: &str,
        name: &str,
        is_super: bool,
        quota_id: Option<i64>,
        user_id: Option<i64>,
        uncensored: Option<(Option<&str>, &str)>,
    ) -> Result<(i64, String)> {
        if is_super && quota_id.is_some() {
            bail!(crate::tr!("err.super_no_quota"));
        }
        if is_super && uncensored.is_some() {
            bail!(crate::tr!("err.super_anything"));
        }
        let mut bytes = [0u8; 24];
        rand::rng().fill_bytes(&mut bytes);
        let key = format!("omega-{}", hex::encode(bytes));
        let prefix = key[..14].to_string();
        let conn = self.conn();
        // Prüfung und Schreiben in derselben Acquisition: remove_quota könnte das Kontingent
        // sonst zwischen Prüfung und Einfügen löschen. Die Fremdschlüssel prüft das mitgelieferte
        // SQLite zwar auch (SQLITE_DEFAULT_FOREIGN_KEYS), aber nur mit einer Meldung ohne Namen.
        if let Some(id) = quota_id {
            match Self::quota_kind(&conn, id)? {
                None => bail!(crate::tr!("err.no_quota", id = id)),
                Some(true) if uncensored.is_none() => bail!(crate::tr!("err.quota_needs_unc_key")),
                Some(false) if uncensored.is_some() => {
                    bail!(crate::tr!("err.unc_needs_unc_quota"))
                }
                Some(_) => {}
            }
        }
        let purpose = uncensored.and_then(|(p, _)| p).map(str::trim);
        conn.execute(
            "INSERT INTO api_keys (name, key_hash, prefix, created_at, is_super, quota_id, user_id,
                                   uncensored, purpose)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                name,
                hash_key(&key),
                prefix,
                now(),
                is_super,
                quota_id,
                user_id,
                uncensored.is_some(),
                purpose
            ],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        let owner = match user_id {
            Some(u) => self
                .user(u)?
                .map(|u| u.username)
                .unwrap_or_else(|| format!("#{u}")),
            None => crate::l!("den Betreiber", "the operator"),
        };
        let kind = match (is_super, quota_id) {
            (true, _) => crate::l!("Super-Key", "super key"),
            (false, Some(q)) => quota_label(self.quota(q)?.map(|q| q.name).unwrap_or_default()),
            (false, None) => crate::l!("unbegrenzt", "unlimited"),
        };
        let extra = match uncensored {
            None => String::new(),
            Some((purpose, note)) => {
                let purpose = purpose
                    .map(|p| crate::l!(", Zweck: {}", ", purpose: {}", p.trim()))
                    .unwrap_or_default();
                let note = if note.is_empty() {
                    String::new()
                } else {
                    format!(", {note}")
                };
                format!(", uncensored{purpose}{note}")
            }
        };
        let action = if uncensored.is_some() {
            "key.create.uncensored"
        } else {
            "key.create"
        };
        self.audit(
            actor,
            action,
            &crate::l!(
                "Key »{name}« (#{id}) für {owner}, {kind}{extra}",
                "key \"{name}\" (#{id}) for {owner}, {kind}{extra}"
            ),
        )?;
        Ok((id, key))
    }

    pub fn list_keys(&self) -> Result<Vec<ApiKey>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, name, prefix, revoked_at IS NOT NULL, is_super, quota_id, user_id,
                    uncensored, purpose
             FROM api_keys ORDER BY id",
        )?;
        let keys = stmt
            .query_map([], |r| {
                Ok(ApiKey {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    prefix: r.get(2)?,
                    revoked: r.get(3)?,
                    is_super: r.get(4)?,
                    quota_id: r.get(5)?,
                    user_id: r.get(6)?,
                    uncensored: r.get(7)?,
                    purpose: r.get(8)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(keys)
    }

    pub fn revoke_key(&self, actor: &str, id: i64) -> Result<bool> {
        let name = self.key(id)?.map(|k| k.name).unwrap_or_default();
        let changed = self.conn().execute(
            "UPDATE api_keys SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
            params![now(), id],
        )?;
        if changed > 0 {
            self.audit(
                actor,
                "key.revoke",
                &crate::l!("Key »{name}« (#{id})", "key \"{name}\" (#{id})"),
            )?;
        }
        Ok(changed > 0)
    }

    /// Prüft einen Key. Widerrufene Keys gelten nicht, ebenso wenig Keys gesperrter oder
    /// deaktivierter Benutzer und uncensored Keys, deren Inhaber sie so nicht mehr haben dürfte
    /// (siehe [`uncensored_key_valid`]); der Fehler nennt den Grund.
    /// Ein abgelehnter Key liefert den Schlüssel der Meldung in den Sprachdateien
    pub fn authenticate(&self, key: &str) -> Result<Result<Caller, &'static str>> {
        struct Row {
            key_id: i64,
            is_super: bool,
            quota_id: Option<i64>,
            user_id: Option<i64>,
            username: Option<String>,
            role: Option<String>,
            active: Option<bool>,
            blocked: Option<bool>,
            uncensored: bool,
            permission: Option<bool>,
            quota: Option<(bool, Option<i64>)>,
        }
        let row: Option<Row> = self
            .read()
            .query_row(
                "SELECT k.id, k.is_super, k.quota_id, k.user_id, u.username, u.role, u.active, u.blocked,
                        k.uncensored, u.uncensored, q.id IS NOT NULL, q.uncensored, q.owner_id
                 FROM api_keys k LEFT JOIN users u ON u.id = k.user_id
                                 LEFT JOIN quotas q ON q.id = k.quota_id
                 WHERE k.key_hash = ?1 AND k.revoked_at IS NULL",
                params![hash_key(key)],
                |r| {
                    Ok(Row {
                        key_id: r.get(0)?,
                        is_super: r.get(1)?,
                        quota_id: r.get(2)?,
                        user_id: r.get(3)?,
                        username: r.get(4)?,
                        role: r.get(5)?,
                        active: r.get(6)?,
                        blocked: r.get(7)?,
                        uncensored: r.get(8)?,
                        permission: r.get(9)?,
                        quota: if r.get(10)? {
                            Some((r.get(11)?, r.get(12)?))
                        } else {
                            None
                        },
                    })
                },
            )
            .optional()?;
        let Some(row) = row else {
            return Ok(Err("deny.key_invalid"));
        };
        if row.blocked == Some(true) {
            return Ok(Err("deny.key_user_locked"));
        }
        if row.active == Some(false) {
            return Ok(Err("deny.key_user_disabled"));
        }
        let role = row.role.as_deref().and_then(|r| Role::parse(r).ok());
        if row.uncensored
            && !row.is_super
            && !uncensored_key_valid(
                row.user_id,
                role,
                row.permission.unwrap_or(false),
                row.quota_id,
                row.quota,
            )
        {
            return Ok(Err("deny.key_unc_permission"));
        }
        let groups = match &row.username {
            Some(name) => self.groups_of(name)?.into_iter().map(|g| g.id).collect(),
            None => Vec::new(),
        };
        Ok(Ok(Caller {
            key_id: row.key_id,
            is_super: row.is_super,
            quota_id: row.quota_id,
            user_id: row.user_id,
            is_admin: role == Some(Role::Admin),
            groups,
            uncensored: row.uncensored,
        }))
    }

    pub fn key(&self, id: i64) -> Result<Option<ApiKey>> {
        Ok(self.list_keys()?.into_iter().find(|k| k.id == id))
    }

    pub fn record_usage(&self, u: &Usage) -> Result<()> {
        self.conn().execute(
            "INSERT INTO usage (ts, key_id, engine, model, path, status, prompt_tokens,
                                completion_tokens, duration_ms, quota_id, user_id, aborted,
                                wait_load_ms, wait_queue_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                now(),
                u.key_id,
                u.engine,
                u.model,
                u.path,
                u.status,
                u.prompt_tokens,
                u.completion_tokens,
                u.duration_ms,
                u.quota_id,
                u.user_id,
                u.aborted,
                u.wait_load_ms,
                u.wait_queue_ms
            ],
        )?;
        Ok(())
    }

    /// Alle Messungen: Rechner, Engine, Modell, MB
    pub fn model_memories(&self) -> Result<Vec<(String, String, String, u64)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT node, engine, model, mb FROM model_memory")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    pub fn set_model_memory(&self, node: &str, engine: &str, model: &str, mb: u64) -> Result<()> {
        self.conn().execute(
            "INSERT INTO model_memory (node, engine, model, mb, measured_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (node, engine, model) DO UPDATE SET mb = ?4, measured_at = ?5",
            params![node, engine, model, mb, now()],
        )?;
        Ok(())
    }

    pub fn add_schedule(&self, actor: &str, e: &Entry) -> Result<i64> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO schedule (kind, note, created_at, created_by) VALUES (?1, ?2, ?3, ?4)",
            params![e.kind_name(), e.note, now(), e.created_by],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.write_schedule(id, e)?;
        self.audit(
            actor,
            "schedule.add",
            &format!(
                "{} {}, {} (#{id})",
                e.kind_label(),
                e.subject(),
                e.time.describe()
            ),
        )?;
        Ok(id)
    }

    pub fn update_schedule(&self, actor: &str, e: &Entry) -> Result<()> {
        self.write_schedule(e.id, e)?;
        self.audit(
            actor,
            "schedule.update",
            &format!(
                "{} {}, {} (#{})",
                e.kind_label(),
                e.subject(),
                e.time.describe(),
                e.id
            ),
        )
    }

    /// Art, Gegenstand, Zeit und Anmerkung eines bestehenden Eintrags setzen
    fn write_schedule(&self, id: i64, e: &Entry) -> Result<()> {
        let (days, start, end, every) = match &e.time.weekly {
            Some(w) => (
                Some(schedule::days_code(&w.days)),
                Some(w.start.format("%H:%M").to_string()),
                Some(w.end.format("%H:%M").to_string()),
                w.every,
            ),
            None => (None, None, None, 1),
        };
        let (node, engine, model, subjects) = match &e.kind {
            Kind::Pin {
                node,
                engine,
                model,
            } => (Some(node), Some(engine), Some(model), None),
            Kind::Exclusive {
                keys,
                users,
                groups,
            } => {
                let subjects =
                    serde_json::json!({ "keys": keys, "users": users, "groups": groups });
                (None, None, None, Some(subjects.to_string()))
            }
            Kind::Window { models } => (None, None, None, Some(serde_json::to_string(models)?)),
            Kind::Maintenance { node } => (Some(node), None, None, None),
        };
        self.conn().execute(
            "UPDATE schedule SET kind = ?2, node = ?3, engine = ?4, model = ?5, subjects = ?6, valid_from = ?7,
                    valid_until = ?8, days = ?9, time_start = ?10, time_end = ?11, every = ?12, note = ?13
             WHERE id = ?1",
            params![id, e.kind_name(), node, engine, model, subjects, e.time.from, e.time.until, days, start, end, every, e.note],
        )?;
        Ok(())
    }

    pub fn list_schedule(&self) -> Result<Vec<Entry>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, kind, node, engine, model, subjects, valid_from, valid_until, days, time_start,
                    time_end, note, every, created_by
             FROM schedule ORDER BY id",
        )?;
        type Row = (
            i64,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            u32,
            Option<i64>,
        );
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
                r.get(12)?,
                r.get(13)?,
            ))
        })?;
        let mut list = Vec::new();
        for row in rows {
            let (
                id,
                kind,
                node,
                engine,
                model,
                subjects,
                from,
                until,
                days,
                start,
                end,
                note,
                every,
                created_by,
            ): Row = row?;
            let subjects = subjects.unwrap_or_else(|| "[]".into());
            let kind = match kind.as_str() {
                "pin" => Kind::Pin {
                    node: node.unwrap_or_default(),
                    engine: engine.unwrap_or_default(),
                    model: model.unwrap_or_default(),
                },
                "exklusiv" => {
                    // Früher eine Liste von Keys, jetzt Keys, Benutzer und Gruppen
                    let v: serde_json::Value = serde_json::from_str(&subjects)?;
                    let ids = |v: Option<&serde_json::Value>| -> Vec<i64> {
                        v.and_then(serde_json::Value::as_array)
                            .map(|a| a.iter().filter_map(serde_json::Value::as_i64).collect())
                            .unwrap_or_default()
                    };
                    if v.is_array() {
                        Kind::Exclusive {
                            keys: ids(Some(&v)),
                            users: Vec::new(),
                            groups: Vec::new(),
                        }
                    } else {
                        Kind::Exclusive {
                            keys: ids(v.get("keys")),
                            users: ids(v.get("users")),
                            groups: ids(v.get("groups")),
                        }
                    }
                }
                "fenster" => Kind::Window {
                    models: serde_json::from_str(&subjects)?,
                },
                "wartung" => Kind::Maintenance {
                    node: node.unwrap_or_default(),
                },
                other => anyhow::bail!(crate::l!(
                    "Zeitplan-Eintrag {id}: unbekannte Art {other}",
                    "schedule entry {id}: unknown kind {other}"
                )),
            };
            let weekly = match (days, start, end) {
                (Some(days), Some(start), Some(end)) => {
                    let (start, end) = schedule::parse_time_range(&format!("{start}-{end}"))?;
                    Some(Weekly {
                        days: schedule::parse_days(&days)?,
                        start,
                        end,
                        every,
                    })
                }
                _ => None,
            };
            list.push(Entry {
                id,
                kind,
                time: TimeSpec {
                    from,
                    until,
                    weekly,
                },
                note,
                created_by,
            });
        }
        Ok(list)
    }

    pub fn remove_schedule(&self, actor: &str, id: i64) -> Result<bool> {
        let changed = self
            .conn()
            .execute("DELETE FROM schedule WHERE id = ?1", params![id])?;
        if changed > 0 {
            self.audit(
                actor,
                "schedule.remove",
                &crate::l!("Eintrag #{id}", "entry #{id}"),
            )?;
        }
        Ok(changed > 0)
    }

    /// Rechner von Hand aus dem Pool nehmen; bleibt so bis pool_in
    pub fn pool_out(&self, actor: &str, node: &str, reason: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO pool_out (node, reason, since, by_user) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (node) DO UPDATE SET reason = ?2",
            params![node, reason, now(), actor],
        )?;
        let why = if reason.is_empty() {
            String::new()
        } else {
            format!(": {reason}")
        };
        self.audit(
            actor,
            "node.out",
            &crate::l!(
                "{node} aus dem Pool genommen{why}",
                "{node} taken out of the pool{why}"
            ),
        )
    }

    /// Liefert, ob der Rechner herausgenommen war
    pub fn pool_in(&self, actor: &str, node: &str) -> Result<bool> {
        let changed = self
            .conn()
            .execute("DELETE FROM pool_out WHERE node = ?1", params![node])?;
        if changed > 0 {
            self.audit(
                actor,
                "node.in",
                &crate::l!("{node} wieder im Pool", "{node} back in the pool"),
            )?;
        }
        Ok(changed > 0)
    }

    pub fn pool_out_list(&self) -> Result<Vec<PoolOut>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT node, reason, since, by_user FROM pool_out ORDER BY node")?;
        let rows = stmt.query_map([], |r| {
            Ok(PoolOut {
                node: r.get(0)?,
                reason: r.get(1)?,
                since: r.get(2)?,
                by: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_key_quota(&self, actor: &str, key_id: i64, quota_id: Option<i64>) -> Result<()> {
        let conn = self.conn();
        // Prüfung und Schreiben in derselben Acquisition (siehe create_key). Ein uncensored Key
        // bleibt bei uncensored Kontingenten, ein normaler bei normalen.
        if let Some(id) = quota_id {
            let Some(uncensored) = Self::quota_kind(&conn, id)? else {
                bail!(crate::tr!("err.no_quota", id = id));
            };
            let key: Option<bool> = conn
                .query_row(
                    "SELECT uncensored FROM api_keys WHERE id = ?1",
                    params![key_id],
                    |r| r.get(0),
                )
                .optional()?;
            match key {
                Some(false) if uncensored => {
                    bail!(crate::tr!("err.normal_key_unc_quota"))
                }
                Some(true) if !uncensored => {
                    bail!(crate::tr!("err.unc_key_only_unc"))
                }
                _ => {}
            }
        }
        let changed = conn.execute(
            "UPDATE api_keys SET quota_id = ?1 WHERE id = ?2 AND is_super = 0",
            params![quota_id, key_id],
        )?;
        drop(conn);
        if changed == 0 {
            bail!(crate::tr!("err.no_key_or_super", key_id = key_id));
        }
        let quota = match quota_id {
            Some(q) => quota_label(self.quota(q)?.map(|q| q.name).unwrap_or_default()),
            None => crate::l!("unbegrenzt", "unlimited"),
        };
        self.audit(
            actor,
            "key.quota",
            &crate::l!("Key #{key_id}: {quota}", "key #{key_id}: {quota}"),
        )
    }

    pub fn create_quota(&self, actor: &str, q: &Quota) -> Result<i64> {
        let (days, start, end, every) = match &q.time.weekly {
            Some(w) => (
                Some(schedule::days_code(&w.days)),
                Some(w.start.format("%H:%M").to_string()),
                Some(w.end.format("%H:%M").to_string()),
                w.every,
            ),
            None => (None, None, None, 1),
        };
        let models = q.models.as_ref().map(serde_json::to_string).transpose()?;
        let limits: Vec<Option<u64>> = Period::ALL
            .iter()
            .map(|p| q.tokens.get(*p))
            .chain(Period::ALL.iter().map(|p| q.requests.get(*p)))
            .collect();
        let conn = self.conn();
        conn.execute(
            "INSERT INTO quotas (name, valid_from, valid_until, days, time_start, time_end, models,
                                 tokens_hour, tokens_day, tokens_week, tokens_month, tokens_total, requests_hour, requests_day, requests_week, requests_month, requests_total, note, created_at,
                                 owner_id, group_id, user_id, shared, every, uncensored, purpose)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
            params![
                q.name, q.time.from, q.time.until, days, start, end, models, limits[0], limits[1], limits[2],
                limits[3], limits[4], limits[5], limits[6], limits[7], limits[8], limits[9], q.note, now(),
                q.owner_id, q.group_id, q.user_id, q.shared, every, q.uncensored, q.purpose
            ],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        let target = match (q.group_id, q.user_id) {
            (Some(g), _) => {
                let name = self.group(g)?.map(|g| g.name).unwrap_or_default();
                crate::l!(" für Gruppe {name}", " for group {name}")
            }
            (_, Some(u)) => {
                let name = self.user(u)?.map(|u| u.username).unwrap_or_default();
                crate::l!(" für {name}", " for {name}")
            }
            _ => String::new(),
        };
        let purpose = q
            .purpose
            .as_deref()
            .map(|p| crate::l!("; Zweck: {p}", "; purpose: {p}"))
            .unwrap_or_default();
        let action = if q.uncensored {
            "quota.create.uncensored"
        } else {
            "quota.create"
        };
        self.audit(
            actor,
            action,
            &crate::l!(
                "Kontingent »{}« (#{id}){target}: {}{purpose}",
                "quota \"{}\" (#{id}){target}: {}{purpose}",
                q.name,
                q.describe()
            ),
        )?;
        Ok(id)
    }

    fn quotas_where(&self, filter: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Quota>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, name, valid_from, valid_until, days, time_start, time_end, models, tokens_hour, tokens_day, tokens_week, tokens_month, tokens_total, requests_hour, requests_day, requests_week, requests_month, requests_total, note,
                    owner_id, group_id, user_id, shared, every, uncensored, purpose
             FROM quotas {filter} ORDER BY id"
        ))?;
        let mut rows = stmt.query(args)?;
        let mut list = Vec::new();
        while let Some(r) = rows.next()? {
            let weekly = match (
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ) {
                (Some(days), Some(start), Some(end)) => {
                    let (start, end) = schedule::parse_time_range(&format!("{start}-{end}"))?;
                    Some(Weekly {
                        days: schedule::parse_days(&days)?,
                        start,
                        end,
                        every: r.get(23)?,
                    })
                }
                _ => None,
            };
            let models: Option<String> = r.get(7)?;
            let (mut tokens, mut requests) = (Limits::default(), Limits::default());
            for (i, p) in Period::ALL.iter().enumerate() {
                tokens.set(*p, r.get(8 + i)?);
                requests.set(*p, r.get(13 + i)?);
            }
            list.push(Quota {
                id: r.get(0)?,
                name: r.get(1)?,
                time: TimeSpec {
                    from: r.get(2)?,
                    until: r.get(3)?,
                    weekly,
                },
                models: models.map(|m| serde_json::from_str(&m)).transpose()?,
                tokens,
                requests,
                note: r.get(18)?,
                owner_id: r.get(19)?,
                group_id: r.get(20)?,
                user_id: r.get(21)?,
                shared: r.get(22)?,
                uncensored: r.get(24)?,
                purpose: r.get(25)?,
            });
        }
        Ok(list)
    }

    pub fn quota(&self, id: i64) -> Result<Option<Quota>> {
        Ok(self.quotas_where("WHERE id = ?1", &[&id])?.pop())
    }

    /// Ob das Kontingent uncensored ist; None, wenn es nicht existiert. Nimmt die Verbindung,
    /// damit die Prüfung mit der zugehörigen Schreibung atomar ist (siehe create_key und
    /// set_key_quota)
    fn quota_kind(conn: &Connection, id: i64) -> Result<Option<bool>> {
        Ok(conn
            .query_row(
                "SELECT uncensored FROM quotas WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn list_quotas(&self) -> Result<Vec<Quota>> {
        self.quotas_where("", &[])
    }

    /// Nur ein Kontingent, an dem keine gültigen Keys mehr hängen, kann entfernt werden.
    /// Widerrufene lösen sich davon; ihr Verbrauch bleibt in `usage`.
    pub fn remove_quota(&self, actor: &str, id: i64) -> Result<()> {
        let name = self.quota(id)?.map(|q| q.name).unwrap_or_default();
        let conn = self.conn();
        let keys: i64 = conn.query_row(
            "SELECT count(*) FROM api_keys WHERE quota_id = ?1 AND revoked_at IS NULL",
            params![id],
            |r| r.get(0),
        )?;
        if keys > 0 {
            bail!(crate::tr!("err.quota_has_keys", id = id, keys = keys));
        }
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE api_keys SET quota_id = NULL WHERE quota_id = ?1 AND revoked_at IS NOT NULL",
            params![id],
        )?;
        if tx.execute("DELETE FROM quotas WHERE id = ?1", params![id])? == 0 {
            bail!(crate::tr!("err.no_quota", id = id));
        }
        tx.commit()?;
        conn.execute(
            "DELETE FROM usage_counters WHERE scope = 'quota' AND scope_id = ?1",
            params![id],
        )?;
        drop(conn);
        self.audit(
            actor,
            "quota.remove",
            &crate::l!("Kontingent »{name}« (#{id})", "quota \"{name}\" (#{id})"),
        )
    }

    /// Verbrauch in den Zeiträumen, in die t fällt
    fn counters(
        conn: &Connection,
        scope: Scope,
        t: DateTime<Local>,
    ) -> Result<Vec<(Period, Counter)>> {
        let (scope, id, user) = scope.parts();
        let mut stmt = conn.prepare_cached(
            "SELECT requests, prompt_tokens, completion_tokens FROM usage_counters
             WHERE scope = ?1 AND scope_id = ?2 AND user_id = ?3 AND period = ?4",
        )?;
        Period::ALL
            .iter()
            .map(|p| {
                let c = stmt
                    .query_row(params![scope, id, user, p.key(t)], |r| {
                        Ok(Counter {
                            requests: r.get(0)?,
                            prompt_tokens: r.get(1)?,
                            completion_tokens: r.get(2)?,
                        })
                    })
                    .optional()?
                    .unwrap_or_default();
                Ok((*p, c))
            })
            .collect()
    }

    pub fn usage_of(&self, scope: Scope, t: DateTime<Local>) -> Result<Vec<(Period, Counter)>> {
        Self::counters(&self.conn(), scope, t)
    }

    /// Verbrauch eines Kontingents je Benutzer in einem Zeitraum
    pub fn quota_usage_by_user(
        &self,
        quota_id: i64,
        period: Period,
        t: DateTime<Local>,
    ) -> Result<Vec<(i64, Counter)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT user_id, requests, prompt_tokens, completion_tokens FROM usage_counters
             WHERE scope = 'quota' AND scope_id = ?1 AND period = ?2 ORDER BY user_id",
        )?;
        let rows = stmt
            .query_map(params![quota_id, period.key(t)], |r| {
                Ok((
                    r.get(0)?,
                    Counter {
                        requests: r.get(1)?,
                        prompt_tokens: r.get(2)?,
                        completion_tokens: r.get(3)?,
                    },
                ))
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Addiert (oder bei negativen Werten subtrahiert) in allen Zeiträumen von t.
    fn add(
        conn: &Connection,
        scope: Scope,
        t: DateTime<Local>,
        requests: i64,
        prompt: i64,
        completion: i64,
    ) -> Result<()> {
        let (scope, id, user) = scope.parts();
        let mut stmt = conn.prepare_cached(
            "INSERT INTO usage_counters (scope, scope_id, user_id, period, requests, prompt_tokens, completion_tokens)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (scope, scope_id, user_id, period) DO UPDATE SET
                 requests = requests + excluded.requests,
                 prompt_tokens = prompt_tokens + excluded.prompt_tokens,
                 completion_tokens = completion_tokens + excluded.completion_tokens",
        )?;
        for p in Period::ALL {
            stmt.execute(params![
                scope,
                id,
                user,
                p.key(t),
                requests,
                prompt,
                completion
            ])?;
        }
        Ok(())
    }

    /// Wo eine Anfrage gezählt wird: im System, beim Key und beim Kontingent je Person. Ein
    /// gemeinsames Gruppenkontingent zählt zusätzlich im Topf der Gruppe (Benutzer 0).
    fn scopes(
        conn: &Connection,
        key_id: i64,
        user_id: Option<i64>,
        quota_id: Option<i64>,
    ) -> Result<Vec<Scope>> {
        let user = user_id.unwrap_or(0);
        let mut scopes = vec![Scope::System, Scope::Key(key_id)];
        if let Some(q) = quota_id {
            scopes.push(Scope::Quota(q, user));
            let shared: bool = conn
                .query_row("SELECT shared FROM quotas WHERE id = ?1", params![q], |r| {
                    r.get(0)
                })
                .optional()?
                .unwrap_or(false);
            if shared && user != 0 {
                scopes.push(Scope::Quota(q, 0));
            }
        }
        Ok(scopes)
    }

    /// Prüft das Kontingent und zählt die Anfrage, in einer Transaktion, damit gleichzeitige
    /// Anfragen die Grenzen nicht gemeinsam überschreiten. `quota` ist None für Keys ohne
    /// Kontingent und für Super-Keys; gezählt wird beim Key trotzdem.
    pub fn begin_request(
        &self,
        key_id: i64,
        user_id: Option<i64>,
        quota: Option<&Quota>,
        t: DateTime<Local>,
    ) -> Result<Result<(), Denial>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if let Some(q) = quota
            && let Err(denial) = q.check_usage(
                &Self::counters(
                    &tx,
                    Scope::Quota(q.id, if q.shared { 0 } else { user_id.unwrap_or(0) }),
                    t,
                )?,
                t,
            )
        {
            return Ok(Err(denial));
        }
        for scope in Self::scopes(&tx, key_id, user_id, quota.map(|q| q.id))? {
            Self::add(&tx, scope, t, 1, 0, 0)?;
        }
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Nimmt eine gezählte Anfrage zurück, die die Engine nie erreicht hat (z. B. Modell nicht ladbar).
    pub fn refund_request(
        &self,
        key_id: i64,
        user_id: Option<i64>,
        quota_id: Option<i64>,
        t: DateTime<Local>,
    ) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for scope in Self::scopes(&tx, key_id, user_id, quota_id)? {
            Self::add(&tx, scope, t, -1, 0, 0)?;
        }
        Ok(tx.commit()?)
    }

    /// Bucht die Token einer beendeten Anfrage in die Zeiträume ihres Beginns.
    pub fn book_tokens(
        &self,
        key_id: i64,
        user_id: Option<i64>,
        quota_id: Option<i64>,
        t: DateTime<Local>,
        prompt: u64,
        completion: u64,
    ) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for scope in Self::scopes(&tx, key_id, user_id, quota_id)? {
            Self::add(&tx, scope, t, 0, prompt as i64, completion as i64)?;
        }
        Ok(tx.commit()?)
    }

    /// Löscht Einzeleinträge der Nutzung, die älter als `days` Tage sind, und die
    /// Zusammenfassungen, die davor beginnen. Die Zähler der Kontingente und Keys und die
    /// Wartezeiten je Stunde (ohne Personen) bleiben unberührt.
    pub fn prune_usage(&self, actor: &str, days: u32) -> Result<usize> {
        let cutoff = now() - i64::from(days) * 86_400;
        let deleted = {
            let conn = self.conn();
            conn.execute("DELETE FROM usage WHERE ts < ?1", params![cutoff])?
                + conn.execute(
                    "DELETE FROM usage_summary WHERE start < ?1",
                    params![cutoff],
                )?
        };
        self.audit(
            actor,
            "usage.prune",
            &crate::l!(
                "{deleted} Einträge älter als {days} Tage gelöscht",
                "{deleted} entries older than {days} days deleted"
            ),
        )?;
        Ok(deleted)
    }

    /// Ob die Löschfrist gilt (privacy.expire_usage). Dann löscht der Dienst alte Nutzungsdaten
    /// und ein Kontingent gilt höchstens `quota::MAX_MONTHS`.
    pub fn expire_usage_enabled(&self) -> bool {
        self.expire_usage.get().copied().unwrap_or(false)
    }

    /// Kontingente, die länger gelten als `quota::MAX_MONTHS` ab dem Anlegen oder unbefristet
    /// sind, enden dann; nötig, sobald die Löschfrist gilt. Gibt die Anzahl der gekürzten zurück.
    pub fn cap_quota_validity(&self) -> Result<usize> {
        Ok(self.conn().execute(
            "UPDATE quotas SET valid_until = unixepoch(created_at, 'unixepoch', ?1)
             WHERE valid_until IS NULL OR valid_until > unixepoch(created_at, 'unixepoch', ?1)",
            params![format!("+{} months", crate::quota::MAX_MONTHS)],
        )?)
    }

    /// Löschfrist: Löscht die Nutzungsdaten mit Personenbezug, die älter als
    /// `USAGE_RETENTION_MONTHS` sind — Einzeleinträge, Zusammenfassungen und die Zähler der Keys
    /// und Kontingente für Zeiträume davor, dazu alle Zähler der Kontingente, die davor
    /// abgelaufen sind, und der Keys, die davor widerrufen wurden. Die Zähler des Systems, die
    /// Wartezeiten je Stunde und die Monatsübersichten sind ohne Personen und bleiben.
    pub fn expire_usage(&self, t: DateTime<Local>) -> Result<usize> {
        let Some(cutoff) = t.checked_sub_months(chrono::Months::new(USAGE_RETENTION_MONTHS)) else {
            return Ok(0);
        };
        let ts = cutoff.timestamp();
        let [hour, day, week, month] =
            [Period::Hour, Period::Day, Period::Week, Period::Month].map(|p| p.key(cutoff));
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let deleted = tx.execute("DELETE FROM usage WHERE ts < ?1", params![ts])?
            + tx.execute("DELETE FROM usage_summary WHERE start < ?1", params![ts])?
            + tx.execute(
                "DELETE FROM usage_counters WHERE scope IN ('key', 'quota')
                   AND ((period LIKE 'hour:%' AND period < ?1) OR (period LIKE 'day:%' AND period < ?2)
                     OR (period LIKE 'week:%' AND period < ?3) OR (period LIKE 'month:%' AND period < ?4))",
                params![hour, day, week, month],
            )?
            + tx.execute(
                "DELETE FROM usage_counters WHERE scope = 'quota'
                   AND scope_id IN (SELECT id FROM quotas WHERE valid_until < ?1)",
                params![ts],
            )?
            + tx.execute(
                "DELETE FROM usage_counters WHERE scope = 'key'
                   AND scope_id IN (SELECT id FROM api_keys WHERE revoked_at < ?1)",
                params![ts],
            )?;
        tx.commit()?;
        Ok(deleted)
    }

    /// Die letzten Einträge des Audit-Logs, neueste zuerst
    pub fn audit_log(&self, limit: u32) -> Result<Vec<(i64, String, String, String)>> {
        self.audit_page("", &[], limit, 0)
    }

    /// Eine Seite des Audit-Logs, neueste zuerst. `search` findet Text in Wer, Vorgang und
    /// Details (ohne Rücksicht auf Groß- und Kleinschreibung bei ASCII); `codes` sind dazu
    /// Vorgänge oder Akteure, deren übersetzte Beschriftung in der Oberfläche passt. Ohne
    /// `search` gilt kein Filter.
    pub fn audit_page(
        &self,
        search: &str,
        codes: &[String],
        limit: u32,
        offset: u32,
    ) -> Result<Vec<(i64, String, String, String)>> {
        let pattern = format!(
            "%{}%",
            search
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let codes = format!(",{},", codes.join(","));
        let conn = self.read();
        let mut stmt = conn.prepare(
            "SELECT ts, actor, action, detail FROM audit_log
             WHERE ?1 = '' OR actor LIKE ?2 ESCAPE '\\' OR action LIKE ?2 ESCAPE '\\'
                OR detail LIKE ?2 ESCAPE '\\'
                OR instr(?3, ',' || action || ',') > 0 OR instr(?3, ',' || actor || ',') > 0
             ORDER BY id DESC LIMIT ?4 OFFSET ?5",
        )?;
        let rows = stmt
            .query_map(params![search, pattern, codes, limit, offset], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Gibt es Geheimnisse, die mit dem Hauptschlüssel der Aufzeichnungen versiegelt sind?
    pub fn has_sealed_secrets(&self) -> Result<bool> {
        Ok(self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM totp)
                 OR EXISTS (SELECT 1 FROM recordings WHERE deleted_at IS NULL)",
            [],
            |r| r.get(0),
        )?)
    }

    /// Nach einem verlorenen Hauptschlüssel: Die Geheimnisse der Authenticator-Apps sind nicht
    /// mehr zu öffnen; ohne sie richten die Personen die App neu ein. Gibt die Zahl zurück.
    pub fn forget_sealed_secrets(&self) -> Result<usize> {
        let n = self.conn().execute("DELETE FROM totp", [])?;
        self.audit(
            "system",
            "totp.reset",
            &crate::l!(
                "Hauptschlüssel neu angelegt, {n} Authenticator-Apps entfernt",
                "master key created anew, {n} authenticator apps removed"
            ),
        )?;
        Ok(n)
    }

    pub fn audit(&self, actor: &str, action: &str, detail: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO audit_log (ts, actor, action, detail) VALUES (?1, ?2, ?3, ?4)",
            params![now(), actor, action, detail],
        )?;
        Ok(())
    }
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names: Vec<String> = stmt
        .query_map([], |r| r.get(1))?
        .collect::<Result<_, _>>()?;
    Ok(names.iter().any(|n| n == column))
}

/// Ältere Datenbanken auf den aktuellen Stand bringen
fn migrate(conn: &Connection) -> Result<()> {
    if !has_column(conn, "users", "password_hash")? {
        conn.execute("ALTER TABLE users ADD COLUMN password_hash TEXT", [])?;
    }
    // Sitzung, die nur das Einrichten von Passkey oder Authenticator-App erlaubt (Registrierung)
    if !has_column(conn, "sessions", "enrolling")? {
        conn.execute(
            "ALTER TABLE sessions ADD COLUMN enrolling INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    // Zufällige Kennung für Passkeys (user handle), damit sie keine Benutzer-ID verrät
    if !has_column(conn, "users", "webauthn_id")? {
        conn.execute("ALTER TABLE users ADD COLUMN webauthn_id TEXT", [])?;
    }
    if !has_column(conn, "api_keys", "is_super")? {
        conn.execute(
            "ALTER TABLE api_keys ADD COLUMN is_super INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !has_column(conn, "api_keys", "quota_id")? {
        conn.execute(
            "ALTER TABLE api_keys ADD COLUMN quota_id INTEGER REFERENCES quotas(id)",
            [],
        )?;
    }
    if !has_column(conn, "usage", "quota_id")? {
        conn.execute("ALTER TABLE usage ADD COLUMN quota_id INTEGER", [])?;
    }
    if !has_column(conn, "usage", "user_id")? {
        conn.execute("ALTER TABLE usage ADD COLUMN user_id INTEGER", [])?;
    }
    if !has_column(conn, "usage", "aborted")? {
        conn.execute(
            "ALTER TABLE usage ADD COLUMN aborted INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !has_column(conn, "usage", "wait_load_ms")? {
        conn.execute("ALTER TABLE usage ADD COLUMN wait_load_ms INTEGER", [])?;
        conn.execute("ALTER TABLE usage ADD COLUMN wait_queue_ms INTEGER", [])?;
    }
    if !has_column(conn, "api_keys", "user_id")? {
        conn.execute(
            "ALTER TABLE api_keys ADD COLUMN user_id INTEGER REFERENCES users(id)",
            [],
        )?;
    }
    for table in ["schedule", "quotas"] {
        if !has_column(conn, table, "every")? {
            conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN every INTEGER NOT NULL DEFAULT 1"),
                [],
            )?;
        }
    }
    if !has_column(conn, "schedule", "created_by")? {
        conn.execute("ALTER TABLE schedule ADD COLUMN created_by INTEGER", [])?;
    }
    if !has_column(conn, "quotas", "shared")? {
        conn.execute(
            "ALTER TABLE quotas ADD COLUMN shared INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    for column in ["owner_id", "group_id", "user_id"] {
        if !has_column(conn, "quotas", column)? {
            conn.execute(
                &format!("ALTER TABLE quotas ADD COLUMN {column} INTEGER"),
                [],
            )?;
        }
    }
    // Die Zähler bekamen mit den Gruppenkontingenten eine Spalte für den Benutzer, die zum
    // Primärschlüssel gehört; SQLite kann den nur durch Neuanlegen ändern.
    if !has_column(conn, "usage_counters", "user_id")? {
        conn.execute_batch(
            "ALTER TABLE usage_counters RENAME TO usage_counters_old;
             CREATE TABLE usage_counters (
                 scope TEXT NOT NULL,
                 scope_id INTEGER NOT NULL,
                 user_id INTEGER NOT NULL DEFAULT 0,
                 period TEXT NOT NULL,
                 requests INTEGER NOT NULL DEFAULT 0,
                 prompt_tokens INTEGER NOT NULL DEFAULT 0,
                 completion_tokens INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (scope, scope_id, user_id, period)
             );
             INSERT INTO usage_counters (scope, scope_id, user_id, period, requests, prompt_tokens, completion_tokens)
             SELECT scope, scope_id, 0, period, requests, prompt_tokens, completion_tokens FROM usage_counters_old;
             DROP TABLE usage_counters_old;",
        )?;
    }
    // Versand der Mails: Versuche, nächster Versuch, letzter Fehler; valid_until bei Mails mit
    // Anmeldelink, die danach nicht mehr verschickt werden
    if !has_column(conn, "outbox", "attempts")? {
        conn.execute_batch(
            "ALTER TABLE outbox ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE outbox ADD COLUMN next_try INTEGER;
             ALTER TABLE outbox ADD COLUMN error TEXT;
             ALTER TABLE outbox ADD COLUMN valid_until INTEGER;",
        )?;
    }
    // Abgeschlossene Registrierung, für die Bestätigung per Mail. Wer schon eine Anmeldung
    // eingerichtet hat, ist registriert.
    if !has_column(conn, "users", "registered_at")? {
        conn.execute_batch(
            "ALTER TABLE users ADD COLUMN registered_at INTEGER;
             UPDATE users SET registered_at = created_at
             WHERE id IN (SELECT user_id FROM totp WHERE confirmed = 1)
                OR id IN (SELECT user_id FROM passkeys);",
        )?;
    }
    // Uncensored: Keys, Kontingente und die Freigabe für Lecturer; vorhandene sind es nicht
    for table in ["api_keys", "quotas", "users"] {
        if !has_column(conn, table, "uncensored")? {
            conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN uncensored INTEGER NOT NULL DEFAULT 0"),
                [],
            )?;
        }
    }
    for table in ["api_keys", "quotas"] {
        if !has_column(conn, table, "purpose")? {
            conn.execute(&format!("ALTER TABLE {table} ADD COLUMN purpose TEXT"), [])?;
        }
    }
    // Gewählte Darstellung der Oberfläche; NULL ist der dunkle Standard
    if !has_column(conn, "users", "theme")? {
        conn.execute("ALTER TABLE users ADD COLUMN theme TEXT", [])?;
    }
    // Gewählte Sprache (Code wie "en"); NULL ist die der Installation
    if !has_column(conn, "users", "language")? {
        conn.execute("ALTER TABLE users ADD COLUMN language TEXT", [])?;
    }
    // Herkunft des Kontos: Nur Konten aus dem Verzeichnis prüft der LDAP-Abgleich. Bisherige
    // Konten mit eigenem Passwort stammen aus dem Testbetrieb, alle anderen aus dem LDAP.
    if !has_column(conn, "users", "source")? {
        conn.execute_batch(
            "ALTER TABLE users ADD COLUMN source TEXT NOT NULL DEFAULT 'local';
             UPDATE users SET source = 'ldap' WHERE password_hash IS NULL;",
        )?;
    }
    // Vom LDAP-Abgleich deaktiviert: nur solche Konten aktiviert er wieder, von Hand
    // deaktivierte nicht
    if !has_column(conn, "users", "ldap_deactivated")? {
        conn.execute(
            "ALTER TABLE users ADD COLUMN ldap_deactivated INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    lowercase_usernames(conn)?;
    // Pins lagen bis zum gemeinsamen Zeitplan in einer eigenen Tabelle.
    let has_pins: bool = conn.query_row(
        "SELECT count(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'pins'",
        [],
        |r| r.get(0),
    )?;
    if has_pins {
        conn.execute_batch(
            "INSERT INTO schedule (kind, node, engine, model, valid_from, valid_until, days, time_start,
                                   time_end, note, created_at)
             SELECT 'pin', node, engine, model, valid_from, valid_until, days, time_start, time_end,
                    note, created_at
             FROM pins;
             DROP TABLE pins;",
        )?;
    }
    Ok(())
}

/// Benutzernamen gelten ohne Groß- und Kleinschreibung (siehe normalize_username); ältere
/// Datenbanken können anders geschriebene enthalten. Gibt es einen Namen in zwei Schreibweisen,
/// bricht der Start ab, statt zwei Konten still zusammenzulegen.
fn lowercase_usernames(conn: &Connection) -> Result<()> {
    use crate::accounts::normalize_username;
    let users: Vec<(i64, String)> = conn
        .prepare("SELECT id, username FROM users")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut seen = std::collections::HashMap::new();
    for (_, name) in &users {
        if let Some(other) = seen.insert(normalize_username(name), name) {
            bail!(
                "die Benutzer {other} und {name} unterscheiden sich nur in der Schreibweise; \
                 bitte eines der Konten umbenennen oder löschen"
            );
        }
    }
    for (id, name) in &users {
        let lower = normalize_username(name);
        if lower != *name {
            conn.execute(
                "UPDATE users SET username = ?1 WHERE id = ?2",
                params![lower, id],
            )?;
        }
    }
    let members: Vec<(i64, String)> = conn
        .prepare("SELECT group_id, username FROM group_members")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (group, name) in members {
        let lower = normalize_username(&name);
        if lower != name {
            // Stand die Person schon kleingeschrieben drin, bleibt der eine Eintrag
            conn.execute(
                "UPDATE OR IGNORE group_members SET username = ?1 WHERE group_id = ?2 AND username = ?3",
                params![lower, group, name],
            )?;
            conn.execute(
                "DELETE FROM group_members WHERE group_id = ?1 AND username = ?2",
                params![group, name],
            )?;
        }
    }
    Ok(())
}

/// Ein von Hand aus dem Pool genommener Rechner
#[derive(Clone, Debug, serde::Serialize)]
pub struct PoolOut {
    pub node: String,
    pub reason: String,
    pub since: i64,
    pub by: String,
}

/// Ob ein uncensored Key gilt. Ohne fremdes Kontingent — unbegrenzt oder am eigenen — braucht
/// der Inhaber die Freigabe (Administrator oder Lecturer mit Erlaubnis); verliert ein Lecturer
/// sie, gelten seine eigenen uncensored Keys nicht mehr. Wer ein fremdes uncensored Kontingent
/// zugeteilt bekam, braucht keine Freigabe; ob es noch gilt, prüft das Kontingent selbst. Ein
/// Kontingent, das nicht uncensored ist, trägt keinen uncensored Key. Keys ohne Inhaber hat der
/// Betreiber auf dem Server angelegt.
/// `quota` ist (uncensored, Lecturer des Kontingents), falls es das Kontingent gibt.
pub fn uncensored_key_valid(
    user_id: Option<i64>,
    role: Option<Role>,
    permission: bool,
    quota_id: Option<i64>,
    quota: Option<(bool, Option<i64>)>,
) -> bool {
    let granter = match (user_id, role) {
        (None, _) => true,
        (Some(_), Some(Role::Admin)) => true,
        (Some(_), Some(Role::Lecturer)) => permission,
        _ => false,
    };
    match (quota_id, quota) {
        (None, _) => granter,
        (Some(_), None) | (Some(_), Some((false, _))) => false,
        (Some(_), Some((true, owner))) => {
            if user_id.is_some() && owner == user_id {
                granter
            } else {
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncensored_keys_need_a_grant_unless_assigned() {
        use Role::*;
        let me = Some(7);
        // Unbegrenzt: nur mit Freigabe
        assert!(uncensored_key_valid(me, Some(Admin), false, None, None));
        assert!(uncensored_key_valid(me, Some(Lecturer), true, None, None));
        assert!(
            !uncensored_key_valid(me, Some(Lecturer), false, None, None),
            "Erlaubnis entzogen"
        );
        assert!(!uncensored_key_valid(me, Some(User), true, None, None));
        // Am eigenen Kontingent: ebenso
        let own = Some((true, me));
        assert!(uncensored_key_valid(me, Some(Lecturer), true, Some(1), own));
        assert!(!uncensored_key_valid(
            me,
            Some(Lecturer),
            false,
            Some(1),
            own
        ));
        // Fremdes uncensored Kontingent: zugeteilt genügt
        let assigned = Some((true, Some(3)));
        assert!(uncensored_key_valid(
            me,
            Some(User),
            false,
            Some(1),
            assigned
        ));
        assert!(uncensored_key_valid(
            me,
            Some(Lecturer),
            false,
            Some(1),
            assigned
        ));
        // Kontingent ohne uncensored oder verschwunden
        let normal = Some((false, Some(3)));
        assert!(!uncensored_key_valid(
            me,
            Some(Admin),
            false,
            Some(1),
            normal
        ));
        assert!(!uncensored_key_valid(me, Some(Admin), false, Some(1), None));
        // Benutzer gelöscht
        assert!(!uncensored_key_valid(me, None, false, None, None));
        // Key des Betreibers
        assert!(uncensored_key_valid(None, None, false, None, None));
    }

    #[test]
    fn old_usernames_are_lowercased_unless_they_collide() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE);
             CREATE TABLE group_members (group_id INTEGER, username TEXT, PRIMARY KEY (group_id, username));
             INSERT INTO users (username) VALUES ('Mueller'), ('anna');
             INSERT INTO group_members VALUES (1, 'Mueller'), (1, 'mueller'), (2, 'ANNA');",
        )
        .unwrap();
        lowercase_usernames(&conn).unwrap();
        let names: Vec<String> = conn
            .prepare("SELECT username FROM users ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(names, ["mueller", "anna"]);
        let members: Vec<(i64, String)> = conn
            .prepare("SELECT group_id, username FROM group_members ORDER BY group_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(members, [(1, "mueller".into()), (2, "anna".into())]);

        conn.execute("INSERT INTO users (username) VALUES ('MUELLER')", [])
            .unwrap();
        let err = lowercase_usernames(&conn).unwrap_err().to_string();
        assert!(err.contains("Schreibweise"), "{err}");
    }

    #[test]
    fn usage_older_than_the_retention_period_is_deleted() {
        use chrono::TimeZone;
        let at = |y, m, d| {
            Local
                .with_ymd_and_hms(y, m, d, 12, 0, 0)
                .unwrap()
                .timestamp()
        };
        let db = Db::open(":memory:").unwrap();
        let (active, _) = db.create_key("system", "aktiv", false, None, None).unwrap();
        let (revoked, _) = db
            .create_key("system", "widerrufen", false, None, None)
            .unwrap();
        let quota = |name: &str, until| {
            let q = Quota {
                id: 0,
                name: name.into(),
                time: TimeSpec {
                    until: Some(until),
                    ..Default::default()
                },
                models: None,
                tokens: Limits::default(),
                requests: Limits::default(),
                note: String::new(),
                owner_id: None,
                group_id: None,
                user_id: None,
                shared: false,
                uncensored: false,
                purpose: None,
            };
            db.create_quota("system", &q).unwrap()
        };
        let (expired, running) = (
            quota("alt", at(2026, 11, 1)),
            quota("neu", at(2027, 12, 31)),
        );
        let conn = db.conn();
        conn.execute(
            "UPDATE api_keys SET revoked_at = ?1 WHERE id = ?2",
            params![at(2026, 10, 1), revoked],
        )
        .unwrap();
        for ts in [at(2026, 11, 1), at(2026, 12, 1)] {
            conn.execute(
                "INSERT INTO usage (ts, key_id, engine, path, status, duration_ms)
                 VALUES (?1, ?2, 'ollama', '/v1/chat/completions', 200, 1)",
                params![ts, active],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO usage_summary (span, start, key_id, engine, requests, answered, aborted,
                                            prompt_tokens, completion_tokens, duration_ms)
                 VALUES ('day', ?1, ?2, 'ollama', 1, 1, 0, 1, 1, 1)",
                params![ts, active],
            )
            .unwrap();
        }
        let counters = [
            ("key", active, "hour:2026-11-15T11"),
            ("key", active, "hour:2026-11-15T12"),
            ("key", active, "day:2026-11-14"),
            ("key", active, "day:2026-11-15"),
            ("key", active, "week:2026-W45"),
            ("key", active, "week:2026-W46"),
            ("key", active, "month:2026-10"),
            ("key", active, "month:2026-11"),
            ("key", active, "total"),
            ("key", revoked, "total"),
            ("quota", expired, "total"),
            ("quota", running, "day:2026-11-01"),
            ("quota", running, "total"),
            ("system", 0, "day:2026-11-01"),
        ];
        for (scope, id, period) in counters {
            conn.execute(
                "INSERT INTO usage_counters (scope, scope_id, period, requests) VALUES (?1, ?2, ?3, 1)",
                params![scope, id, period],
            )
            .unwrap();
        }
        drop(conn);

        // Dreizehn Monate vor dem 15.12.2027 12:00
        let t = Local.with_ymd_and_hms(2027, 12, 15, 12, 0, 0).unwrap();
        assert_eq!(db.expire_usage(t).unwrap(), 2 + 7);
        let conn = db.conn();
        let count = |table: &str| -> i64 {
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!((count("usage"), count("usage_summary")), (1, 1));
        let left: Vec<(String, i64, String)> = conn
            .prepare("SELECT scope, scope_id, period FROM usage_counters ORDER BY rowid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let kept = |scope: &str, id, period: &str| (scope.to_string(), id, period.to_string());
        assert_eq!(
            left,
            [
                kept("key", active, "hour:2026-11-15T12"),
                kept("key", active, "day:2026-11-15"),
                kept("key", active, "week:2026-W46"),
                kept("key", active, "month:2026-11"),
                kept("key", active, "total"),
                kept("quota", running, "total"),
                kept("system", 0, "day:2026-11-01"),
            ]
        );
        drop(conn);
        assert_eq!(
            db.expire_usage(t).unwrap(),
            0,
            "ein zweiter Lauf ändert nichts"
        );
    }

    #[test]
    fn old_quotas_end_twelve_months_after_creation() {
        let db = Db::open(":memory:").unwrap();
        let conn = db.conn();
        // 01.12.2026 und 01.12.2027, jeweils 00:00 UTC
        let (created, year_later) = (1_796_083_200_i64, 1_827_619_200_i64);
        let soon = created + 86_400;
        for (name, until) in [
            ("offen", None),
            ("lang", Some(year_later + 1)),
            ("kurz", Some(soon)),
        ] {
            conn.execute(
                "INSERT INTO quotas (name, valid_until, note, created_at) VALUES (?1, ?2, '', ?3)",
                params![name, until, created],
            )
            .unwrap();
        }
        // Ohne Löschfrist bleibt beim Start jede Gültigkeit, wie sie ist
        migrate(&conn).unwrap();
        drop(conn);
        let untils = || -> Vec<Option<i64>> {
            db.conn()
                .prepare("SELECT valid_until FROM quotas ORDER BY id")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(untils(), [None, Some(year_later + 1), Some(soon)]);
        assert_eq!(db.cap_quota_validity().unwrap(), 2);
        assert_eq!(untils(), [Some(year_later), Some(year_later), Some(soon)]);
    }

    #[test]
    fn deleted_content_is_overwritten() {
        let db = Db::open(":memory:").unwrap();
        let on: i64 = db
            .conn()
            .query_row("PRAGMA secure_delete", [], |r| r.get(0))
            .unwrap();
        assert_eq!(on, 1);
    }

    #[test]
    fn readers_see_committed_writes_and_cannot_write() {
        let dir = std::env::temp_dir().join(format!("omega-db-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("omega.db");
        let db = Db::open(path.to_str().unwrap()).unwrap();
        assert_eq!(db.readers.len(), READERS);
        let (_, key) = db.create_key("system", "k", false, None, None).unwrap();
        // Die Prüfung der Keys läuft über eine Leseverbindung
        assert!(db.authenticate(&key).unwrap().is_ok());
        // Mehrere Leser gleichzeitig, während die Schreibverbindung gehalten wird
        let writer = db.conn();
        let (a, b) = (db.read(), db.read());
        let count = |c: &Connection| -> i64 {
            c.query_row("SELECT count(*) FROM api_keys", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!((count(&a), count(&b)), (1, 1));
        assert!(
            a.execute("DELETE FROM api_keys", []).is_err(),
            "Leseverbindungen schreiben nicht"
        );
        drop((a, b, writer));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn plain_quota(name: &str, uncensored: bool) -> Quota {
        Quota {
            id: 0,
            name: name.into(),
            time: TimeSpec::default(),
            models: None,
            tokens: Limits::default(),
            requests: Limits::default(),
            note: String::new(),
            owner_id: None,
            group_id: None,
            user_id: None,
            shared: false,
            uncensored,
            purpose: None,
        }
    }

    fn err_text<T: std::fmt::Debug>(r: Result<T>) -> String {
        r.unwrap_err().to_string()
    }

    #[test]
    fn keys_only_go_to_matching_quotas() {
        let db = Db::open(":memory:").unwrap();
        let normal = db
            .create_quota("system", &plain_quota("normal", false))
            .unwrap();
        let unc = db
            .create_quota("system", &plain_quota("frei", true))
            .unwrap();
        // Super-Keys haben weder Kontingent noch sind sie uncensored
        assert!(
            err_text(db.create_key("system", "s", true, Some(normal), None)).contains("Super-Keys")
        );
        assert!(
            err_text(db.insert_key("system", "s", true, None, None, Some((None, "n"))))
                .contains("ohnehin")
        );
        assert!(err_text(db.create_key("system", "k", false, Some(999), None)).contains("999"));
        assert!(
            err_text(db.create_key("system", "k", false, Some(unc), None))
                .contains("uncensored Key anlegen")
        );
        assert!(
            err_text(db.create_uncensored_key("system", "u", Some(normal), None, None, ""))
                .contains("uncensored Kontingent")
        );
        assert!(db.list_keys().unwrap().is_empty(), "nichts angelegt");
        let (u, _) = db
            .create_uncensored_key("system", "u", Some(unc), None, Some("Pentest"), "")
            .unwrap();
        let key = db.key(u).unwrap().unwrap();
        assert!(key.uncensored && key.quota_id == Some(unc));
    }

    #[test]
    fn reassigning_keys_checks_quota_and_key() {
        let db = Db::open(":memory:").unwrap();
        let normal = db
            .create_quota("system", &plain_quota("normal", false))
            .unwrap();
        let unc = db
            .create_quota("system", &plain_quota("frei", true))
            .unwrap();
        let (key, _) = db.create_key("system", "k", false, None, None).unwrap();
        let (sup, _) = db.create_key("system", "s", true, None, None).unwrap();
        assert!(err_text(db.set_key_quota("system", key, Some(999))).contains("999"));
        assert!(err_text(db.set_key_quota("system", key, Some(unc))).contains("normaler Key"));
        // Super-Keys und unbekannte Keys bekommen kein Kontingent
        assert!(err_text(db.set_key_quota("system", sup, Some(normal))).contains("Super-Key"));
        assert!(err_text(db.set_key_quota("system", 999, None)).contains("999"));
        assert_eq!(db.key(sup).unwrap().unwrap().quota_id, None);
        db.set_key_quota("system", key, Some(normal)).unwrap();
        assert_eq!(db.key(key).unwrap().unwrap().quota_id, Some(normal));
    }

    #[test]
    fn removing_an_unknown_quota_fails() {
        let db = Db::open(":memory:").unwrap();
        assert!(err_text(db.remove_quota("system", 42)).contains("42"));
        let id = db.create_quota("system", &plain_quota("q", false)).unwrap();
        db.remove_quota("system", id).unwrap();
        assert!(db.quota(id).unwrap().is_none());
    }

    #[test]
    fn repeated_changes_are_audited_once() {
        let db = Db::open(":memory:").unwrap();
        let actions = |db: &Db| -> Vec<String> {
            db.audit_log(100)
                .unwrap()
                .into_iter()
                .map(|e| e.2)
                .collect()
        };
        let (key, _) = db.create_key("system", "k", false, None, None).unwrap();
        assert!(db.revoke_key("admin", key).unwrap());
        assert!(!db.revoke_key("admin", key).unwrap(), "schon widerrufen");
        assert!(!db.remove_schedule("admin", 77).unwrap());
        assert!(!db.pool_in("admin", "gpu1").unwrap(), "war nicht draußen");
        // Ohne Grund steht nur der Rechner im Audit-Log
        db.pool_out("admin", "gpu1", "").unwrap();
        let (_, _, action, detail) = db.audit_log(1).unwrap().remove(0);
        assert_eq!(
            (action.as_str(), detail.as_str()),
            ("node.out", "gpu1 aus dem Pool genommen")
        );
        assert_eq!(db.pool_out_list().unwrap()[0].reason, "");
        assert!(db.pool_in("admin", "gpu1").unwrap());
        assert_eq!(
            actions(&db),
            ["node.in", "node.out", "key.revoke", "key.create"]
        );
    }

    #[test]
    fn audit_log_in_pages_with_search() {
        let db = Db::open(":memory:").unwrap();
        for i in 0..5 {
            db.audit("anna", "key.create", &format!("Key k{i}"))
                .unwrap();
        }
        db.audit("system", "node.out", "100% belegt").unwrap();
        db.audit("bert_x", "login", "ok").unwrap();
        let details = |search: &str, codes: &[&str], limit, offset| -> Vec<String> {
            let codes: Vec<String> = codes.iter().map(|c| c.to_string()).collect();
            db.audit_page(search, &codes, limit, offset)
                .unwrap()
                .into_iter()
                .map(|e| e.3)
                .collect()
        };
        // Seiten, neueste zuerst; hinter dem Ende kommt nichts
        assert_eq!(details("", &[], 2, 0), ["ok", "100% belegt"]);
        assert_eq!(details("", &[], 2, 2), ["Key k4", "Key k3"]);
        assert_eq!(details("", &[], 2, 6), ["Key k0"]);
        assert!(details("", &[], 2, 7).is_empty());
        // Suche in Wer, Vorgang und Details, ohne Groß- und Kleinschreibung
        assert_eq!(details("ANNA", &[], 10, 0).len(), 5);
        assert_eq!(details("node.", &[], 10, 0), ["100% belegt"]);
        assert_eq!(details("k2", &[], 10, 0), ["Key k2"]);
        assert_eq!(details("key k", &[], 2, 2), ["Key k2", "Key k1"]);
        // % und _ sind gewöhnliche Zeichen
        assert_eq!(details("0%", &[], 10, 0), ["100% belegt"]);
        assert_eq!(details("t_x", &[], 10, 0), ["ok"]);
        assert_eq!(details("_", &[], 10, 0), ["ok"]);
        // Vorgänge und Akteure, deren Beschriftung passt; ohne Suchtext gilt kein Filter
        assert_eq!(details("Anmeldung", &["login"], 10, 0), ["ok"]);
        assert_eq!(details("System", &["system"], 10, 0), ["100% belegt"]);
        assert_eq!(details("", &["login"], 10, 0).len(), 7);
        assert_eq!(db.audit_log(3).unwrap().len(), 3);
    }

    #[test]
    fn legacy_and_unknown_schedule_rows() {
        let db = Db::open(":memory:").unwrap();
        // Exklusive Einträge waren früher eine Liste von Keys
        db.conn()
            .execute(
                "INSERT INTO schedule (kind, subjects, note, created_at) VALUES ('exklusiv', '[3, 4]', '', 0)",
                [],
            )
            .unwrap();
        let entries = db.list_schedule().unwrap();
        match &entries[0].kind {
            Kind::Exclusive {
                keys,
                users,
                groups,
            } => {
                assert_eq!(keys, &[3, 4]);
                assert!(users.is_empty() && groups.is_empty());
            }
            other => panic!("{other:?}"),
        }
        db.conn()
            .execute(
                "INSERT INTO schedule (kind, note, created_at) VALUES ('urlaub', '', 0)",
                [],
            )
            .unwrap();
        assert!(err_text(db.list_schedule()).contains("unbekannte Art urlaub"));
    }

    #[test]
    fn old_databases_are_migrated() {
        let dir = std::env::temp_dir().join(format!("omega-db-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("alt.db");
        // Stand vor Zeitplan mit Wiederholung, Gruppenkontingenten und gemeinsamen Pins
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE schedule (
                     id INTEGER PRIMARY KEY, kind TEXT NOT NULL, node TEXT, engine TEXT, model TEXT,
                     subjects TEXT, valid_from INTEGER, valid_until INTEGER, days TEXT,
                     time_start TEXT, time_end TEXT, note TEXT NOT NULL, created_at INTEGER NOT NULL
                 );
                 CREATE TABLE quotas (
                     id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, valid_from INTEGER,
                     valid_until INTEGER, days TEXT, time_start TEXT, time_end TEXT, models TEXT,
                     tokens_hour INTEGER, tokens_day INTEGER, tokens_week INTEGER,
                     tokens_month INTEGER, tokens_total INTEGER, requests_hour INTEGER,
                     requests_day INTEGER, requests_week INTEGER, requests_month INTEGER,
                     requests_total INTEGER, note TEXT NOT NULL, created_at INTEGER NOT NULL
                 );
                 CREATE TABLE usage_counters (
                     scope TEXT NOT NULL, scope_id INTEGER NOT NULL, period TEXT NOT NULL,
                     requests INTEGER NOT NULL DEFAULT 0, prompt_tokens INTEGER NOT NULL DEFAULT 0,
                     completion_tokens INTEGER NOT NULL DEFAULT 0,
                     PRIMARY KEY (scope, scope_id, period)
                 );
                 CREATE TABLE pins (
                     id INTEGER PRIMARY KEY, node TEXT, engine TEXT, model TEXT,
                     valid_from INTEGER, valid_until INTEGER, days TEXT, time_start TEXT,
                     time_end TEXT, note TEXT NOT NULL, created_at INTEGER NOT NULL
                 );
                 INSERT INTO quotas (name, requests_day, note, created_at)
                 VALUES ('Praktikum', 100, '', 1);
                 INSERT INTO usage_counters VALUES ('quota', 1, 'month:2026-11', 5, 100, 10);
                 INSERT INTO pins (node, engine, model, days, time_start, time_end, note, created_at)
                 VALUES ('spark1', 'ollama', 'qwen3:0.6b', 'mo-fr', '08:00', '18:00', 'Vorlesung', 1);",
            )
            .unwrap();
        let path = path.to_str().unwrap();
        let check = |db: &Db| {
            let entries = db.list_schedule().unwrap();
            assert_eq!(entries.len(), 1);
            let e = &entries[0];
            match &e.kind {
                Kind::Pin {
                    node,
                    engine,
                    model,
                } => {
                    assert_eq!(
                        (node.as_str(), engine.as_str(), model.as_str()),
                        ("spark1", "ollama", "qwen3:0.6b")
                    )
                }
                other => panic!("{other:?}"),
            }
            assert_eq!(e.note, "Vorlesung");
            assert_eq!(e.created_by, None);
            assert_eq!(e.time.weekly.as_ref().unwrap().every, 1);
            let q = db.quota(1).unwrap().unwrap();
            assert_eq!(q.name, "Praktikum");
            assert!(!q.shared && !q.uncensored && q.owner_id.is_none());
            let counters: Vec<(i64, i64, i64)> = db
                .conn()
                .prepare("SELECT user_id, requests, prompt_tokens FROM usage_counters")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(counters, [(0, 5, 100)], "Zähler bleiben, unter Benutzer 0");
            let pins: bool = db
                .conn()
                .query_row(
                    "SELECT count(*) > 0 FROM sqlite_master WHERE name = 'pins'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!pins, "Pins liegen jetzt im Zeitplan");
        };
        check(&Db::open(path).unwrap());
        // Ein zweiter Start ändert nichts mehr
        check(&Db::open(path).unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }
}
