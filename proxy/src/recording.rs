//! Aufzeichnung für Debugging.
//!
//! Anfragen und Antworten werden grundsätzlich nicht gespeichert. Als Ausnahme kann ein Benutzer
//! für einen eigenen Key einschalten, dass die nächsten N Anfragen samt Antworten aufgezeichnet
//! werden. Die Aufzeichnung endet, wenn N erreicht ist, der Benutzer sie stoppt oder die
//! Höchstdauer abläuft. Danach liegt sie eine Stunde zum Herunterladen bereit, nur für den
//! Inhaber des Keys, und wird zehn Minuten nach dem ersten vollständigen Download gelöscht (auf
//! der Kommandozeile sofort), sonst nach Ablauf.
//!
//! Jede Aufzeichnung hat einen eigenen Schlüssel. Er liegt mit dem Hauptschlüssel verschlüsselt
//! in der Datenbank; der Hauptschlüssel liegt in einer eigenen Datei. Beim Löschen wird der
//! Schlüssel der Aufzeichnung vernichtet, damit auch Reste in der Datenbankdatei unlesbar sind.

use std::{io::Write, path::Path};

use anyhow::{Context, Result, bail};
use chacha20poly1305::{
    Key, XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit},
};
use chrono::{DateTime, Local};
use rand::RngCore;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::{
    config::RecordingConfig,
    db::{Db, now},
};

const NONCE: usize = 24;
/// So lange bleibt eine Aufzeichnung nach dem ersten vollständigen Download im Browser abrufbar
pub const DOWNLOAD_GRACE_SECS: i64 = 600;

/// Einstellungen und Hauptschlüssel für Aufzeichnungen
pub struct Recorder {
    pub cfg: RecordingConfig,
    pub vault: Vault,
}

/// Hält den Hauptschlüssel
pub struct Vault {
    master: [u8; 32],
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    rand::rng().fill_bytes(&mut bytes);
    bytes
}

fn seal(key: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
    let nonce: [u8; NONCE] = random();
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key));
    let mut out = nonce.to_vec();
    out.extend(
        cipher
            .encrypt(XNonce::from_slice(&nonce), plaintext)
            .expect("Verschlüsseln schlägt nicht fehl"),
    );
    out
}

fn open(key: &[u8; 32], sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < NONCE {
        bail!(crate::l!(
            "verschlüsselte Daten zu kurz",
            "encrypted data too short"
        ));
    }
    let (nonce, ciphertext) = sealed.split_at(NONCE);
    XChaCha20Poly1305::new(Key::from_slice(key))
        .decrypt(XNonce::from_slice(nonce), ciphertext)
        .map_err(|_| {
            anyhow::anyhow!(crate::l!(
                "Entschlüsseln gescheitert: falscher Schlüssel oder veränderte Daten",
                "decryption failed: wrong key or modified data"
            ))
        })
}

/// Mit dieser Umgebungsvariable legt der Proxy einen neuen Hauptschlüssel an, obwohl die
/// Datenbank schon damit versiegelte Geheimnisse enthält. Siehe [`Vault::open`].
pub const NEW_KEY_ENV: &str = "OMEGA_NEW_RECORDING_KEY";

impl Vault {
    /// Hauptschlüssel für den Betrieb: wie [`Vault::load_or_create`], aber kein neuer, solange
    /// die Datenbank mit dem alten versiegelte Geheimnisse hat. Die Geheimnisse der
    /// Authenticator-Apps ließen sich sonst nicht mehr öffnen, und niemand käme mit der App
    /// hinein. Nach einem verlorenen Schlüssel startet man einmal mit `OMEGA_NEW_RECORDING_KEY=1`:
    /// Die Geheimnisse der Apps fallen weg, wer eine hatte, richtet sie neu ein; laufende
    /// Aufzeichnungen lassen sich nicht mehr lesen.
    pub fn open(db: &Db, path: &str) -> Result<Self> {
        if !Path::new(path).exists() && db.has_sealed_secrets()? {
            if std::env::var_os(NEW_KEY_ENV).is_none_or(|v| v != "1") {
                bail!(crate::l!(
                    "{path} fehlt, die Datenbank enthält aber damit verschlüsselte Geheimnisse (Authenticator-Apps, Aufzeichnungen). Den Schlüssel aus der Sicherung zurückspielen. Ist er verloren, einmal mit {NEW_KEY_ENV}=1 starten: alle richten ihre Authenticator-App neu ein, laufende Aufzeichnungen gehen verloren.",
                    "{path} is missing, but the database contains secrets encrypted with it (authenticator apps, recordings). Restore the key from the backup. If it is lost, start once with {NEW_KEY_ENV}=1: everyone sets up their authenticator app again, running recordings are lost."
                ));
            }
            let n = db.forget_sealed_secrets()?;
            tracing::warn!(
                "{}",
                crate::l!(
                    "Neuer Hauptschlüssel: {n} Authenticator-Apps müssen neu eingerichtet werden",
                    "new master key: {n} authenticator apps have to be set up again"
                )
            );
        }
        Self::load_or_create(path)
    }

