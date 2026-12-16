//! Anmeldung mit Authenticator-App (TOTP) und Passkeys (WebAuthn). Wer sich über das LDAP
//! registriert hat, richtet unter „Konto & Sicherheit“ eines davon ein und meldet sich danach mit
//! Benutzername und Code oder mit einem Passkey an. Mit eingerichtetem Mailversand geht es auch
//! über einen Link, den der Proxy an die Adresse des Kontos schickt (Magic Link).

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use rand::RngCore;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use totp_rs::{Algorithm, Secret, TOTP};
use webauthn_rs::prelude::{
    CreationChallengeResponse, Passkey, PasskeyAuthentication, PasskeyRegistration,
    PublicKeyCredential, RegisterPublicKeyCredential, RequestChallengeResponse, Url, Uuid,
    Webauthn, WebauthnBuilder,
};

use crate::{
    accounts::User,
    config::UiConfig,
    db::{Db, now},
    recording::Vault,
};

/// So lange gilt ein begonnenes Einrichten oder Anmelden mit Passkey
const PENDING: Duration = Duration::from_secs(300);
/// Fehlversuche, bis für eine Weile Schluss ist
const MAX_FAILURES: u32 = 5;
/// Von einer Clientadresse werden deutlich mehr verziehen: Hinter der Adresse einer Firma
/// oder Hochschule (NAT) sitzen viele Menschen; eine gesperrte Adresse darf nicht ganze Netze aussperren
const IP_MAX_FAILURES: u32 = 25;
const FAILURE_WINDOW: Duration = Duration::from_secs(15 * 60);
/// Pause nach dem Überschreiten, verdoppelt sich mit jedem weiteren Fehlversuch
const BLOCK_BASE: Duration = Duration::from_secs(60);
const BLOCK_MAX: Duration = Duration::from_secs(6 * 3600);
/// Für Adressen kürzer gedeckelt, weil die Sperre Unbeteiligte hinter derselben Adresse trifft
const IP_BLOCK_MAX: Duration = Duration::from_secs(3600);
/// Anmeldelinks, die eine Clientadresse im Fenster anfordern darf. Großzügig, weil eine Vorlesung
/// hinter einer Adresse sitzen kann; es geht nur darum, dass niemand das Mailgateway mit Links an
/// viele Konten beschäftigt.
const IP_MAX_MAGIC_LINKS: u32 = 60;
/// Länge eines Zeitschritts der Authenticator-App
const TOTP_STEP: u64 = 30;
/// Anzahl der Wiederherstellungscodes
pub const RECOVERY_CODES: usize = 10;
/// So lange gilt ein Anmeldelink per Mail
pub const MAGIC_LINK_SECS: i64 = 15 * 60;
/// Frühestens nach dieser Zeit gibt es für dasselbe Konto einen neuen Link, damit niemand
/// fremde Postfächer mit Anmeldelinks füllt
const MAGIC_LINK_PAUSE: i64 = 60;
/// Zeichen der Wiederherstellungscodes, ohne leicht verwechselbare wie 0/O und 1/I
const RECOVERY_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

fn random_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Begonnene Vorgänge mit Ablaufzeit, nur im Speicher
struct Pending<T> {
    items: Mutex<HashMap<String, (Instant, T)>>,
}

impl<T> Pending<T> {
    fn new() -> Self {
        Self {
            items: Mutex::new(HashMap::new()),
        }
    }

    fn put(&self, value: T) -> String {
        const MAX_PENDING_ITEMS: usize = 2000;
        let id = random_id();
        let mut items = self.items.lock().unwrap();
        items.retain(|_, (at, _)| at.elapsed() < PENDING);
        // Die Map hängt nur im Speicher und wächst durch unbeaufsichtigte Anmeldungswünsche;
        // ohne Deckel könnte ein Angreifer sie mit Challenges füllen. Bei Überzahl weicht der
        // älteste Eintrag — dessen Anmeldung ist damit nur neu zu beginnen.
        while items.len() >= MAX_PENDING_ITEMS {
            match items
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(id, _)| id.clone())
            {
                Some(oldest) => items.remove(&oldest),
                None => break,
            };
        }
        items.insert(id.clone(), (Instant::now(), value));
        id
    }

    fn take(&self, id: &str) -> Option<T> {
        let (at, value) = self.items.lock().unwrap().remove(id)?;
        (at.elapsed() < PENDING).then_some(value)
    }
}

/// Zählt gescheiterte Anmeldungen, je Konto und je Clientadresse, damit sich weder Codes noch
/// Passwörter durchprobieren lassen. Nach der zulässigen Zahl von Fehlversuchen im Fenster folgt
/// eine Sperre, die sich mit jedem weiteren Versuch verdoppelt; gerechnet wird vom Ende der
/// letzten Sperre her, damit eine lange Sperre die Treppe nicht zurücksetzt.
pub struct Throttle {
    failures: Mutex<HashMap<String, Strikes>>,
}

#[derive(Clone, Copy)]
struct Strikes {
    /// Zeitpunkt des letzten Fehlversuchs
    last: Instant,
    count: u32,
    /// bis wann kein Versuch mehr möglich ist
    until: Option<Instant>,
}

impl Strikes {
    /// Ruhe seit dem letzten Ereignis; das Ende einer Sperre zählt als Ereignis, sonst würde
    /// eine Sperre, die länger als das Fenster ist, beim nächsten Versuch bei null anfangen
    fn resting(&self, now: Instant) -> Duration {
        let since = self.until.filter(|t| *t > self.last).unwrap_or(self.last);
        now.checked_duration_since(since).unwrap_or_default()
    }
}

impl Throttle {
    fn new() -> Self {
        Self {
            failures: Mutex::new(HashMap::new()),
        }
    }

    /// Wie lange das Konto noch gesperrt ist, wenn überhaupt
    pub fn blocked_user(&self, username: &str) -> Option<Duration> {
        self.blocked_at(&format!("u:{username}"), Instant::now())
    }

    /// Wie lange die Clientadresse noch gesperrt ist, wenn überhaupt
    pub fn blocked_ip(&self, ip: &str) -> Option<Duration> {
        self.blocked_at(&format!("i:{}", ip_bucket(ip)), Instant::now())
    }

    /// Wie lange die Clientadresse keine Anmeldelinks mehr anfordern darf, wenn überhaupt
    pub fn blocked_magic(&self, ip: &str) -> Option<Duration> {
        self.blocked_at(&format!("m:{}", ip_bucket(ip)), Instant::now())
    }

    /// Ein angeforderter Anmeldelink; zählt nicht als Fehlversuch der Adresse
    pub fn magic_requested(&self, ip: &str) {
        self.strikes(
            &format!("m:{}", ip_bucket(ip)),
            IP_MAX_MAGIC_LINKS,
            IP_BLOCK_MAX,
            Instant::now(),
        );
    }

    fn blocked_at(&self, key: &str, now: Instant) -> Option<Duration> {
        let failures = self.failures.lock().unwrap();
        failures
            .get(key)
            .and_then(|e| e.until?.checked_duration_since(now))
    }

    pub fn failed_user(&self, username: &str) {
        self.strikes(
            &format!("u:{username}"),
            MAX_FAILURES,
            BLOCK_MAX,
            Instant::now(),
        );
    }

    pub fn failed_ip(&self, ip: &str) {
        self.strikes(
            &format!("i:{}", ip_bucket(ip)),
            IP_MAX_FAILURES,
            IP_BLOCK_MAX,
            Instant::now(),
        );
    }

    fn strikes(&self, key: &str, max_failures: u32, block_max: Duration, now: Instant) {
        let mut failures = self.failures.lock().unwrap();
        failures.retain(|_, e| e.resting(now) < FAILURE_WINDOW);
        let e = failures.entry(key.to_string()).or_insert(Strikes {
            last: now,
            count: 0,
            until: None,
        });
        if e.resting(now) >= FAILURE_WINDOW {
            e.count = 0;
        }
        e.last = now;
        e.count += 1;
        if e.count >= max_failures {
            let steps = (e.count - max_failures).min(16);
            let secs = (BLOCK_BASE.as_secs() << steps).min(block_max.as_secs());
            e.until = Some(now + Duration::from_secs(secs));
        }
    }