    /// Liest den Hauptschlüssel oder legt ihn an (nur für den Besitzer lesbar).
    pub fn load_or_create(path: &str) -> Result<Self> {
        let path = Path::new(path);
        if path.exists() {
            let text = std::fs::read_to_string(path)
                .with_context(|| crate::l!("{} lesen", "reading {}", path.display()))?;
            let bytes = hex::decode(text.trim()).with_context(|| {
                crate::l!("Hauptschlüssel ist kein Hex", "master key is not hex")
            })?;
            let master = bytes.try_into().map_err(|_| {
                anyhow::anyhow!(crate::l!(
                    "Hauptschlüssel muss 32 Byte lang sein",
                    "master key must be 32 bytes long"
                ))
            })?;
            return Ok(Self { master });
        }
        let master: [u8; 32] = random();
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options
            .open(path)
            .with_context(|| crate::l!("{} anlegen", "create {}", path.display()))?;
        writeln!(file, "{}", hex::encode(master))?;
        tracing::info!(
            "{}",
            crate::l!(
                "Hauptschlüssel für Aufzeichnungen angelegt: {}",
                "master key for recordings created: {}",
                path.display()
            )
        );
        Ok(Self { master })
    }

    /// Kleines Geheimnis, etwa das der Authenticator-App, mit dem Hauptschlüssel verschlüsseln
    pub fn seal_secret(&self, secret: &[u8]) -> Vec<u8> {
        seal(&self.master, secret)
    }

    pub fn open_secret(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        open(&self.master, sealed)
    }

    fn new_data_key(&self) -> ([u8; 32], Vec<u8>) {
        let key: [u8; 32] = random();
        (key, seal(&self.master, &key))
    }

    fn data_key(&self, wrapped: &[u8]) -> Result<[u8; 32]> {
        let key = open(&self.master, wrapped)?;
        key.try_into().map_err(|_| {
            anyhow::anyhow!(crate::l!(
                "Schlüssel der Aufzeichnung beschädigt",
                "key of the recording damaged"
            ))
        })
    }
}

/// Bytes bis zur Grenze; ob abgeschnitten wurde
fn bounded(bytes: &[u8], limit: usize) -> (&[u8], bool) {
    if bytes.len() > limit {
        (&bytes[..limit], true)
    } else {
        (bytes, false)
    }
}

fn as_json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(bytes).into_owned()))
}

/// Setzt eine gestreamte Antwort zusammen. Eine nicht gestreamte Antwort ist ein einziges JSON.
/// Bei Streaming (NDJSON von Ollama, Server-Sent Events im OpenAI-Format und von llama-server)
/// werden die Textteile aneinandergehängt; der letzte Chunk enthält Abschluss und Token-Zahlen.
pub fn assemble(raw: &[u8]) -> Value {
    if let Ok(v) = serde_json::from_slice::<Value>(raw) {
        return v;
    }
    let (mut content, mut thinking, mut chunks, mut last) =
        (String::new(), String::new(), 0, Value::Null);
    for line in raw.split(|&b| b == b'\n') {
        let line = line.trim_ascii();
        let line = line
            .strip_prefix(b"data:")
            .map(<[u8]>::trim_ascii)
            .unwrap_or(line);
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        chunks += 1;
        let text = |p: &str| v.pointer(p).and_then(Value::as_str);
        let piece = text("/message/content") // Ollama /api/chat
            .or(text("/response")) // Ollama /api/generate
            .or(text("/choices/0/delta/content")) // OpenAI Chat
            .or(text("/choices/0/text")) // OpenAI Completions
            .or(text("/content")); // llama-server /completion
        content.push_str(piece.unwrap_or_default());
        let think = text("/message/thinking")
            .or(text("/thinking"))
            .or(text("/choices/0/delta/reasoning_content"));
        thinking.push_str(think.unwrap_or_default());
        last = v;
    }
    let mut out = json!({ "stream": true, "chunks": chunks, "content": content, "last": last });
    if !thinking.is_empty() {
        out["thinking"] = Value::String(thinking);
    }
    out
}

/// Eine laufende Anfrage, die aufgezeichnet wird
pub struct Capture {
    pub recording_id: i64,
    pub seq: i64,
    pub at: DateTime<Local>,
    pub endpoint: String,
    pub model: Option<String>,
    pub request: Vec<u8>,
    pub response: Vec<u8>,
    pub limit: usize,
}

impl Capture {
    /// Antwort mitschneiden, höchstens bis zur Grenze
    pub fn push(&mut self, chunk: &[u8]) {
        let room = (self.limit + 1).saturating_sub(self.response.len());
        self.response
            .extend_from_slice(&chunk[..chunk.len().min(room)]);
    }

    /// Der Eintrag als eine Zeile JSONL
    pub fn entry(&self, status: u16, aborted: bool) -> Value {
        let (request, request_cut) = bounded(&self.request, self.limit);
        let (response, response_cut) = bounded(&self.response, self.limit);
        json!({
            "time": self.at.to_rfc3339(),
            "model": self.model,
            "endpoint": self.endpoint,
            "status": status,
            "aborted": aborted,
            "truncated": request_cut || response_cut,
            "request": as_json(request),
            "response": if response_cut { Value::String(String::from_utf8_lossy(response).into_owned()) } else { assemble(response) },
        })
    }
}

/// Eine Mail im Postausgang
pub struct Mail {
    pub ts: i64,
    pub to: Option<String>,
    pub subject: String,
    /// Bei Mails mit Anmeldelink leer
    pub body: String,
    pub attempts: i64,
    /// Letzter Fehler beim Versand
    pub error: Option<String>,
}

/// Eine Aufzeichnung, wie sie Benutzer sehen
#[derive(serde::Serialize)]
pub struct Recording {
    pub id: i64,
    pub key_id: i64,
    pub user_id: i64,
    pub count: i64,
    pub written: i64,
    pub expires_at: i64,
    pub ended_at: Option<i64>,
    pub end_reason: Option<String>,
    pub ready_until: Option<i64>,
    pub deleted_at: Option<i64>,
}

impl Recording {
    /// Abschnitt als Code für die Oberfläche: recording, ready, deleted, expired
    pub fn phase(&self, now: i64) -> &'static str {
        match (self.ended_at, self.ready_until, self.deleted_at) {
            (None, _, _) => "recording",
            (Some(_), _, Some(_)) => "deleted",
            (Some(_), Some(until), None) if until > now => "ready",
            _ => "expired",
        }
    }

    /// Stand zum Lesen, in der aktuellen Sprache
    pub fn state(&self, now: i64) -> String {
        let lang = crate::i18n::Lang::current();
        match self.phase(now) {
            "recording" => crate::tr!(
                "rec.state.recording",
                left = self.count - self.written,
                count = self.count,
                until = lang.datetime(self.expires_at)
            ),
            "deleted" => crate::tr!("rec.state.deleted"),
            "ready" => crate::tr!(
                "rec.state.ready",
                until = lang.datetime(self.ready_until.unwrap_or_default())
            ),
            _ => crate::tr!("rec.state.expired"),
        }
    }
}

/// Grund für das Ende einer Aufzeichnung zum Lesen. Gespeichert ist er auf Deutsch, so wie ihn
/// der Proxy seit jeher schreibt; bekannte Gründe kommen in der aktuellen Sprache.
pub fn end_reason(stored: &str) -> String {
    let key = match stored {
        "alle Anfragen aufgezeichnet" => "rec.reason.complete",
        "Höchstdauer erreicht" => "rec.reason.max_duration",
        "Bereitstellung abgelaufen" => "rec.reason.expired",
        "heruntergeladen" => "rec.reason.downloaded",
        "vom Benutzer beendet" => "rec.reason.stopped",
        other => return other.to_string(),
    };
    crate::tr!(key)
}

const COLUMNS: &str = "id, key_id, user_id, count, written, expires_at, ended_at, end_reason, ready_until, deleted_at";

/// Die laufende Aufzeichnung eines Keys; nimmt die Verbindung, damit Prüfung und Einfügen
/// atomar sind (alle Schreibungen laufen über denselben Connection-Mutex)
fn active_on(conn: &rusqlite::Connection, key_id: i64) -> Result<Option<Recording>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM recordings WHERE key_id = ?1 AND ended_at IS NULL"),
            params![key_id],
            row,
        )
        .optional()?)
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Recording> {
    Ok(Recording {
        id: r.get(0)?,
        key_id: r.get(1)?,
        user_id: r.get(2)?,
        count: r.get(3)?,
        written: r.get(4)?,
        expires_at: r.get(5)?,
        ended_at: r.get(6)?,
        end_reason: r.get(7)?,
        ready_until: r.get(8)?,
        deleted_at: r.get(9)?,
    })
}