    pub fn succeeded_user(&self, username: &str) {
        self.failures
            .lock()
            .unwrap()
            .remove(&format!("u:{username}"));
    }

    pub fn succeeded_ip(&self, ip: &str) {
        self.failures
            .lock()
            .unwrap()
            .remove(&format!("i:{}", ip_bucket(ip)));
    }
}

/// Unter welcher Adresse ein Client gezählt wird: IPv6 je /64, denn so viel bekommt in der Regel
/// ein einzelner Anschluss; sonst hätte ein Angreifer beliebig viele Adressen.
fn ip_bucket(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
        },
        _ => ip.to_string(),
    }
}

/// Zum Einrichten der Authenticator-App
#[derive(serde::Serialize)]
pub struct TotpSetup {
    /// Konfigurationsschlüssel (Base32) zum Eintippen
    pub secret: String,
    pub uri: String,
    pub qr_svg: String,
}

#[derive(serde::Serialize)]
pub struct PasskeyInfo {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

/// Was ein Konto zum Anmelden eingerichtet hat
#[derive(serde::Serialize)]
pub struct Methods {
    pub totp: bool,
    pub passkeys: Vec<PasskeyInfo>,
    /// Noch nicht benutzte Wiederherstellungscodes
    pub recovery_codes: i64,
}

impl Methods {
    /// Passkey oder Authenticator-App eingerichtet
    pub fn any(&self) -> bool {
        self.totp || !self.passkeys.is_empty()
    }
}

/// Wiederherstellungscode in der gespeicherten Form: groß, ohne Bindestriche und Leerzeichen
fn recovery_hash(user_id: i64, code: &str) -> String {
    let code: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    hex::encode(Sha256::digest(format!("{user_id}:{code}").as_bytes()))
}

fn magic_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Zufälliger Code wie ABCD-EFGH-JKLM (60 Bit)
fn recovery_code() -> String {
    let mut bytes = [0u8; 12];
    rand::rng().fill_bytes(&mut bytes);
    let chars: Vec<char> = bytes
        .iter()
        .map(|b| RECOVERY_ALPHABET[(b & 31) as usize] as char)
        .collect();
    chars
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

pub struct Auth {
    /// Ohne Passkeys (nicht in auth.methods und keine sichere Adresse) gibt es keines
    webauthn: Option<Webauthn>,
    issuer: String,
    registrations: Pending<(i64, String, PasskeyRegistration)>,
    logins: Pending<(i64, PasskeyAuthentication)>,
    /// Bestätigungen angemeldeter Personen, etwa für einen uncensored Key; getrennt von den
    /// Anmeldungen, damit keine Challenge für das jeweils andere taugt
    confirmations: Pending<(i64, PasskeyAuthentication)>,
    pub throttle: Throttle,
}

/// Bestätigung einer angemeldeten Person für einen heiklen Schritt
#[derive(serde::Deserialize)]
#[serde(untagged)]
pub enum Confirmation {
    /// Antwort auf eine Challenge von [`Auth::confirm_passkey_begin`]
    Passkey {
        id: String,
        credential: Box<PublicKeyCredential>,
    },
    /// Code aus der Authenticator-App
    Totp { code: String },
}

/// Konto, das sich anmelden darf
fn usable(db: &Db, username: &str) -> Result<Option<User>> {
    Ok(db
        .user_by_name(username)?
        .filter(|u| u.active && !u.blocked))
}

impl Auth {
    /// `passkeys`: Passkeys sind in auth.methods erlaubt. Dann muss ui.public_url sicher sein
    /// (https:// oder localhost), denn Browser bieten Passkeys nur dort an. Ohne Passkeys darf
    /// die Oberfläche auch unter http:// im eigenen Netz laufen.
    pub fn new(ui: &UiConfig, passkeys: bool) -> Result<Self> {
        let origin = Url::parse(&ui.public_url).with_context(|| {
            crate::l!("ui.public_url ist keine URL", "ui.public_url is not a URL")
        })?;
        let rp_id = origin
            .host_str()
            .with_context(|| {
                crate::l!(
                    "ui.public_url ohne Hostnamen",
                    "ui.public_url has no host name"
                )
            })?
            .to_string();
        let secure =
            // Browser behandeln auch 127.0.0.1 als sicher, Passkeys brauchen aber einen Namen
            origin.scheme() == "https" || rp_id == "localhost";
        if passkeys && !secure {
            bail!(crate::l!(
                "ui.public_url muss mit https:// beginnen (außer bei localhost), sonst gehen keine Passkeys; ohne HTTPS \"passkey\" aus auth.methods nehmen",
                "ui.public_url must start with https:// (except for localhost), otherwise passkeys do not work; without HTTPS remove \"passkey\" from auth.methods"
            ));
        }
        // Nur mit Passkeys: webauthn-rs lehnt manche Adressen ab, etwa eine IP als Host, und
        // ohne Passkeys darf das den Start nicht verhindern
        let webauthn = if secure && passkeys {
            Some(
                WebauthnBuilder::new(&rp_id, &origin)
                    .with_context(|| {
                        crate::l!(
                            "ui.public_url passt nicht für Passkeys (außer bei localhost nur https://)",
                            "ui.public_url does not work for passkeys (only https://, except for localhost)"
                        )
                    })?
                    .rp_name(&ui.totp_issuer)
                    .build()?,
            )
        } else {
            None
        };
        Ok(Self {
            webauthn,
            issuer: ui.totp_issuer.clone(),
            registrations: Pending::new(),
            logins: Pending::new(),
            confirmations: Pending::new(),
            throttle: Throttle::new(),
        })
    }

    fn webauthn(&self) -> Result<&Webauthn> {
        self.webauthn.as_ref().with_context(|| {
            crate::l!(
                "Passkeys gibt es nur, wenn ui.public_url mit https:// beginnt",
                "passkeys are only available if ui.public_url starts with https://"
            )
        })
    }

    pub fn methods(&self, db: &Db, user: &User) -> Result<Methods> {
        let totp: bool = db.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM totp WHERE user_id = ?1 AND confirmed = 1)",
            params![user.id],
            |r| r.get(0),
        )?;
        let conn = db.conn();
        let mut stmt = conn.prepare("SELECT id, name, created_at, last_used_at FROM passkeys WHERE user_id = ?1 ORDER BY id")?;
        let passkeys = stmt
            .query_map(params![user.id], |r| {
                Ok(PasskeyInfo {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    created_at: r.get(2)?,
                    last_used_at: r.get(3)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let recovery_codes = conn.query_row(
            "SELECT count(*) FROM recovery_codes WHERE user_id = ?1 AND used_at IS NULL",
            params![user.id],
            |r| r.get(0),
        )?;
        Ok(Methods {
            totp,
            passkeys,
            recovery_codes,
        })
    }

    /// Entfernt Authenticator-App und Passkeys, etwa wenn das Handy verloren ist
    pub fn reset(&self, db: &Db, actor: &str, user: &User) -> Result<()> {
        db.conn()
            .execute("DELETE FROM totp WHERE user_id = ?1", params![user.id])?;
        db.conn()
            .execute("DELETE FROM passkeys WHERE user_id = ?1", params![user.id])?;
        db.conn().execute(
            "DELETE FROM recovery_codes WHERE user_id = ?1",
            params![user.id],
        )?;
        // Wer das verlorene Gerät hat, hat oft auch eine angemeldete Sitzung darauf
        db.revoke_other_sessions(user, None)?;
        db.audit(
            actor,
            "auth.reset",
            &crate::l!(
                "Authenticator-App, Passkeys und Wiederherstellungscodes von {} entfernt, Sitzungen beendet", "authenticator app, passkeys and recovery codes of {} removed, sessions ended",
                user.username
            ),
        )
    }

    // Wiederherstellungscodes

    /// Neue Codes; die alten gelten nicht mehr. Im Klartext gibt es sie nur dieses eine Mal.
    pub fn recovery_generate(&self, db: &Db, user: &User) -> Result<Vec<String>> {
        let codes: Vec<String> = (0..RECOVERY_CODES).map(|_| recovery_code()).collect();
        {
            let mut conn = db.conn();
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM recovery_codes WHERE user_id = ?1",
                params![user.id],
            )?;
            for code in &codes {
                tx.execute(
                    "INSERT INTO recovery_codes (user_id, code_hash, created_at) VALUES (?1, ?2, ?3)",
                    params![user.id, recovery_hash(user.id, code), now()],
                )?;
            }
            tx.commit()?;
        }
        db.audit(
            &user.username,
            "auth.recovery.create",
            &crate::l!(
                "{RECOVERY_CODES} Wiederherstellungscodes erzeugt",
                "{RECOVERY_CODES} recovery codes generated"
            ),
        )?;
        Ok(codes)
    }

    /// Anmeldung mit einem Wiederherstellungscode; jeder gilt nur einmal
    pub fn recovery_login(&self, db: &Db, username: &str, code: &str) -> Result<Option<User>> {
        let Some(user) = usable(db, username)? else {
            return Ok(None);
        };
        let used = db.conn().execute(
            "UPDATE recovery_codes SET used_at = ?3 WHERE user_id = ?1 AND code_hash = ?2 AND used_at IS NULL",
            params![user.id, recovery_hash(user.id, code), now()],
        )? == 1;
        if used {
            db.audit(
                &user.username,
                "auth.recovery.use",
                &crate::l!(
                    "Mit Wiederherstellungscode angemeldet",
                    "signed in with a recovery code"
                ),
            )?;
        }
        Ok(used.then_some(user))
    }

    // Magic Link

    /// Neuer Anmeldelink für ein Konto, das sich anmelden darf und eine Adresse hat. `None`,
    /// wenn es das nicht gibt oder gerade erst ein Link verschickt wurde.
    pub fn magic_link_create(&self, db: &Db, username: &str) -> Result<Option<(User, String)>> {
        let Some(user) = usable(db, username)?.filter(|u| u.email.is_some()) else {
            return Ok(None);
        };
        let recent: bool = db.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM magic_links WHERE user_id = ?1 AND created_at > ?2)",
            params![user.id, now() - MAGIC_LINK_PAUSE],
            |r| r.get(0),
        )?;
        if recent {
            return Ok(None);
        }
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        let token = hex::encode(bytes);
        let t = now();
        db.conn()
            .execute("DELETE FROM magic_links WHERE expires_at < ?1", params![t])?;
        db.conn().execute(
            "INSERT INTO magic_links (user_id, token_hash, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params![user.id, magic_hash(&token), t, t + MAGIC_LINK_SECS],
        )?;
        Ok(Some((user, token)))
    }

    /// Anmeldung mit dem Link aus der Mail; jeder gilt einmal und nur kurz
    pub fn magic_link_login(&self, db: &Db, token: &str) -> Result<Option<User>> {
        let user_id: Option<i64> = db
            .conn()
            .query_row(
                "UPDATE magic_links SET used_at = ?2
                 WHERE token_hash = ?1 AND used_at IS NULL AND expires_at > ?2
                 RETURNING user_id",
                params![magic_hash(token.trim()), now()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(user_id) = user_id else {
            return Ok(None);
        };
        Ok(db.user(user_id)?.filter(|u| u.active && !u.blocked))
    }

    // Authenticator-App

    fn totp(&self, secret: Vec<u8>, username: &str) -> Result<TOTP> {
        TOTP::new(
            Algorithm::SHA1,
            6,
            0,
            TOTP_STEP,
            secret,
            Some(self.issuer.clone()),
            username.to_string(),
        )
        .map_err(|e| anyhow!("TOTP: {e}"))
    }

    /// Zeitschritt, zu dem der Code passt, einen Schritt Abweichung zugelassen. Schritte bis
    /// einschließlich `last_step` sind verbraucht: Jeder Code gilt nur einmal.
    fn matching_step(
        &self,
        secret: Vec<u8>,
        username: &str,
        code: &str,
        last_step: i64,
    ) -> Result<Option<i64>> {
        let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
            return Ok(None);
        }
        let totp = self.totp(secret, username)?;
        let step = now() / TOTP_STEP as i64;
        Ok((step - 1..=step + 1)
            .find(|s| *s > last_step && totp.check(&code, *s as u64 * TOTP_STEP)))
    }

    /// Neues Geheimnis; gilt erst, wenn es mit einem Code bestätigt ist
    pub fn totp_begin(&self, db: &Db, vault: &Vault, user: &User) -> Result<TotpSetup> {
        let confirmed: Option<bool> = db
            .conn()
            .query_row(
                "SELECT confirmed FROM totp WHERE user_id = ?1",
                params![user.id],
                |r| r.get(0),
            )
            .optional()?;
        if confirmed == Some(true) {
            bail!(crate::tr!("err.totp_exists"));
        }
        let secret = Secret::generate_secret()
            .to_bytes()
            .map_err(|e| anyhow!(crate::l!("TOTP-Geheimnis: {e:?}", "TOTP secret: {e:?}")))?;
        let totp = self.totp(secret.clone(), &user.username)?;
        db.conn().execute(
            "INSERT INTO totp (user_id, secret, confirmed, last_step, created_at) VALUES (?1, ?2, 0, 0, ?3)
             ON CONFLICT (user_id) DO UPDATE SET secret = excluded.secret, confirmed = 0, last_step = 0, created_at = excluded.created_at",
            params![user.id, vault.seal_secret(&secret), now()],
        )?;
        let uri = totp.get_url();
        let qr_svg = qrcode::QrCode::new(uri.as_bytes())?
            .render::<qrcode::render::svg::Color>()
            .min_dimensions(220, 220)
            .dark_color(qrcode::render::svg::Color("#000000"))
            .light_color(qrcode::render::svg::Color("#ffffff"))
            .build();
        Ok(TotpSetup {
            secret: totp.get_secret_base32(),
            uri,
            qr_svg,
        })
    }

    /// Bestätigt das Einrichten mit dem ersten Code aus der App
    pub fn totp_confirm(&self, db: &Db, vault: &Vault, user: &User, code: &str) -> Result<bool> {
        let sealed: Option<Vec<u8>> = db
            .conn()
            .query_row(
                "SELECT secret FROM totp WHERE user_id = ?1 AND confirmed = 0",
                params![user.id],
                |r| r.get(0),
            )
            .optional()?;
        let sealed =
            sealed.ok_or_else(|| crate::service::invalid(crate::tr!("err.setup_start")))?;
        let Some(step) =
            self.matching_step(vault.open_secret(&sealed)?, &user.username, code, 0)?
        else {
            return Ok(false);
        };
        db.conn().execute(
            "UPDATE totp SET confirmed = 1, last_step = ?2 WHERE user_id = ?1",
            params![user.id, step],
        )?;
        db.audit(
            &user.username,
            "auth.totp.add",
            &crate::l!("Authenticator-App eingerichtet", "authenticator app set up"),
        )?;
        Ok(true)
    }

    pub fn totp_remove(&self, db: &Db, user: &User) -> Result<bool> {
        let removed = db
            .conn()
            .execute("DELETE FROM totp WHERE user_id = ?1", params![user.id])?
            > 0;
        if removed {
            db.audit(
                &user.username,
                "auth.totp.remove",
                &crate::l!("Authenticator-App entfernt", "authenticator app removed"),
            )?;
        }
        Ok(removed)
    }

    /// Anmeldung mit Benutzername und Code
    pub fn totp_login(
        &self,
        db: &Db,
        vault: &Vault,
        username: &str,
        code: &str,
    ) -> Result<Option<User>> {
        let Some(user) = usable(db, username)? else {
            return Ok(None);
        };
        let row: Option<(Vec<u8>, i64)> = db
            .conn()
            .query_row(
                "SELECT secret, last_step FROM totp WHERE user_id = ?1 AND confirmed = 1",
                params![user.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((sealed, last_step)) = row else {
            return Ok(None);
        };
        // Passt recording.key nicht zur Datenbank (falscher Schlüssel zurückgespielt), ist das
        // ein Fehler des Betriebs: im Log melden statt jede Anmeldung mit 500 zu beantworten
        let secret = match vault.open_secret(&sealed) {
            Ok(secret) => secret,
            Err(e) => {
                tracing::error!(
                    "{}",
                    crate::l!(
                        "Geheimnis der Authenticator-App von {} lässt sich nicht öffnen; passt recording.key zur Datenbank? {e:#}",
                        "the authenticator app secret of {} cannot be opened; does recording.key match the database? {e:#}",
                        user.username
                    )
                );
                return Ok(None);
            }
        };
        let Some(step) = self.matching_step(secret, &user.username, code, last_step)? else {
            return Ok(None);
        };
        // Zwei Anmeldungen mit demselben Code gleichzeitig: nur eine gewinnt
        let won = db.conn().execute(
            "UPDATE totp SET last_step = ?2 WHERE user_id = ?1 AND last_step < ?2",
            params![user.id, step],
        )? == 1;
        Ok(won.then_some(user))
    }

    // Passkeys

    /// Zufällige Kennung des Kontos für Passkeys (user handle)
    fn user_handle(&self, db: &Db, user: &User) -> Result<Uuid> {
        let stored: Option<String> = db.conn().query_row(
            "SELECT webauthn_id FROM users WHERE id = ?1",
            params![user.id],
            |r| r.get(0),
        )?;
        if let Some(id) = stored {
            return Ok(Uuid::parse_str(&id)?);
        }
        let mut bytes = [0u8; 16];
        rand::rng().fill_bytes(&mut bytes);
        let id = Uuid::from_bytes(bytes);
        db.conn().execute(
            "UPDATE users SET webauthn_id = ?2 WHERE id = ?1",
            params![user.id, id.to_string()],
        )?;
        Ok(id)
    }

    fn passkeys_of(&self, db: &Db, user_id: i64) -> Result<Vec<(i64, Passkey)>> {
        let conn = db.conn();
        let mut stmt = conn.prepare("SELECT id, passkey FROM passkeys WHERE user_id = ?1")?;
        let rows: Vec<(i64, String)> = stmt
            .query_map(params![user_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        rows.into_iter()
            .map(|(id, json)| {
                Ok((
                    id,
                    serde_json::from_str(&json)
                        .with_context(|| crate::l!("gespeicherter Passkey", "stored passkey"))?,
                ))
            })
            .collect()
    }

    fn cred_key(passkey: &Passkey) -> Result<String> {
        Ok(serde_json::to_string(passkey.cred_id())?)
    }

    pub fn passkey_begin(
        &self,
        db: &Db,
        user: &User,
        name: &str,
    ) -> Result<(String, CreationChallengeResponse)> {
        let name = name.trim();
        if name.is_empty() {
            bail!(crate::tr!("err.passkey_name"));
        }
        let exclude = self
            .passkeys_of(db, user.id)?
            .iter()
            .map(|(_, p)| p.cred_id().clone())
            .collect();
        let (options, state) = self.webauthn()?.start_passkey_registration(
            self.user_handle(db, user)?,
            &user.username,
            &user.username,
            Some(exclude),
        )?;
        Ok((
            self.registrations.put((user.id, name.to_string(), state)),
            options,
        ))
    }

    pub fn passkey_finish(
        &self,
        db: &Db,
        user: &User,
        id: &str,
        credential: &RegisterPublicKeyCredential,
    ) -> Result<String> {
        let (owner, name, state) = self
            .registrations
            .take(id)
            .context(crate::tr!("err.op_expired"))?;
        if owner != user.id {
            bail!(crate::tr!("err.op_other_account"));
        }
        let passkey = self
            .webauthn()?
            .finish_passkey_registration(credential, &state)
            .context(crate::tr!("err.passkey_rejected"))?;
        db.conn().execute(
            "INSERT INTO passkeys (user_id, name, cred_id, passkey, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![user.id, name, Self::cred_key(&passkey)?, serde_json::to_string(&passkey)?, now()],
        )?;
        db.audit(
            &user.username,
            "auth.passkey.add",
            &crate::l!("Passkey „{name}“ angelegt", "passkey \"{name}\" created"),
        )?;
        Ok(name)
    }

    /// Entfernt einen eigenen Passkey und gibt seinen Namen zurück
    pub fn passkey_remove(&self, db: &Db, user: &User, id: i64) -> Result<Option<String>> {
        let name: Option<String> = db
            .conn()
            .query_row(
                "SELECT name FROM passkeys WHERE id = ?1 AND user_id = ?2",
                params![id, user.id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(name) = name else {
            return Ok(None);
        };
        db.conn()
            .execute("DELETE FROM passkeys WHERE id = ?1", params![id])?;
        db.audit(
            &user.username,
            "auth.passkey.remove",
            &crate::l!("Passkey „{name}“ entfernt", "passkey \"{name}\" removed"),
        )?;
        Ok(Some(name))
    }

    /// Anmeldung mit Passkey beginnen; `None`, wenn das Konto keinen hat oder sich nicht anmelden darf
    pub fn passkey_login_begin(
        &self,
        db: &Db,
        username: &str,
    ) -> Result<Option<(String, RequestChallengeResponse)>> {
        let Some(user) = usable(db, username)? else {
            return Ok(None);
        };
        let passkeys: Vec<Passkey> = self
            .passkeys_of(db, user.id)?
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        if passkeys.is_empty() {
            return Ok(None);
        }
        let (options, state) = self.webauthn()?.start_passkey_authentication(&passkeys)?;
        Ok(Some((self.logins.put((user.id, state)), options)))
    }

    pub fn passkey_login_finish(
        &self,
        db: &Db,
        id: &str,
        credential: &PublicKeyCredential,
    ) -> Result<Option<User>> {
        let Some((user_id, state)) = self.logins.take(id) else {
            return Ok(None);
        };
        if !self.passkey_verified(db, user_id, &state, credential)? {
            return Ok(None);
        }
        Ok(db.user(user_id)?.filter(|u| u.active && !u.blocked))
    }

    /// Bestätigung mit Passkey beginnen; `None`, wenn die Person keinen hat
    pub fn confirm_passkey_begin(
        &self,
        db: &Db,
        user: &User,
    ) -> Result<Option<(String, RequestChallengeResponse)>> {
        let passkeys: Vec<Passkey> = self
            .passkeys_of(db, user.id)?
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        if passkeys.is_empty() {
            return Ok(None);
        }
        let (options, state) = self.webauthn()?.start_passkey_authentication(&passkeys)?;
        Ok(Some((self.confirmations.put((user.id, state)), options)))
    }

    /// Prüft eine Bestätigung der angemeldeten Person und liefert, womit sie bestätigt hat
    /// (für das Audit-Log); `None`, wenn sie nicht stimmt. Ein Code der Authenticator-App gilt
    /// wie bei der Anmeldung nur einmal.
    pub fn confirm(
        &self,
        db: &Db,
        vault: &Vault,
        user: &User,
        confirmation: &Confirmation,
    ) -> Result<Option<&'static str>> {
        Ok(match confirmation {
            Confirmation::Totp { code } => self
                .totp_login(db, vault, &user.username, code)?
                .filter(|u| u.id == user.id)
                .map(|_| "Authenticator-App"),
            Confirmation::Passkey { id, credential } => match self.confirmations.take(id) {
                Some((owner, state)) if owner == user.id => self
                    .passkey_verified(db, user.id, &state, credential)?
                    .then_some("Passkey"),
                _ => None,
            },
        })
    }

    /// Prüft die Antwort auf eine Challenge und ob der Passkey der Person gehört; führt Zähler
    /// und Sicherungsstatus nach
    fn passkey_verified(
        &self,
        db: &Db,
        user_id: i64,
        state: &PasskeyAuthentication,
        credential: &PublicKeyCredential,
    ) -> Result<bool> {
        let result = match self
            .webauthn()?
            .finish_passkey_authentication(credential, state)
        {
            Ok(result) => result,
            Err(e) => {
                tracing::info!(
                    "{}",
                    crate::l!("Passkey abgewiesen: {e}", "passkey rejected: {e}")
                );
                return Ok(false);
            }
        };
        let cred_key = serde_json::to_string(result.cred_id())?;
        let row: Option<(i64, String)> = db
            .conn()
            .query_row(
                "SELECT id, passkey FROM passkeys WHERE cred_id = ?1 AND user_id = ?2",
                params![cred_key, user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((row_id, json)) = row else {
            return Ok(false);
        };
        // Zähler und Sicherungsstatus nachführen
        let mut passkey: Passkey = serde_json::from_str(&json)?;
        passkey.update_credential(&result);
        db.conn().execute(
            "UPDATE passkeys SET passkey = ?2, last_used_at = ?3 WHERE id = ?1",
            params![row_id, serde_json::to_string(&passkey)?, now()],
        )?;
        Ok(true)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::accounts::Role;
    use serde_json::{Value, json};

    fn setup() -> (Db, Vault, Auth, User) {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "mueller", None, Role::User)
            .unwrap();
        let user = db.user_by_name("mueller").unwrap().unwrap();
        let key = std::env::temp_dir().join(format!("omega-test-{}.key", random_id()));
        let vault = Vault::load_or_create(key.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&key);
        (
            db,
            vault,
            Auth::new(&UiConfig::default(), true).unwrap(),
            user,
        )
    }

    fn code_at(auth: &Auth, secret: &str, time: u64) -> String {
        let bytes = Secret::Encoded(secret.to_string()).to_bytes().unwrap();
        auth.totp(bytes, "mueller").unwrap().generate(time)
    }

    fn current_code(auth: &Auth, secret: &str) -> String {
        code_at(auth, secret, now() as u64)
    }

    #[test]
    fn totp_setup_login_and_no_replay() {
        let (db, vault, auth, user) = setup();
        let s = auth.totp_begin(&db, &vault, &user).unwrap();
        assert!(s.uri.starts_with("otpauth://totp/"));
        assert!(s.qr_svg.contains("<svg"));
        // Vor der Bestätigung gilt das Geheimnis nicht
        assert!(
            auth.totp_login(&db, &vault, "mueller", &current_code(&auth, &s.secret))
                .unwrap()
                .is_none()
        );
        assert!(!auth.totp_confirm(&db, &vault, &user, "000000x").unwrap());
        assert!(
            auth.totp_confirm(&db, &vault, &user, &current_code(&auth, &s.secret))
                .unwrap()
        );
        assert!(auth.methods(&db, &user).unwrap().totp);
        // Der Code der Bestätigung ist verbraucht
        assert!(
            auth.totp_login(&db, &vault, "mueller", &current_code(&auth, &s.secret))
                .unwrap()
                .is_none()
        );
        // Neu einrichten geht erst nach dem Entfernen
        assert!(auth.totp_begin(&db, &vault, &user).is_err());
        assert!(auth.totp_remove(&db, &user).unwrap());
        assert!(auth.totp_begin(&db, &vault, &user).is_ok());
    }

    #[test]
    fn totp_login_once_per_step() {
        let (db, vault, auth, user) = setup();
        let s = auth.totp_begin(&db, &vault, &user).unwrap();
        // Mit dem vorigen Schritt bestätigt, damit der aktuelle Code noch frei ist
        let earlier = code_at(&auth, &s.secret, now() as u64 - TOTP_STEP);
        assert!(auth.totp_confirm(&db, &vault, &user, &earlier).unwrap());
        let code = current_code(&auth, &s.secret);
        assert!(
            auth.totp_login(&db, &vault, "mueller", &code)
                .unwrap()
                .is_some()
        );
        assert!(
            auth.totp_login(&db, &vault, "mueller", &code)
                .unwrap()
                .is_none()
        );
        // Gesperrte melden sich auch mit einem frischen Code nicht an
        db.set_blocked("system", "mueller", true).unwrap();
        let next = code_at(&auth, &s.secret, now() as u64 + TOTP_STEP);
        assert!(
            auth.totp_login(&db, &vault, "mueller", &next)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn recovery_codes_work_once() {
        let (db, _, auth, user) = setup();
        let codes = auth.recovery_generate(&db, &user).unwrap();
        assert_eq!(codes.len(), RECOVERY_CODES);
        assert!(codes[0].len() == 14 && codes[0].as_bytes()[4] == b'-');
        // Kleinschreibung und ohne Bindestriche geht auch, aber nur einmal
        let sloppy = codes[3].replace('-', " ").to_lowercase();
        assert!(
            auth.recovery_login(&db, "mueller", &sloppy)
                .unwrap()
                .is_some()
        );
        assert!(
            auth.recovery_login(&db, "mueller", &codes[3])
                .unwrap()
                .is_none()
        );
        assert_eq!(auth.methods(&db, &user).unwrap().recovery_codes, 9);
        // Neue Codes machen die alten ungültig
        auth.recovery_generate(&db, &user).unwrap();
        assert!(
            auth.recovery_login(&db, "mueller", &codes[0])
                .unwrap()
                .is_none()
        );
        auth.reset(&db, "admin", &user).unwrap();
        assert_eq!(auth.methods(&db, &user).unwrap().recovery_codes, 0);
    }

    #[test]
    fn magic_link_works_once() {
        let (db, _, auth, _) = setup();
        // Ohne Adresse gibt es keinen Link
        assert!(auth.magic_link_create(&db, "mueller").unwrap().is_none());
        db.create_user("system", "meier", Some("meier@example.org"), Role::User)
            .unwrap();
        let (user, token) = auth.magic_link_create(&db, "meier").unwrap().unwrap();
        assert_eq!(user.username, "meier");
        // Gleich danach kein zweiter
        assert!(auth.magic_link_create(&db, "meier").unwrap().is_none());
        assert!(auth.magic_link_login(&db, "falsch").unwrap().is_none());
        assert_eq!(
            auth.magic_link_login(&db, &token)
                .unwrap()
                .unwrap()
                .username,
            "meier"
        );
        assert!(auth.magic_link_login(&db, &token).unwrap().is_none());
    }

    #[test]
    fn magic_link_expires_and_respects_blocking() {
        let (db, _, auth, _) = setup();
        db.create_user("system", "meier", Some("meier@example.org"), Role::User)
            .unwrap();
        let (_, token) = auth.magic_link_create(&db, "meier").unwrap().unwrap();
        db.set_blocked("system", "meier", true).unwrap();
        assert!(auth.magic_link_login(&db, &token).unwrap().is_none());
        db.set_blocked("system", "meier", false).unwrap();
        db.conn()
            .execute("UPDATE magic_links SET created_at = 0, expires_at = 1", [])
            .unwrap();
        let (_, token) = auth.magic_link_create(&db, "meier").unwrap().unwrap();
        db.conn()
            .execute("UPDATE magic_links SET expires_at = 1", [])
            .unwrap();
        assert!(auth.magic_link_login(&db, &token).unwrap().is_none());
    }

    #[test]
    fn throttle_after_failures() {
        let t = Throttle::new();
        for _ in 0..MAX_FAILURES - 1 {
            t.failed_user("mueller");
        }
        assert!(t.blocked_user("mueller").is_none());
        t.failed_user("mueller");
        assert!(t.blocked_user("mueller").is_some());
        assert!(t.blocked_user("meier").is_none());
        t.succeeded_user("mueller");
        assert!(t.blocked_user("mueller").is_none());
    }

    #[test]
    fn ipv6_counts_per_prefix() {
        let t = Throttle::new();
        // Jeder Versuch von einer anderen Adresse desselben /64
        for i in 0..IP_MAX_FAILURES {
            t.failed_ip(&format!("2001:db8:1:2::{i:x}"));
        }
        assert!(t.blocked_ip("2001:db8:1:2:ffff::1").is_some());
        assert!(t.blocked_ip("2001:db8:1:3::1").is_none());
        assert_eq!(ip_bucket("::ffff:192.0.2.1"), "192.0.2.1");
        assert_eq!(ip_bucket("192.0.2.1"), "192.0.2.1");
    }

    #[test]
    fn magic_links_do_not_block_logins() {
        let t = Throttle::new();
        for _ in 0..IP_MAX_MAGIC_LINKS {
            t.magic_requested("192.0.2.1");
        }
        assert!(t.blocked_magic("192.0.2.1").is_some());
        assert!(t.blocked_ip("192.0.2.1").is_none());
    }

    #[test]
    fn escalation_follows_the_real_login_flow() {
        // Der echte Ablauf: während einer Sperre antwortet der Handler mit 429, ohne strikes()
        // aufzurufen; gezählt wird erst wieder, wenn die Sperre abgewartet und erneut
        // angemeldet wird. Genau dieser Weg muss die Treppe bis zum Deckel führen — mit dem
        // alten Fenster vom letzten Versuch aus war bei 16 Minuten Schluss
        let t = Throttle::new();
        let start = Instant::now();
        let mut now = start;
        for _ in 0..MAX_FAILURES {
            t.strikes("u:mueller", MAX_FAILURES, BLOCK_MAX, now);
        }
        let mut previous = Duration::ZERO;
        for _ in 0..12 {
            let blocked = t.blocked_at("u:mueller", now).expect("gesperrt");
            assert!(blocked >= previous, "die Sperren werden nicht kürzer");
            // die Sperre abwarten und gleich danach erneut versuchen
            now += blocked + Duration::from_secs(1);
            assert!(
                t.blocked_at("u:mueller", now).is_none(),
                "die Sperre ist abgelaufen"
            );
            t.strikes("u:mueller", MAX_FAILURES, BLOCK_MAX, now);
            previous = t.blocked_at("u:mueller", now).expect("erneut gesperrt");
            assert!(previous <= BLOCK_MAX);
        }
        assert_eq!(previous, BLOCK_MAX, "die Treppe muss den Deckel erreichen");
    }

    #[test]
    fn quiet_after_the_block_resets_the_ladder() {
        // Wer die Sperre abwartet und danach lange lässt, fängt wieder von vorn an
        let t = Throttle::new();
        let start = Instant::now();
        let mut now = start;
        for _ in 0..MAX_FAILURES {
            t.strikes("u:mueller", MAX_FAILURES, BLOCK_MAX, now);
        }
        let blocked = t.blocked_at("u:mueller", now).unwrap();
        now += blocked + FAILURE_WINDOW + Duration::from_secs(1);
        t.strikes("u:mueller", MAX_FAILURES, BLOCK_MAX, now);
        assert!(
            t.blocked_at("u:mueller", now).is_none(),
            "der Zähler ist zurückgesetzt"
        );
    }

    #[test]
    fn long_block_does_not_reset_the_ladder() {
        // Der gemeldete Fehler: endete eine Sperre später als das Fenster nach dem letzten
        // Versuch, begann die Zählerstaffel von vorn und die Treppe stoppte bei 16 Minuten
        let now = Instant::now();
        let e = Strikes {
            last: now - Duration::from_secs(20 * 60),
            count: 9,
            until: Some(now - Duration::from_secs(1)),
        };
        assert!(
            e.resting(now) < FAILURE_WINDOW,
            "die Ruhe beginnt erst mit dem Ende der Sperre"
        );
        let e = Strikes {
            last: now - Duration::from_secs(20 * 60),
            count: 9,
            until: None,
        };
        assert!(
            e.resting(now) >= FAILURE_WINDOW,
            "ohne Sperre zählt die Ruhe ab dem letzten Versuch"
        );
    }

    #[test]
    fn throttle_addresses_are_more_forgiving_than_accounts() {
        // Fünf Tippfehler eines einzigen Nutzers dürfen nicht die ganze Clientadresse sperren —
        // hinter einer Adresse können ganze Netze hocken
        let t = Throttle::new();
        for _ in 0..MAX_FAILURES {
            t.failed_ip("203.0.113.7");
        }
        assert!(t.blocked_ip("203.0.113.7").is_none());
        for _ in MAX_FAILURES..IP_MAX_FAILURES {
            t.failed_ip("203.0.113.7");
        }
        assert!(t.blocked_ip("203.0.113.7").is_some());
        // und Konto und Adresse sind unabhängig voneinander
        assert!(t.blocked_user("mueller").is_none());
        t.failed_user("mueller");
        assert!(t.blocked_ip("203.0.113.8").is_none());
    }

    #[test]
    fn reset_removes_everything() {
        let (db, vault, auth, user) = setup();
        let s = auth.totp_begin(&db, &vault, &user).unwrap();
        assert!(
            auth.totp_confirm(&db, &vault, &user, &current_code(&auth, &s.secret))
                .unwrap()
        );
        auth.reset(&db, "admin", &user).unwrap();
        assert!(!auth.methods(&db, &user).unwrap().totp);
    }

    #[test]
    fn passkeys_need_https_except_localhost() {
        let ui = |url: &str| UiConfig {
            public_url: url.into(),
            ..UiConfig::default()
        };
        assert!(Auth::new(&ui("https://ai.example.org"), true).is_ok());
        assert!(Auth::new(&ui("http://localhost:8000"), true).is_ok());
        assert!(Auth::new(&ui("http://ai.example.org"), true).is_err());
        // Ohne Passkeys geht auch http:// im eigenen Netz, Passkeys dann nicht
        let plain = Auth::new(&ui("http://ai.home.arpa:8000"), false).unwrap();
        assert!(plain.webauthn().is_err());
    }

    #[test]
    fn ip_address_works_without_passkeys() {
        for url in ["http://127.0.0.1:8000", "https://192.168.1.10"] {
            let ui = crate::config::UiConfig {
                public_url: url.into(),
                ..Default::default()
            };
            let auth = Auth::new(&ui, false).unwrap();
            assert!(auth.webauthn.is_none(), "{url}");
            assert!(
                Auth::new(&ui, true).is_err(),
                "{url}: Passkeys brauchen einen Namen"
            );
        }
    }

    #[test]
    fn auth_needs_a_url_with_host() {
        let ui = |url: &str| UiConfig {
            public_url: url.into(),
            ..UiConfig::default()
        };
        assert!(Auth::new(&ui("kein url"), false).is_err());
        assert!(Auth::new(&ui("data:text/plain,x"), false).is_err());
    }

    #[test]
    fn pending_operations_are_single_use_and_capped() {
        let pending = Pending::new();
        let first = pending.put(1u32);
        assert_eq!(pending.take(&first), Some(1));
        assert_eq!(pending.take(&first), None, "jeder Vorgang gilt nur einmal");
        assert_eq!(pending.take("unbekannt"), None);
        // Bei Überzahl weicht der älteste Eintrag, nicht der neue
        let oldest = pending.put(0);
        let ids: Vec<String> = (1..2000).map(|i| pending.put(i)).collect();
        assert_eq!(pending.items.lock().unwrap().len(), 2000);
        let newest = pending.put(2000);
        assert_eq!(pending.items.lock().unwrap().len(), 2000);
        assert_eq!(pending.take(&oldest), None, "der älteste ist verdrängt");
        assert_eq!(pending.take(&ids[0]), Some(1));
        assert_eq!(pending.take(&newest), Some(2000));
    }

    #[test]
    fn totp_confirmation_and_foreign_codes() {
        let (db, vault, auth, user) = setup();
        let s = auth.totp_begin(&db, &vault, &user).unwrap();
        // Ein zweites Einrichten vor der Bestätigung ersetzt das Geheimnis
        let s2 = auth.totp_begin(&db, &vault, &user).unwrap();
        assert_ne!(s.secret, s2.secret);
        assert!(
            !auth
                .totp_confirm(&db, &vault, &user, &current_code(&auth, &s.secret))
                .unwrap(),
            "das alte Geheimnis gilt nicht mehr"
        );
        let step = now() as u64 / TOTP_STEP;
        let code = |n: u64| code_at(&auth, &s2.secret, n * TOTP_STEP);
        // Zu alte und zu neue Codes gelten nicht
        assert!(
            !auth
                .totp_confirm(&db, &vault, &user, &code(step - 3))
                .unwrap()
        );
        assert!(
            !auth
                .totp_confirm(&db, &vault, &user, &code(step + 3))
                .unwrap()
        );
        assert!(
            auth.totp_confirm(&db, &vault, &user, &code(step - 1))
                .unwrap()
        );
        // Bestätigen geht nur einmal
        assert!(auth.totp_confirm(&db, &vault, &user, &code(step)).is_err());
        // Bestätigung eines heiklen Schritts mit der App: auch hier jeder Code nur einmal
        let confirm = |c: String| {
            auth.confirm(&db, &vault, &user, &Confirmation::Totp { code: c })
                .unwrap()
        };
        assert_eq!(confirm("12 34 5".into()), None);
        assert_eq!(confirm(code(step)), Some("Authenticator-App"));
        assert_eq!(confirm(code(step)), None);
        // Ein Code mit Leerzeichen wie in der App angezeigt
        let spaced = code(step + 1);
        let spaced = format!("{} {}", &spaced[..3], &spaced[3..]);
        assert!(
            auth.totp_login(&db, &vault, "mueller", &spaced)
                .unwrap()
                .is_some()
        );
        // Wer keine App hat, bestätigt damit nichts
        db.create_user("system", "meier", None, Role::User).unwrap();
        let meier = db.user_by_name("meier").unwrap().unwrap();
        assert_eq!(
            auth.confirm(
                &db,
                &vault,
                &meier,
                &Confirmation::Totp { code: code(step) }
            )
            .unwrap(),
            None
        );
        assert!(
            auth.totp_login(&db, &vault, "niemand", &code(step))
                .unwrap()
                .is_none()
        );
        assert!(!auth.totp_remove(&db, &meier).unwrap());
    }

    #[test]
    fn totp_secret_from_another_vault_is_refused() {
        let (db, vault, auth, user) = setup();
        let s = auth.totp_begin(&db, &vault, &user).unwrap();
        let step = now() as u64 / TOTP_STEP;
        let code = |n: u64| code_at(&auth, &s.secret, n * TOTP_STEP);
        assert!(
            auth.totp_confirm(&db, &vault, &user, &code(step - 1))
                .unwrap()
        );
        // Falscher recording.key: keine Anmeldung, aber auch kein Fehler
        let key = std::env::temp_dir().join(format!("omega-test-{}.key", random_id()));
        let other = Vault::load_or_create(key.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&key);
        assert!(
            auth.totp_login(&db, &other, "mueller", &code(step))
                .unwrap()
                .is_none()
        );
        assert!(
            auth.totp_login(&db, &vault, "mueller", &code(step))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn passkey_registration_login_and_confirmation() {
        let (db, vault, auth, user) = setup();
        db.create_user("system", "meier", None, Role::User).unwrap();
        let meier = db.user_by_name("meier").unwrap().unwrap();
        let mut key = SoftPasskey::new(ORIGIN, 7);

        assert!(auth.passkey_begin(&db, &user, "  ").is_err(), "ohne Namen");
        let (id, options) = auth.passkey_begin(&db, &user, " Laptop ").unwrap();
        let options = serde_json::to_value(&options).unwrap();
        assert_eq!(options["publicKey"]["rp"]["id"], "localhost");
        let cred = registration(key.create(&options));
        assert!(auth.passkey_finish(&db, &user, "unbekannt", &cred).is_err());
        // Der Vorgang gehört einem anderen Konto
        assert!(auth.passkey_finish(&db, &meier, &id, &cred).is_err());
        assert!(auth.methods(&db, &meier).unwrap().passkeys.is_empty());

        // Antwort für eine fremde Seite
        let (id, options) = auth.passkey_begin(&db, &user, "Fremd").unwrap();
        let mut evil = SoftPasskey::new("http://evil.example.org", 8);
        let cred = registration(evil.create(&serde_json::to_value(&options).unwrap()));
        assert!(auth.passkey_finish(&db, &user, &id, &cred).is_err());
        assert!(auth.methods(&db, &user).unwrap().passkeys.is_empty());

        let (id, options) = auth.passkey_begin(&db, &user, "Laptop").unwrap();
        let cred = registration(key.create(&serde_json::to_value(&options).unwrap()));
        assert_eq!(
            auth.passkey_finish(&db, &user, &id, &cred).unwrap(),
            "Laptop"
        );
        assert!(
            auth.passkey_finish(&db, &user, &id, &cred).is_err(),
            "nur einmal"
        );
        let methods = auth.methods(&db, &user).unwrap();
        assert!(methods.any() && !methods.totp);
        assert_eq!(methods.passkeys.len(), 1);
        assert_eq!(methods.passkeys[0].name, "Laptop");
        assert_eq!(methods.passkeys[0].last_used_at, None);
        // Beim nächsten Einrichten schließt der Browser den vorhandenen aus
        let (_, options) = auth.passkey_begin(&db, &user, "Zweiter").unwrap();
        let options = serde_json::to_value(&options).unwrap();
        assert_eq!(
            options["publicKey"]["excludeCredentials"][0]["id"],
            b64u(&key.cred_id)
        );

        // Anmeldung
        assert!(auth.passkey_login_begin(&db, "niemand").unwrap().is_none());
        assert!(auth.passkey_login_begin(&db, "meier").unwrap().is_none());
        let login = |key: &mut SoftPasskey, tamper: bool| {
            let (id, options) = auth.passkey_login_begin(&db, "mueller").unwrap().unwrap();
            let options = serde_json::to_value(&options).unwrap();
            (id, assertion(key.get(&options, tamper)))
        };
        let (id, cred) = login(&mut key, true);
        assert!(
            auth.passkey_login_finish(&db, &id, &cred)
                .unwrap()
                .is_none(),
            "verfälscht"
        );
        let (id, cred) = login(&mut key, false);
        let (id2, cred2) = login(&mut key, false);
        assert!(
            auth.passkey_login_finish(&db, &id2, &cred)
                .unwrap()
                .is_none(),
            "falsche Challenge"
        );
        assert_eq!(
            auth.passkey_login_finish(&db, &id, &cred)
                .unwrap()
                .unwrap()
                .id,
            user.id
        );
        assert!(
            auth.passkey_login_finish(&db, &id, &cred)
                .unwrap()
                .is_none(),
            "nur einmal"
        );
        assert!(
            auth.passkey_login_finish(&db, &id2, &cred2)
                .unwrap()
                .is_none(),
            "Challenge verbraucht"
        );
        assert!(
            auth.methods(&db, &user).unwrap().passkeys[0]
                .last_used_at
                .is_some()
        );
        // Der Passkey eines anderen Kontos taugt nicht
        let mut other = SoftPasskey::new(ORIGIN, 9);
        let (id, options) = auth.passkey_begin(&db, &meier, "Handy").unwrap();
        let cred = registration(other.create(&serde_json::to_value(&options).unwrap()));
        auth.passkey_finish(&db, &meier, &id, &cred).unwrap();
        let (id, cred) = login(&mut other, false);
        assert!(
            auth.passkey_login_finish(&db, &id, &cred)
                .unwrap()
                .is_none()
        );

        // Bestätigung eines heiklen Schritts, getrennt von der Anmeldung
        let confirm = |user: &User, id: String, credential: PublicKeyCredential| {
            auth.confirm(
                &db,
                &vault,
                user,
                &Confirmation::Passkey {
                    id,
                    credential: Box::new(credential),
                },
            )
            .unwrap()
        };
        let (id, cred) = login(&mut key, false);
        assert_eq!(
            confirm(&user, id, cred),
            None,
            "eine Anmelde-Challenge bestätigt nichts"
        );
        let challenge = |user: &User, key: &mut SoftPasskey| {
            let (id, options) = auth.confirm_passkey_begin(&db, user).unwrap().unwrap();
            (
                id,
                assertion(key.get(&serde_json::to_value(&options).unwrap(), false)),
            )
        };
        let (id, cred) = challenge(&user, &mut key);
        assert_eq!(
            confirm(&meier, id, cred),
            None,
            "Challenge eines anderen Kontos"
        );
        let (id, cred) = challenge(&user, &mut key);
        assert_eq!(confirm(&user, id.clone(), cred.clone()), Some("Passkey"));
        assert_eq!(confirm(&user, id, cred), None, "nur einmal");
        let (id, _) = challenge(&user, &mut key);
        assert!(
            auth.passkey_login_finish(
                &db,
                &id,
                &assertion(key.get(
                    &json!({"publicKey": {"rpId": "localhost", "challenge": "AAAA"}}),
                    false
                ))
            )
            .unwrap()
            .is_none()
        );

        // Gesperrte melden sich auch mit Passkey nicht an
        let (id, cred) = login(&mut key, false);
        db.set_blocked("system", "mueller", true).unwrap();
        assert!(
            auth.passkey_login_finish(&db, &id, &cred)
                .unwrap()
                .is_none()
        );
        assert!(auth.passkey_login_begin(&db, "mueller").unwrap().is_none());
        db.set_blocked("system", "mueller", false).unwrap();

        // Entfernen: nur eigene
        let mine = auth.methods(&db, &user).unwrap().passkeys[0].id;
        assert_eq!(auth.passkey_remove(&db, &meier, mine).unwrap(), None);
        assert_eq!(
            auth.passkey_remove(&db, &user, mine).unwrap().as_deref(),
            Some("Laptop")
        );
        assert_eq!(auth.passkey_remove(&db, &user, mine).unwrap(), None);
        assert!(auth.confirm_passkey_begin(&db, &user).unwrap().is_none());
        // Zurücksetzen entfernt Passkeys und beendet die Sitzungen
        let (_, token) = db.create_session(&meier, 1, "Test").unwrap();
        auth.reset(&db, "admin", &meier).unwrap();
        assert!(auth.methods(&db, &meier).unwrap().passkeys.is_empty());
        assert!(db.session_user(&token).unwrap().is_none());
    }

    #[test]
    fn passkeys_need_a_secure_address() {
        let (db, _, _, user) = setup();
        let ui = UiConfig {
            public_url: "http://ai.home.arpa".into(),
            ..UiConfig::default()
        };
        let auth = Auth::new(&ui, false).unwrap();
        assert!(auth.passkey_begin(&db, &user, "Laptop").is_err());
        // Ohne Passkeys gibt es auch keine, die abzufragen wären
        assert!(auth.passkey_login_begin(&db, "mueller").unwrap().is_none());
    }

    // Software-Passkey wie tests/multispark/passkey.py: erzeugt die Antworten, die ein Browser
    // mit einem Authenticator (ES256, Attestation "none") auf die Optionen schicken würde.

    /// Adresse der Oberfläche in den Tests (Vorgabe von ui.public_url)
    pub(crate) const ORIGIN: &str = "http://localhost:8000";

    /// CBOR, nur so weit die Attestation es braucht
    enum Cbor {
        Int(i64),
        Bytes(Vec<u8>),
        Text(&'static str),
        Map(Vec<(Cbor, Cbor)>),
    }

    impl Cbor {
        fn encode(&self, out: &mut Vec<u8>) {
            fn head(out: &mut Vec<u8>, major: u8, n: usize) {
                let m = major << 5;
                match n {
                    0..=23 => out.push(m | n as u8),
                    24..=255 => out.extend([m | 24, n as u8]),
                    _ => {
                        out.push(m | 25);
                        out.extend((n as u16).to_be_bytes());
                    }
                }
            }
            match self {
                Cbor::Int(i) if *i >= 0 => head(out, 0, *i as usize),
                Cbor::Int(i) => head(out, 1, (-1 - *i) as usize),
                Cbor::Bytes(b) => {
                    head(out, 2, b.len());
                    out.extend(b);
                }
                Cbor::Text(t) => {
                    head(out, 3, t.len());
                    out.extend(t.as_bytes());
                }
                Cbor::Map(m) => {
                    head(out, 5, m.len());
                    for (k, v) in m {
                        k.encode(out);
                        v.encode(out);
                    }
                }
            }
        }
    }

    /// Base64url ohne Auffüllen, wie WebAuthn es nimmt
    pub(crate) fn b64u(data: &[u8]) -> String {
        const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
            for i in 0..=chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        out
    }

    /// Ganzzahl in DER (für die ECDSA-Signatur)
    fn der_int(bytes: &[u8]) -> Vec<u8> {
        let mut v: Vec<u8> = bytes.iter().copied().skip_while(|b| *b == 0).collect();
        if v.first().is_none_or(|b| b & 0x80 != 0) {
            v.insert(0, 0);
        }
        let mut out = vec![2, v.len() as u8];
        out.extend(v);
        out
    }

    pub(crate) struct SoftPasskey {
        origin: String,
        key: p256::ecdsa::SigningKey,
        pub(crate) cred_id: Vec<u8>,
        counter: u32,
        user_handle: Value,
    }

    impl SoftPasskey {
        /// `seed` macht Schlüssel und Kennung reproduzierbar; verschiedene Passkeys brauchen
        /// verschiedene Werte
        pub(crate) fn new(origin: &str, seed: u8) -> Self {
            Self {
                origin: origin.to_string(),
                key: p256::ecdsa::SigningKey::from_slice(&[seed; 32]).unwrap(),
                cred_id: vec![seed; 16],
                counter: 0,
                user_handle: Value::Null,
            }
        }

        fn client_data(&self, kind: &str, challenge: &Value) -> Vec<u8> {
            serde_json::to_vec(&json!({ "type": kind, "challenge": challenge,
                "origin": self.origin, "crossOrigin": false }))
            .unwrap()
        }

        /// Antwort auf die Optionen zum Einrichten (`/me/passkeys/start`)
        pub(crate) fn create(&mut self, options: &Value) -> Value {
            let p = &options["publicKey"];
            self.user_handle = p["user"]["id"].clone();
            let point = self.key.verifying_key().to_sec1_point(false);
            let xy = point.as_bytes();
            let cose = Cbor::Map(vec![
                (Cbor::Int(1), Cbor::Int(2)),
                (Cbor::Int(3), Cbor::Int(-7)),
                (Cbor::Int(-1), Cbor::Int(1)),
                (Cbor::Int(-2), Cbor::Bytes(xy[1..33].to_vec())),
                (Cbor::Int(-3), Cbor::Bytes(xy[33..65].to_vec())),
            ]);
            let rp_id = p["rp"]["id"].as_str().unwrap();
            let mut auth_data = Sha256::digest(rp_id.as_bytes()).to_vec();
            auth_data.push(0x45); // UP, UV, AT
            auth_data.extend(0u32.to_be_bytes());
            auth_data.extend([0u8; 16]);
            auth_data.extend((self.cred_id.len() as u16).to_be_bytes());
            auth_data.extend(&self.cred_id);
            cose.encode(&mut auth_data);
            let mut attestation = Vec::new();
            Cbor::Map(vec![
                (Cbor::Text("fmt"), Cbor::Text("none")),
                (Cbor::Text("attStmt"), Cbor::Map(vec![])),
                (Cbor::Text("authData"), Cbor::Bytes(auth_data)),
            ])
            .encode(&mut attestation);
            let id = b64u(&self.cred_id);
            json!({ "id": id, "rawId": id, "type": "public-key", "extensions": {},
                "response": { "attestationObject": b64u(&attestation),
                    "clientDataJSON": b64u(&self.client_data("webauthn.create", &p["challenge"])) } })
        }

        /// Antwort auf die Optionen einer Anmeldung oder Bestätigung; mit `tamper` passt die
        /// Signatur nicht mehr zu den Daten
        pub(crate) fn get(&mut self, options: &Value, tamper: bool) -> Value {
            use p256::ecdsa::signature::Signer;
            let p = &options["publicKey"];
            self.counter += 1;
            let rp_id = p["rpId"].as_str().unwrap();
            let mut auth_data = Sha256::digest(rp_id.as_bytes()).to_vec();
            auth_data.push(0x05); // UP, UV
            auth_data.extend(self.counter.to_be_bytes());
            let client_data = self.client_data("webauthn.get", &p["challenge"]);
            let mut signed = auth_data.clone();
            signed.extend(Sha256::digest(&client_data));
            let signature: p256::ecdsa::Signature = self.key.sign(&signed);
            let (r, s) = signature.split_bytes();
            let mut body = der_int(&r);
            body.extend(der_int(&s));
            let mut der = vec![0x30, body.len() as u8];
            der.extend(body);
            if tamper {
                *auth_data.last_mut().unwrap() ^= 1;
            }
            let id = b64u(&self.cred_id);
            json!({ "id": id, "rawId": id, "type": "public-key", "extensions": {},
                "response": { "authenticatorData": b64u(&auth_data),
                    "clientDataJSON": b64u(&client_data), "signature": b64u(&der),
                    "userHandle": self.user_handle } })
        }
    }

    fn registration(v: Value) -> RegisterPublicKeyCredential {
        serde_json::from_value(v).unwrap()
    }

    fn assertion(v: Value) -> PublicKeyCredential {
        serde_json::from_value(v).unwrap()
    }

    /// Code der Authenticator-App zum Zeitschritt `step`, für Tests über die API
    pub(crate) fn totp_code(secret: &str, step: i64) -> String {
        let auth = Auth::new(&UiConfig::default(), false).unwrap();
        code_at(&auth, secret, step as u64 * TOTP_STEP)
    }
}