impl Db {
    /// Startet eine Aufzeichnung für einen Key. Je Key läuft höchstens eine.
    pub fn start_recording(
        &self,
        actor: &str,
        key_id: i64,
        user_id: i64,
        count: u32,
        cfg: &RecordingConfig,
        vault: &Vault,
    ) -> Result<i64> {
        if count == 0 || count > cfg.max_count {
            bail!("{}", crate::tr!("err.rec_count", max = cfg.max_count));
        }
        let (_, wrapped) = vault.new_data_key();
        let t = now();
        // Prüfung und Einfügen in derselben conn()-Acquisition: sonst legen zwei gleichzeitige
        // Starts für denselben Key zwei laufende Aufzeichnungen an (kein Unique-Index)
        let conn = self.conn();
        if active_on(&conn, key_id)?.is_some() {
            bail!("{}", crate::tr!("err.rec_running", id = key_id));
        }
        conn.execute(
            "INSERT INTO recordings (key_id, user_id, count, reserved, written, started_at, expires_at, wrapped_key)
             VALUES (?1, ?2, ?3, 0, 0, ?4, ?5, ?6)",
            params![key_id, user_id, count, t, t + cfg.max_duration_secs as i64, wrapped],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        let key = self.key(key_id)?.map(|k| k.name).unwrap_or_default();
        self.audit(
            actor,
            "recording.start",
            &crate::l!(
                "Aufzeichnung #{id} für Key »{key}«: die nächsten {count} Anfragen",
                "recording #{id} for key \"{key}\": the next {count} requests"
            ),
        )?;
        Ok(id)
    }

    pub fn active_recording(&self, key_id: i64) -> Result<Option<Recording>> {
        active_on(&self.conn(), key_id)
    }

    pub fn recording(&self, id: i64) -> Result<Option<Recording>> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {COLUMNS} FROM recordings WHERE id = ?1"),
                params![id],
                row,
            )
            .optional()?)
    }

    pub fn recordings_of(&self, user_id: i64) -> Result<Vec<Recording>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM recordings WHERE user_id = ?1 ORDER BY id"
        ))?;
        let list = stmt
            .query_map(params![user_id], row)?
            .collect::<Result<_, _>>()?;
        Ok(list)
    }

    /// Reserviert den nächsten Platz einer laufenden Aufzeichnung des Keys, damit gleichzeitige
    /// Anfragen nicht mehr als N Einträge erzeugen. Liefert Aufzeichnung und Laufnummer.
    pub fn reserve_recording(&self, key_id: i64) -> Result<Option<(i64, i64)>> {
        Ok(self
            .conn()
            .query_row(
                "UPDATE recordings SET reserved = reserved + 1
                 WHERE key_id = ?1 AND ended_at IS NULL AND reserved < count AND expires_at > ?2
                 RETURNING id, reserved",
                params![key_id, now()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Schreibt einen Eintrag verschlüsselt. Ist die Aufzeichnung inzwischen beendet, wird er
    /// verworfen. Mit dem letzten Eintrag endet die Aufzeichnung.
    pub fn write_recording_entry(
        &self,
        capture: &Capture,
        entry: &Value,
        cfg: &RecordingConfig,
        vault: &Vault,
    ) -> Result<()> {
        let complete = {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            let wrapped: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT wrapped_key FROM recordings WHERE id = ?1 AND ended_at IS NULL",
                    params![capture.recording_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(wrapped) = wrapped else {
                return Ok(());
            };
            let sealed = seal(&vault.data_key(&wrapped)?, entry.to_string().as_bytes());
            tx.execute(
                "INSERT INTO recording_entries (recording_id, seq, ts, data) VALUES (?1, ?2, ?3, ?4)",
                params![capture.recording_id, capture.seq, capture.at.timestamp(), sealed],
            )?;
            let complete: bool = tx.query_row(
                "UPDATE recordings SET written = written + 1 WHERE id = ?1 RETURNING written >= count",
                params![capture.recording_id],
                |r| r.get(0),
            )?;
            tx.commit()?;
            complete
        };
        if complete {
            self.end_recording(
                "system",
                capture.recording_id,
                "alle Anfragen aufgezeichnet",
                cfg,
            )?;
        }
        Ok(())
    }

    /// Zählt einen Eintrag, der sich nicht speichern ließ, als geschrieben: sein Platz war
    /// reserviert, und ohne ihn endete die Aufzeichnung nie über „alle aufgezeichnet“.
    pub fn skip_recording_entry(&self, capture: &Capture, cfg: &RecordingConfig) -> Result<()> {
        let complete: Option<bool> = self
            .conn()
            .query_row(
                "UPDATE recordings SET written = written + 1 WHERE id = ?1 AND ended_at IS NULL
                 RETURNING written >= count",
                params![capture.recording_id],
                |r| r.get(0),
            )
            .optional()?;
        if complete == Some(true) {
            self.end_recording(
                "system",
                capture.recording_id,
                "alle Anfragen aufgezeichnet",
                cfg,
            )?;
        }
        Ok(())
    }

    /// Beendet eine Aufzeichnung, stellt sie bereit und benachrichtigt den Inhaber.
    pub fn end_recording(
        &self,
        actor: &str,
        id: i64,
        reason: &str,
        cfg: &RecordingConfig,
    ) -> Result<()> {
        let t = now();
        let ready_until = t + cfg.ready_secs as i64;
        let changed = self.conn().execute(
            "UPDATE recordings SET ended_at = ?1, end_reason = ?2, ready_until = ?3 WHERE id = ?4 AND ended_at IS NULL",
            params![t, reason, ready_until, id],
        )?;
        if changed == 0 {
            return Ok(());
        }
        let rec = self
            .recording(id)?
            .with_context(|| crate::l!("Aufzeichnung verschwunden", "recording disappeared"))?;
        self.audit(
            actor,
            "recording.end",
            &crate::l!(
                "Aufzeichnung #{id} beendet ({}), {} Einträge",
                "recording #{id} ended ({}), {} entries",
                end_reason(reason),
                rec.written
            ),
        )?;
        // Die Benachrichtigung enthält keine Inhalte, nur den Hinweis und den Link.
        let key = self.key(rec.key_id)?.map(|k| k.name).unwrap_or_default();
        let user = self.user(rec.user_id)?;
        let to = user.as_ref().and_then(|u| u.email.clone());
        let lang = self.language(rec.user_id)?;
        lang.with(|| {
            self.notify(
                to.as_deref(),
                lang,
                crate::mail::Template::RecordingReady,
                &[
                    ("key", &key),
                    ("reason", &end_reason(reason)),
                    ("count", &rec.written.to_string()),
                    ("until", &lang.datetime(ready_until)),
                    // Die Seite der Keys mit den Aufzeichnungen; ohne Sitzung führt die
                    // Oberfläche über die Anmeldung dorthin
                    ("link", &format!("{}#/keys", self.templates().url())),
                ],
                None,
            )
        })?;
        self.audit(
            "system",
            "recording.ready",
            &crate::l!(
                "Aufzeichnung #{id} bereit bis {}, Benachrichtigung an {}",
                "recording #{id} available until {}, notification to {}",
                crate::i18n::Lang::install().datetime(ready_until),
                to.clone()
                    .unwrap_or_else(|| crate::l!("(keine Adresse)", "(no address)"))
            ),
        )
    }

    /// Entschlüsselt die Einträge für den Download, als Zeilen JSONL.
    pub fn recording_lines(&self, id: i64, vault: &Vault) -> Result<Vec<String>> {
        let conn = self.conn();
        let wrapped: Option<Vec<u8>> = conn.query_row(
            "SELECT wrapped_key FROM recordings WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )?;
        let key = vault
            .data_key(&wrapped.with_context(|| {
                crate::l!("Aufzeichnung ist gelöscht", "recording is deleted")
            })?)?;
        let mut stmt = conn
            .prepare("SELECT data FROM recording_entries WHERE recording_id = ?1 ORDER BY seq")?;
        let sealed: Vec<Vec<u8>> = stmt
            .query_map(params![id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        sealed
            .iter()
            .map(|s| Ok(String::from_utf8(open(&key, s)?)?))
            .collect()
    }

    /// Löscht Einträge und Schlüssel einer Aufzeichnung.
    pub fn delete_recording(&self, actor: &str, id: i64, reason: &str) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM recording_entries WHERE recording_id = ?1",
            params![id],
        )?;
        conn.execute(
            "UPDATE recordings SET wrapped_key = NULL, deleted_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
            params![now(), id],
        )?;
        drop(conn);
        self.audit(
            actor,
            "recording.delete",
            &crate::l!(
                "Aufzeichnung #{id} gelöscht ({})",
                "recording #{id} deleted ({})",
                end_reason(reason)
            ),
        )
    }

    /// Vermerkt den vollständigen Download. Mit `grace` bleibt die Aufzeichnung danach noch
    /// [`DOWNLOAD_GRACE_SECS`] abrufbar: Dass der Server alles abgeschickt hat, heißt nicht, dass
    /// es angekommen ist. Ohne (Kommandozeile, die Datei ist geschrieben) wird sofort gelöscht.
    pub fn recording_downloaded(&self, actor: &str, id: i64, grace: bool) -> Result<()> {
        self.conn().execute(
            "UPDATE recordings SET downloaded_at = coalesce(downloaded_at, ?1) WHERE id = ?2",
            params![now(), id],
        )?;
        self.audit(
            actor,
            "recording.download",
            &crate::l!(
                "Aufzeichnung #{id} heruntergeladen",
                "recording #{id} downloaded"
            ),
        )?;
        if grace {
            return Ok(());
        }
        self.delete_recording(actor, id, "heruntergeladen")
    }

    /// Beendet Aufzeichnungen nach ihrer Höchstdauer und löscht abgelaufene Bereitstellungen.
    pub fn sweep_recordings(&self, cfg: &RecordingConfig) -> Result<()> {
        let t = now();
        let (expired, stale): (Vec<i64>, Vec<i64>) = {
            let conn = self.conn();
            let ids = |sql: &str| -> Result<Vec<i64>> {
                let mut stmt = conn.prepare(sql)?;
                Ok(stmt
                    .query_map(params![t], |r| r.get(0))?
                    .collect::<Result<_, _>>()?)
            };
            (
                ids("SELECT id FROM recordings WHERE ended_at IS NULL AND expires_at <= ?1")?,
                ids("SELECT id FROM recordings WHERE deleted_at IS NULL AND ready_until <= ?1")?,
            )
        };
        let downloaded: Vec<i64> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT id FROM recordings WHERE deleted_at IS NULL AND downloaded_at <= ?1",
            )?;
            stmt.query_map(params![t - DOWNLOAD_GRACE_SECS], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        for id in expired {
            self.end_recording("system", id, "Höchstdauer erreicht", cfg)?;
        }
        for &id in &stale {
            self.delete_recording("system", id, "Bereitstellung abgelaufen")?;
        }
        for id in downloaded {
            if !stale.contains(&id) {
                self.delete_recording("system", id, "heruntergeladen")?;
            }
        }
        Ok(())
    }

    /// Noch nicht versandte Mails, auch solche, deren Versand aufgegeben wurde. Mails mit
    /// Anmeldelink erscheinen ohne Text: Wer den Postausgang sieht, soll sich damit nicht
    /// als jemand anderes anmelden können.
    pub fn outbox(&self) -> Result<Vec<Mail>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT ts, to_addr, subject, CASE WHEN valid_until IS NULL THEN body ELSE '' END,
                    attempts, error
             FROM outbox WHERE sent_at IS NULL ORDER BY id",
        )?;
        let list = stmt
            .query_map([], |r| {
                Ok(Mail {
                    ts: r.get(0)?,
                    to: r.get(1)?,
                    subject: r.get(2)?,
                    body: r.get(3)?,
                    attempts: r.get(4)?,
                    error: r.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_new_master_key_over_sealed_secrets() {
        let dir = std::env::temp_dir().join(format!("omega-vault-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("master.key");
        let _ = std::fs::remove_file(&path);
        let path = path.to_str().unwrap();
        let db = Db::open(":memory:").unwrap();
        // Leere Datenbank: der Schlüssel entsteht
        Vault::open(&db, path).unwrap();
        let uid = db
            .create_user("system", "nutzer", None, crate::accounts::Role::User)
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO totp (user_id, secret, confirmed, last_step, created_at) VALUES (?1, x'00', 1, 0, 0)",
                params![uid],
            )
            .unwrap();
        // Vorhandener Schlüssel: geht
        Vault::open(&db, path).unwrap();
        // Verloren: kein stiller neuer Schlüssel
        std::fs::remove_file(path).unwrap();
        assert!(Vault::open(&db, path).is_err());
        assert!(!Path::new(path).exists());
        // Bewusst neu: die Geheimnisse der Apps fallen weg
        assert_eq!(db.forget_sealed_secrets().unwrap(), 1);
        Vault::open(&db, path).unwrap();
        assert!(Path::new(path).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_one_running_recording_per_key() {
        // Prüfung und Einfügen teilen sich dieselbe Verbindungs-Absicherung; der Test sichert
        // ab, dass ein zweiter Start für denselben Key scheitert
        let dir = std::env::temp_dir().join(format!("omega-rec-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(":memory:").unwrap();
        let vault = Vault::load_or_create(dir.join("master.key").to_str().unwrap()).unwrap();
        let cfg = RecordingConfig {
            max_count: 10,
            ..Default::default()
        };
        let uid = db
            .create_user("system", "nutzer", None, crate::accounts::Role::User)
            .unwrap();
        let (key, _) = db
            .create_key("system", "k", false, None, Some(uid))
            .unwrap();
        db.start_recording("system", key, uid, 2, &cfg, &vault)
            .unwrap();
        assert!(
            db.start_recording("system", key, uid, 2, &cfg, &vault)
                .is_err(),
            "zweite laufende Aufzeichnung desselben Keys"
        );
        // Ein anderer Key darf parallel laufen
        let (key2, _) = db
            .create_key("system", "k2", false, None, Some(uid))
            .unwrap();
        db.start_recording("system", key2, uid, 2, &cfg, &vault)
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn browser_download_is_deleted_after_the_grace_period() {
        let dir = std::env::temp_dir().join(format!("omega-grace-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(":memory:").unwrap();
        let vault = Vault::load_or_create(dir.join("master.key").to_str().unwrap()).unwrap();
        let cfg = RecordingConfig::default();
        let uid = db
            .create_user("system", "nutzer", None, crate::accounts::Role::User)
            .unwrap();
        let (key, _) = db
            .create_key("system", "k", false, None, Some(uid))
            .unwrap();
        let id = db
            .start_recording("system", key, uid, 1, &cfg, &vault)
            .unwrap();
        db.end_recording("system", id, "test", &cfg).unwrap();
        db.recording_downloaded("nutzer", id, true).unwrap();
        db.sweep_recordings(&cfg).unwrap();
        assert!(
            db.recording(id).unwrap().unwrap().deleted_at.is_none(),
            "noch abrufbar"
        );
        db.conn()
            .execute(
                "UPDATE recordings SET downloaded_at = downloaded_at - ?1",
                params![DOWNLOAD_GRACE_SECS + 1],
            )
            .unwrap();
        db.sweep_recordings(&cfg).unwrap();
        assert!(
            db.recording(id).unwrap().unwrap().deleted_at.is_some(),
            "nach der Frist gelöscht"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sealing() {
        let key: [u8; 32] = random();
        let sealed = seal(&key, b"geheim");
        assert!(!sealed.windows(6).any(|w| w == b"geheim"));
        assert_eq!(open(&key, &sealed).unwrap(), b"geheim");
        assert!(open(&random(), &sealed).is_err(), "anderer Schlüssel");
        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(open(&key, &tampered).is_err(), "veränderte Daten");
    }

    #[test]
    fn assembling_streams() {
        let ollama = b"{\"message\":{\"role\":\"assistant\",\"content\":\"Hal\"},\"done\":false}\n\
                       {\"message\":{\"role\":\"assistant\",\"content\":\"lo\"},\"done\":false}\n\
                       {\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"eval_count\":2}\n";
        let v = assemble(ollama);
        assert_eq!(v["content"], "Hallo");
        assert_eq!(v["chunks"], 3);
        assert_eq!(v["last"]["eval_count"], 2);

        let openai = b"data: {\"choices\":[{\"delta\":{\"content\":\"Hal\"}}]}\n\n\
                       data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n\
                       data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5}}\n\ndata: [DONE]\n\n";
        let v = assemble(openai);
        assert_eq!(v["content"], "Hallo");
        assert_eq!(v["last"]["usage"]["prompt_tokens"], 5);

        let llama = b"data: {\"content\":\"Hal\",\"stop\":false}\n\ndata: {\"content\":\"lo\",\"stop\":true}\n\n";
        assert_eq!(assemble(llama)["content"], "Hallo");

        let whole = b"{\"response\":\"Hallo\",\"done\":true}";
        assert_eq!(
            assemble(whole)["response"],
            "Hallo",
            "nicht gestreamt: unverändert"
        );
    }

    #[test]
    fn entries_are_bounded() {
        let mut c = Capture {
            recording_id: 1,
            seq: 1,
            at: Local::now(),
            endpoint: "ollama /api/generate".into(),
            model: Some("m".into()),
            request: br#"{"prompt":"kurz"}"#.to_vec(),
            response: Vec::new(),
            limit: 10,
        };
        c.push(b"0123456789abcdef");
        let e = c.entry(200, false);
        assert_eq!(e["truncated"], true);
        assert_eq!(e["response"], "0123456789");
        assert_eq!(
            e["request"],
            "{\"prompt\":\"kurz\"}".chars().take(10).collect::<String>()
        );
    }

    /// Datenbank mit Benutzer, Key und Tresor in einem eigenen Verzeichnis
    fn setup() -> (Db, Vault, i64, i64, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("omega-rec-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(":memory:").unwrap();
        let vault = Vault::load_or_create(dir.join("master.key").to_str().unwrap()).unwrap();
        let uid = db
            .create_user("system", "nutzer", None, crate::accounts::Role::User)
            .unwrap();
        let (key, _) = db
            .create_key("system", "k", false, None, Some(uid))
            .unwrap();
        (db, vault, uid, key, dir)
    }

    fn capture(recording_id: i64, seq: i64) -> Capture {
        Capture {
            recording_id,
            seq,
            at: Local::now(),
            endpoint: "ollama /api/chat".into(),
            model: Some("m".into()),
            request: b"{}".to_vec(),
            response: b"{}".to_vec(),
            limit: 1000,
        }
    }

    #[test]
    fn broken_master_keys_are_refused() {
        let dir = std::env::temp_dir().join(format!("omega-vault-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("master.key");
        std::fs::write(&path, "kein hex\n").unwrap();
        let err = Vault::load_or_create(path.to_str().unwrap()).err().unwrap();
        assert!(format!("{err:#}").contains("kein Hex"), "{err:#}");
        std::fs::write(&path, format!("{}\n", hex::encode([7u8; 16]))).unwrap();
        let err = Vault::load_or_create(path.to_str().unwrap()).err().unwrap();
        assert!(format!("{err:#}").contains("32 Byte"), "{err:#}");
        // Ein gültiger Schlüssel wird gelesen, nicht ersetzt
        std::fs::write(&path, format!("{}\n", hex::encode([7u8; 32]))).unwrap();
        let vault = Vault::load_or_create(path.to_str().unwrap()).unwrap();
        assert_eq!(vault.master, [7u8; 32]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_or_damaged_secrets_do_not_open() {
        let vault = Vault { master: random() };
        assert!(vault.open_secret(&[0u8; NONCE - 1]).is_err(), "zu kurz");
        let sealed = vault.seal_secret(b"geheim");
        assert_eq!(vault.open_secret(&sealed).unwrap(), b"geheim");
        // Ein Schlüssel der Aufzeichnung, der nicht 32 Byte lang ist
        let err = vault.data_key(&vault.seal_secret(b"kurz")).unwrap_err();
        assert!(err.to_string().contains("beschädigt"), "{err}");
    }

    #[test]
    fn thinking_is_assembled_separately() {
        let ollama = b"{\"message\":{\"thinking\":\"Hm\",\"content\":\"\"},\"done\":false}\n\
                       {\"message\":{\"thinking\":\"m.\",\"content\":\"Ja\"},\"done\":true}\n";
        let v = assemble(ollama);
        assert_eq!(
            (v["thinking"].as_str(), v["content"].as_str()),
            (Some("Hmm."), Some("Ja"))
        );
        let openai = b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Also\"}}]}\n\n";
        assert_eq!(assemble(openai)["thinking"], "Also");
        // Ohne Denken kein leeres Feld
        let plain = b"{\"response\":\"a\",\"done\":false}\n{\"response\":\"b\",\"done\":true}\n";
        assert!(assemble(plain).get("thinking").is_none());
    }

    #[test]
    fn phases_of_a_recording() {
        let rec = |ended_at, ready_until, deleted_at| Recording {
            id: 1,
            key_id: 1,
            user_id: 1,
            count: 3,
            written: 1,
            expires_at: 100,
            ended_at,
            end_reason: None,
            ready_until,
            deleted_at,
        };
        assert_eq!(rec(None, None, None).phase(50), "recording");
        assert_eq!(rec(Some(60), Some(200), None).phase(100), "ready");
        assert_eq!(rec(Some(60), Some(200), Some(90)).phase(100), "deleted");
        // Bereitstellung vorbei, aber noch nicht weggeräumt
        let expired = rec(Some(60), Some(80), None);
        assert_eq!(expired.phase(100), "expired");
        assert_eq!(expired.state(100), "abgelaufen");
        assert_eq!(rec(Some(60), None, Some(90)).state(100), "gelöscht");
    }

    #[test]
    fn entries_after_the_end_are_discarded() {
        let (db, vault, uid, key, dir) = setup();
        let cfg = RecordingConfig::default();
        let id = db
            .start_recording("system", key, uid, 2, &cfg, &vault)
            .unwrap();
        let (rec, seq) = db.reserve_recording(key).unwrap().unwrap();
        assert_eq!((rec, seq), (id, 1));
        db.end_recording("nutzer", id, "vom Benutzer beendet", &cfg)
            .unwrap();
        let ends = |db: &Db| {
            db.audit_log(100)
                .unwrap()
                .iter()
                .filter(|e| e.2 == "recording.end")
                .count()
        };
        // Ein zweites Ende ändert nichts mehr
        db.end_recording("system", id, "Höchstdauer erreicht", &cfg)
            .unwrap();
        assert_eq!(ends(&db), 1);
        let r = db.recording(id).unwrap().unwrap();
        assert_eq!(r.end_reason.as_deref(), Some("vom Benutzer beendet"));
        // Die Antwort kommt erst nach dem Ende: verworfen, ohne Fehler
        let c = capture(id, seq);
        db.write_recording_entry(&c, &c.entry(200, false), &cfg, &vault)
            .unwrap();
        assert!(db.recording_lines(id, &vault).unwrap().is_empty());
        assert_eq!(db.recording(id).unwrap().unwrap().written, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn skipped_entries_count_towards_the_end() {
        let (db, vault, uid, key, dir) = setup();
        let cfg = RecordingConfig::default();
        let id = db
            .start_recording("system", key, uid, 2, &cfg, &vault)
            .unwrap();
        let (_, first) = db.reserve_recording(key).unwrap().unwrap();
        let (_, second) = db.reserve_recording(key).unwrap().unwrap();
        assert!(
            db.reserve_recording(key).unwrap().is_none(),
            "alle Plätze vergeben"
        );
        let c = capture(id, first);
        db.write_recording_entry(&c, &c.entry(200, false), &cfg, &vault)
            .unwrap();
        // Der zweite Eintrag ließ sich nicht speichern; die Aufzeichnung endet trotzdem
        db.skip_recording_entry(&capture(id, second), &cfg).unwrap();
        let r = db.recording(id).unwrap().unwrap();
        assert_eq!(r.written, 2);
        assert_eq!(r.end_reason.as_deref(), Some("alle Anfragen aufgezeichnet"));
        assert_eq!(db.recording_lines(id, &vault).unwrap().len(), 1);
        // Nach dem Ende zählt ein übersprungener Eintrag nicht mehr
        db.skip_recording_entry(&capture(id, 3), &cfg).unwrap();
        assert_eq!(db.recording(id).unwrap().unwrap().written, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleted_or_unknown_recordings_cannot_be_read() {
        let (db, vault, uid, key, dir) = setup();
        let cfg = RecordingConfig::default();
        assert!(db.recording_lines(99, &vault).is_err(), "gibt es nicht");
        let id = db
            .start_recording("system", key, uid, 1, &cfg, &vault)
            .unwrap();
        db.end_recording("system", id, "test", &cfg).unwrap();
        db.delete_recording("nutzer", id, "heruntergeladen")
            .unwrap();
        let err = db.recording_lines(id, &vault).unwrap_err();
        assert!(format!("{err:#}").contains("gelöscht"), "{err:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_download_is_deleted_once() {
        let (db, vault, uid, key, dir) = setup();
        let cfg = RecordingConfig::default();
        let id = db
            .start_recording("system", key, uid, 1, &cfg, &vault)
            .unwrap();
        db.end_recording("system", id, "test", &cfg).unwrap();
        db.recording_downloaded("nutzer", id, true).unwrap();
        // Heruntergeladen vor der Frist und Bereitstellung abgelaufen
        db.conn()
            .execute(
                "UPDATE recordings SET downloaded_at = downloaded_at - ?1, ready_until = 0",
                params![DOWNLOAD_GRACE_SECS + 1],
            )
            .unwrap();
        db.sweep_recordings(&cfg).unwrap();
        let deletes: Vec<String> = db
            .audit_log(100)
            .unwrap()
            .into_iter()
            .filter(|e| e.2 == "recording.delete")
            .map(|e| e.3)
            .collect();
        assert_eq!(deletes.len(), 1, "{deletes:?}");
        assert!(
            deletes[0].contains("Bereitstellung abgelaufen"),
            "{deletes:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
