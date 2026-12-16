//! Benutzer, Gruppen und Rollen.
//!
//! Die Rollen bauen aufeinander auf: Ein Lecturer hat alle Rechte eines Users, ein Administrator
//! alle Rechte eines Lecturers. Die Rechteregeln liegen hier, damit Kommandozeile und später das
//! Webfrontend dieselben nutzen.
//!
//! Gruppenmitglieder werden über den Benutzernamen eingetragen. So kann ein Lecturer auch
//! Personen aufnehmen, die noch kein Konto haben; sie sind Mitglied, sobald sie sich registrieren.

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};

use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::{
    db::{Db, now},
    quota::Quota,
    service::forbidden,
};

/// Eine Sitzung der Verwaltungs-API. Später erzeugt sie die Anmeldung im Webfrontend; bis dahin
/// legt man sie auf der Kommandozeile an.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Session {
    pub id: i64,
    pub prefix: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub revoked: bool,
    pub note: String,
}

/// Benutzernamen gelten ohne Rücksicht auf Groß- und Kleinschreibung, wie in einem LDAP-
/// Verzeichnis üblich; gespeichert und verglichen wird die kleingeschriebene Form.
pub fn normalize_username(username: &str) -> String {
    username.trim().to_lowercase()
}

pub fn hash_password(password: &str) -> Result<String> {
    use argon2::password_hash::{PasswordHasher, SaltString};
    let mut salt = [0u8; 16];
    rand::rng().fill_bytes(&mut salt);
    let salt = SaltString::encode_b64(&salt)
        .map_err(|e| anyhow::anyhow!(crate::l!("Salz: {e}", "salt: {e}")))?;
    let hash = argon2::Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!(crate::l!("Passwort-Hash: {e}", "password hash: {e}")))?;
    Ok(hash.to_string())
}

fn password_matches(password: &str, stored: &str) -> bool {
    use argon2::password_hash::{PasswordHash, PasswordVerifier};
    PasswordHash::new(stored).is_ok_and(|h| {
        argon2::Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

/// So lange gilt die Sitzung, in der man bei der Registrierung die Anmeldung einrichtet
pub const ENROLLMENT_SECS: i64 = 3600;

/// So lange gilt der Link, mit dem man eine lokale Registrierung bestätigt
pub const REGISTRATION_SECS: i64 = 24 * 3600;

fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Lecturer,
    Admin,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Lecturer => "lecturer",
            Role::Admin => "admin",
        }
    }

    /// Name der Rolle in der aktuellen Sprache
    pub fn label(self) -> String {
        crate::tr!(&format!("role.{}", self.as_str()))
    }

    pub fn parse(s: &str) -> Result<Role> {
        match s {
            "user" => Ok(Role::User),
            "lecturer" => Ok(Role::Lecturer),
            "admin" => Ok(Role::Admin),
            _ => bail!(crate::tr!("err.unknown_role", s = format!("{s:?}"))),
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub email: Option<String>,
    pub role: Role,
    /// Laut Verzeichnis (LDAP) vorhanden; deaktivierte Konten werden abgewiesen
    pub active: bool,
    /// Von einem Administrator gesperrt
    pub blocked: bool,
    /// Lecturer: darf uncensored Kontingente und eigene uncensored Keys anlegen
    pub uncensored: bool,
    /// Woher das Konto stammt: "ldap" (Verzeichnis) oder "local"
    pub source: String,
}

impl User {
    /// Siehe [`Actor::may_grant_uncensored`]
    pub fn may_grant_uncensored(&self) -> bool {
        self.role == Role::Admin || (self.role == Role::Lecturer && self.uncensored)
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Group {
    pub id: i64,
    pub name: String,
    /// Lecturer, der die Gruppe angelegt hat
    pub owner_id: Option<i64>,
}

/// Wer handelt
#[derive(Clone, Debug)]
pub enum Actor {
    /// Betreiber auf dem Server (Kommandozeile ohne --as): alle Rechte
    System,
    User(User),
}

impl Actor {
    pub fn name(&self) -> &str {
        match self {
            Actor::System => "system",
            Actor::User(u) => &u.username,
        }
    }

    pub fn role(&self) -> Role {
        match self {
            Actor::System => Role::Admin,
            Actor::User(u) => u.role,
        }
    }

    pub fn user_id(&self) -> Option<i64> {
        match self {
            Actor::System => None,
            Actor::User(u) => Some(u.id),
        }
    }

    pub fn require(&self, role: Role) -> Result<()> {
        if self.role() < role {
            return Err(forbidden(crate::tr!(
                "err.role_needed",
                need = role.label(),
                name = self.name(),
                has = self.role().label()
            )));
        }
        Ok(())
    }

    /// Gruppen und Kontingente verwalten Administratoren und der Lecturer, dem sie gehören.
    pub fn may_manage(&self, owner: Option<i64>) -> bool {
        match self.role() {
            Role::Admin => true,
            Role::Lecturer => owner.is_some() && owner == self.user_id(),
            Role::User => false,
        }
    }

    /// Keys widerrufen (und sehen) dürfen der Inhaber, Lecturer die Keys, die gegen ihre
    /// Kontingente laufen, und Administratoren alle Keys von Usern und Lecturern.
    /// `key_owner` ist Inhaber samt Rolle, `quota_owner` der Lecturer des Kontingents.
    pub fn may_revoke(&self, key_owner: Option<(i64, Role)>, quota_owner: Option<i64>) -> bool {
        let Actor::User(me) = self else { return true };
        if key_owner.is_some_and(|(id, _)| id == me.id) {
            return true;
        }
        if me.role == Role::Admin && key_owner.is_none_or(|(_, role)| role != Role::Admin) {
            return true;
        }
        me.role >= Role::Lecturer && quota_owner == Some(me.id)
    }

    /// Ein Kontingent nutzen darf, wem es zugeteilt ist (direkt oder über eine Gruppe), und wer es
    /// verwaltet. `groups` sind die Gruppen des Handelnden.
    pub fn may_use_quota(&self, q: &Quota, groups: &[i64]) -> bool {
        matches!(self, Actor::System)
            || (q.owner_id.is_some() && q.owner_id == self.user_id())
            || (q.user_id.is_some() && q.user_id == self.user_id())
            || q.group_id.is_some_and(|g| groups.contains(&g))
    }

    /// Sehen darf ein Kontingent, wer es nutzen oder verwalten darf; Administratoren also alle.
    pub fn may_see_quota(&self, q: &Quota, groups: &[i64]) -> bool {
        self.may_manage(q.owner_id) || self.may_use_quota(q, groups)
    }

    /// Uncensored Kontingente und eigene uncensored Keys ohne fremdes Kontingent legen
    /// Administratoren an und Lecturer, denen ein Administrator das erlaubt hat.
    pub fn may_grant_uncensored(&self) -> bool {
        match self {
            Actor::System => true,
            Actor::User(u) => u.may_grant_uncensored(),
        }
    }

    /// Keys mit Kontingent darf jeder für seine Kontingente anlegen, Keys ohne Kontingent nur
    /// Lecturer und Administratoren, Super-Keys nur Administratoren.
    pub fn check_new_key(
        &self,
        is_super: bool,
        quota: Option<&Quota>,
        groups: &[i64],
    ) -> Result<()> {
        if is_super {
            return self
                .require(Role::Admin)
                .context(crate::tr!("err.super_admin"));
        }
        match quota {
            None => self
                .require(Role::Lecturer)
                .context(crate::tr!("err.no_quota_lecturer")),
            Some(q) if self.may_use_quota(q, groups) => Ok(()),
            Some(q) => Err(forbidden(crate::tr!(
                "err.quota_not_assigned",
                quota = q.name,
                name = self.name()
            ))),
        }
    }
}

type UserRow = (
    i64,
    String,
    Option<String>,
    String,
    bool,
    bool,
    bool,
    String,
);

fn user_from_row(r: &rusqlite::Row) -> rusqlite::Result<UserRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
    ))
}

fn to_user(row: UserRow) -> Result<User> {
    let (id, username, email, role, active, blocked, uncensored, source) = row;
    Ok(User {
        id,
        username,
        email,
        role: Role::parse(&role)?,
        active,
        blocked,
        uncensored,
        source,
    })
}

/// Akteur des LDAP-Abgleichs im Audit-Log
pub const LDAP_ACTOR: &str = "ldap";

const USER_COLUMNS: &str = "id, username, email, role, active, blocked, uncensored, source";

/// Längster Benutzername bei der lokalen Registrierung
pub const MAX_USERNAME: usize = 64;

/// Benutzername für die lokale Registrierung: Kleinbuchstaben, Ziffern, Punkt, Binde- und
/// Unterstrich, am Anfang ein Buchstabe oder eine Ziffer
pub fn valid_local_username(username: &str) -> bool {
    let mut chars = username.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || ".-_".contains(c))
        && username.len() <= MAX_USERNAME
}

/// Namen, die im Audit-Log schon etwas anderes bedeuten. Auskunft und Löschung nach DSGVO
/// finden Einträge einer Person, weil ihr Name als ganzes Wort darin steht; ein Konto namens
/// `system` bekäme so alle Einträge des Betreibers, die Löschung von `key` machte aus jedem
/// „key“ im Log „[gelöschte Person]“. Gilt für neue Konten, die nicht aus dem Verzeichnis kommen.
const RESERVED_USERNAMES: &[&str] = &[
    // Akteure
    "system",
    "scheduler",
    "cli",
    "ldap",
    "ldap-abgleich",
    "root",
    // Wörter des Logs, englisch und deutsch
    "key",
    "keys",
    "quota",
    "quotas",
    "group",
    "groups",
    "user",
    "users",
    "lecturer",
    "session",
    "sessions",
    "model",
    "models",
    "node",
    "nodes",
    "pool",
    "password",
    "passkey",
    "passkeys",
    "totp",
    "app",
    "recording",
    "recordings",
    "schedule",
    "mail",
    "email",
    "audit",
    "log",
    "name",
    "method",
    "entry",
    "uncensored",
    "registration",
    "deleted",
    "maintenance",
    "super",
    "for",
    "and",
    "the",
    "with",
    "from",
    "gruppe",
    "gruppen",
    "kontingent",
    "kontingente",
    "sitzung",
    "sitzungen",
    "modell",
    "modelle",
    "rechner",
    "passwort",
    "benutzer",
    "nutzer",
    "aufzeichnung",
    "aufzeichnungen",
    "zeitplan",
    "wartung",
    "registrierung",
    "eintrag",
    "anmeldung",
    "person",
    "und",
    "mit",
    "von",
    "für",
];

/// Ob ein neuer lokaler Benutzername vergeben werden darf: kein reserviertes Wort, mindestens
/// drei Zeichen und ein Buchstabe (`5` stünde sonst in jedem „#5“).
pub fn reserved_username(username: &str) -> bool {
    username.chars().count() < 3
        || !username.chars().any(|c| c.is_alphabetic())
        || RESERVED_USERNAMES.contains(&username)
}

/// Grobe Prüfung einer E-Mail-Adresse; ob sie stimmt, zeigt erst die Bestätigung per Mail
pub fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.rsplit_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && email.len() <= 254
        && !email.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl Db {
    /// Der erste Administrator steht in der Konfiguration und wird beim Start angelegt.
    /// Macht den Benutzer aus der Konfiguration zum Administrator. Seine Rolle lässt sich danach
    /// nicht mehr ändern und er lässt sich nicht sperren; so kommt man immer in den Proxy.
    pub fn ensure_admin(&self, username: &str) -> Result<()> {
        let username = &normalize_username(username);
        let _ = self.config_admin.set(username.to_string());
        match self.user_by_name(username)? {
            Some(u) if u.role == Role::Admin => Ok(()),
            Some(_) => self.set_role("system", username, Role::Admin),
            None => self
                .create_user("system", username, None, Role::Admin)
                .map(|_| ()),
        }
    }

    /// Legt ein Konto an. Mit LDAP geschieht das bei der Registrierung; bis dahin legt es ein
    /// Administrator an.
    pub fn create_user(
        &self,
        actor: &str,
        username: &str,
        email: Option<&str>,
        role: Role,
    ) -> Result<i64> {
        let username = &normalize_username(username);
        if username.is_empty() || username.contains(char::is_whitespace) {
            bail!(crate::tr!(
                "err.bad_username",
                username = format!("{username:?}")
            ));
        }
        let conn = self.conn();
        conn.execute(
            "INSERT INTO users (username, email, role, active, blocked, created_at) VALUES (?1, ?2, ?3, 1, 0, ?4)",
            params![username, email, role.as_str(), now()],
        )
        .with_context(|| crate::tr!("err.create_user", username = username))?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.audit(
            actor,
            "user.create",
            &crate::l!(
                "{username} als {} angelegt",
                "{username} created as {}",
                role.label()
            ),
        )?;
        Ok(id)
    }

    pub fn user_by_name(&self, username: &str) -> Result<Option<User>> {
        let row = self
            .conn()
            .query_row(
                &format!("SELECT {USER_COLUMNS} FROM users WHERE username = ?1"),
                params![normalize_username(username)],
                user_from_row,
            )
            .optional()?;
        row.map(to_user).transpose()
    }

    pub fn user(&self, id: i64) -> Result<Option<User>> {
        let row = self
            .conn()
            .query_row(
                &format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"),
                params![id],
                user_from_row,
            )
            .optional()?;
        row.map(to_user).transpose()
    }

    pub fn list_users(&self) -> Result<Vec<User>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {USER_COLUMNS} FROM users ORDER BY username"
        ))?;
        let rows: Vec<_> = stmt
            .query_map([], user_from_row)?
            .collect::<Result<_, _>>()?;
        rows.into_iter().map(to_user).collect()
    }

    fn existing_user(&self, username: &str) -> Result<User> {
        self.user_by_name(username)?
            .with_context(|| crate::tr!("err.no_user_name", username = username))
    }

    fn admins_left_without(&self, user: &User) -> Result<bool> {
        let others: i64 = self.conn().query_row(
            "SELECT count(*) FROM users WHERE role = 'admin' AND blocked = 0 AND active = 1 AND id != ?1",
            params![user.id],
            |r| r.get(0),
        )?;
        Ok(others > 0)
    }

    fn refuse_config_admin(&self, username: &str) -> Result<()> {
        if self.is_config_admin(username) {
            bail!(crate::tr!("err.first_admin", username = username));
        }
        Ok(())
    }

    /// Ob der Benutzername das Administratorkonto aus der Konfiguration (`first_admin`) ist
    pub fn is_config_admin(&self, username: &str) -> bool {
        self.config_admin
            .get()
            .is_some_and(|a| *a == normalize_username(username))
    }

    pub fn set_role(&self, actor: &str, username: &str, role: Role) -> Result<()> {
        let user = self.existing_user(username)?;
        if role != Role::Admin {
            self.refuse_config_admin(username)?;
        }
        if user.role == Role::Admin && role != Role::Admin && !self.admins_left_without(&user)? {
            bail!(crate::tr!("err.last_admin", username = username));
        }
        // Die Erlaubnis für uncensored Modelle gehört zur Rolle Lecturer und verfällt beim
        // Wechsel; sonst kehrte sie mit einer späteren Rückkehr zur Rolle unbemerkt zurück
        let dropped = user.uncensored && role != user.role;
        let conn = self.conn();
        conn.execute(
            "UPDATE users SET role = ?1, uncensored = uncensored AND ?3 WHERE id = ?2",
            params![role.as_str(), user.id, role == user.role],
        )?;
        // Super-Keys legen nur Administratoren an; wer die Rolle verliert, verliert sie auch,
        // sonst dürfte er mit ihnen weiter alles
        let revoked = if user.role == Role::Admin && role != Role::Admin {
            conn.execute(
                "UPDATE api_keys SET revoked_at = ?2
                 WHERE user_id = ?1 AND is_super = 1 AND revoked_at IS NULL",
                params![user.id, now()],
            )?
        } else {
            0
        };
        drop(conn);
        let mut note = String::new();
        if dropped {
            note.push_str(&crate::l!(
                "; Erlaubnis für uncensored Modelle entfällt",
                "; permission for uncensored models dropped"
            ));
        }
        if revoked > 0 {
            note.push_str(&crate::l!(
                "; {revoked} Super-Keys widerrufen",
                "; {revoked} super keys revoked"
            ));
        }
        self.audit(
            actor,
            "user.role",
            &format!("{username}: {} → {}{note}", user.role.label(), role.label()),
        )
    }

    /// Sperren durch einen Administrator
    pub fn set_blocked(&self, actor: &str, username: &str, blocked: bool) -> Result<()> {
        let user = self.existing_user(username)?;
        if blocked {
            self.refuse_config_admin(username)?;
        }
        if blocked && user.role == Role::Admin && !self.admins_left_without(&user)? {
            bail!(crate::tr!("err.last_admin", username = username));
        }
        self.conn().execute(
            "UPDATE users SET blocked = ?1 WHERE id = ?2",
            params![blocked, user.id],
        )?;
        let action = if blocked {
            "user.block"
        } else {
            "user.unblock"
        };
        self.audit(actor, action, username)
    }

    /// Deaktivieren, wenn das Konto im Verzeichnis fehlt (LDAP-Abgleich), oder
    /// durch einen Administrator. Deaktivieren schließt genauso hart aus wie Sperren —
    /// Anmeldung, Sitzungen und Keys scheitern an den Flags — also gelten dieselben Schutz-
    /// prüfungen wie bei set_blocked; Reaktivieren ist jederzeit möglich.
    pub fn set_active(&self, actor: &str, username: &str, active: bool) -> Result<()> {
        let user = self.existing_user(username)?;
        if !active {
            self.refuse_config_admin(username)?;
            if user.role == Role::Admin && !self.admins_left_without(&user)? {
                bail!(crate::tr!("err.last_admin", username = username));
            }
        }
        // Eine Entscheidung von Hand gilt; der LDAP-Abgleich ändert sie nicht mehr
        self.conn().execute(
            "UPDATE users SET active = ?1, ldap_deactivated = 0 WHERE id = ?2",
            params![active, user.id],
        )?;
        let action = if active {
            "user.activate"
        } else {
            "user.deactivate"
        };
        self.audit(actor, action, username)
    }

    /// Aktiviert oder deaktiviert ein Konto für den LDAP-Abgleich und merkt sich das: Nur
    /// Konten, die er selbst deaktiviert hat, aktiviert er wieder.
    pub fn set_active_by_directory(&self, username: &str, active: bool) -> Result<()> {
        self.conn().execute(
            "UPDATE users SET active = ?1, ldap_deactivated = ?2 WHERE username = ?3",
            params![active, !active, username],
        )?;
        let action = if active {
            "user.activate"
        } else {
            "user.deactivate"
        };
        self.audit(LDAP_ACTOR, action, username)
    }

    /// Konten, die der LDAP-Abgleich deaktiviert hat
    pub fn deactivated_by_directory(&self) -> Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT username FROM users WHERE active = 0 AND ldap_deactivated = 1 ORDER BY username",
        )?;
        let names = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(names)
    }

    pub fn create_group(&self, actor: &str, name: &str, owner_id: Option<i64>) -> Result<i64> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO groups (name, owner_id, created_at) VALUES (?1, ?2, ?3)",
            params![name, owner_id, now()],
        )
        .with_context(|| crate::tr!("err.create_group", name = name))?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.audit(
            actor,
            "group.create",
            &crate::l!("Gruppe {name} (#{id})", "group {name} (#{id})"),
        )?;
        Ok(id)
    }

    pub fn group_by_name(&self, name: &str) -> Result<Option<Group>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id, name, owner_id FROM groups WHERE name = ?1",
                params![name],
                |r| {
                    Ok(Group {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        owner_id: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn group(&self, id: i64) -> Result<Option<Group>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id, name, owner_id FROM groups WHERE id = ?1",
                params![id],
                |r| {
                    Ok(Group {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        owner_id: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn list_groups(&self) -> Result<Vec<Group>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT id, name, owner_id FROM groups ORDER BY name")?;
        let groups = stmt
            .query_map([], |r| {
                Ok(Group {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    owner_id: r.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(groups)
    }

    /// Nur eine Gruppe ohne zugeteilte Kontingente kann gelöscht werden.
    pub fn delete_group(&self, actor: &str, group: &Group) -> Result<()> {
        let conn = self.conn();
        let quotas: i64 = conn.query_row(
            "SELECT count(*) FROM quotas WHERE group_id = ?1",
            params![group.id],
            |r| r.get(0),
        )?;
        if quotas > 0 {
            bail!(
                "{}",
                crate::tr!("err.group_has_quotas", group = group.name, quotas = quotas)
            );
        }
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM group_members WHERE group_id = ?1",
            params![group.id],
        )?;
        // Sonst erbte eine neue Gruppe mit derselben ID die exklusive Nutzung
        crate::gdpr::remove_from_exclusive(&tx, &[("groups", vec![group.id])])?;
        tx.execute("DELETE FROM groups WHERE id = ?1", params![group.id])?;
        tx.commit()?;
        drop(conn);
        self.audit(
            actor,
            "group.delete",
            &crate::l!("Gruppe {}", "group {}", group.name),
        )
    }

    pub fn add_member(&self, actor: &str, group: &Group, username: &str) -> Result<bool> {
        let username = &normalize_username(username);
        let added = self.conn().execute(
            "INSERT OR IGNORE INTO group_members (group_id, username, added_at) VALUES (?1, ?2, ?3)",
            params![group.id, username, now()],
        )? > 0;
        if added {
            self.audit(
                actor,
                "group.add",
                &crate::l!(
                    "{username} in Gruppe {}",
                    "{username} added to group {}",
                    group.name
                ),
            )?;
        }
        Ok(added)
    }

    pub fn remove_member(&self, actor: &str, group: &Group, username: &str) -> Result<bool> {
        let username = &normalize_username(username);
        let removed = self.conn().execute(
            "DELETE FROM group_members WHERE group_id = ?1 AND username = ?2",
            params![group.id, username],
        )? > 0;
        if removed {
            self.audit(
                actor,
                "group.remove",
                &crate::l!(
                    "{username} aus Gruppe {}",
                    "{username} removed from group {}",
                    group.name
                ),
            )?;
        }
        Ok(removed)
    }

    /// Mitglieder mit ihrem Konto, falls sie schon eines haben
    pub fn members(&self, group: &Group) -> Result<Vec<(String, Option<User>)>> {
        let names: Vec<String> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT username FROM group_members WHERE group_id = ?1 ORDER BY username",
            )?;
            stmt.query_map(params![group.id], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        names
            .into_iter()
            .map(|n| Ok((n.clone(), self.user_by_name(&n)?)))
            .collect()
    }

    /// Herkunft des Kontos festhalten: "ldap", sobald es im Verzeichnis gefunden wurde
    pub fn set_source(&self, username: &str, source: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE users SET source = ?2 WHERE username = ?1",
            params![normalize_username(username), source],
        )?;
        Ok(())
    }

    /// Ob das Konto ein eigenes Passwort in der Datenbank hat. Dann prüft der Proxy es selbst,
    /// sonst (mit Verzeichnis) das LDAP.
    pub fn has_password(&self, user: &User) -> Result<bool> {
        Ok(self.conn().query_row(
            "SELECT password_hash IS NOT NULL FROM users WHERE id = ?1",
            params![user.id],
            |r| r.get(0),
        )?)
    }

    /// Der Administrator aus der Konfiguration, solange er sich noch nicht registriert hat.
    /// Bis dahin darf sich nur er lokal registrieren.
    pub fn first_admin_unregistered(&self) -> Result<Option<String>> {
        let Some(admin) = self.config_admin.get() else {
            return Ok(None);
        };
        let open: Option<bool> = self
            .conn()
            .query_row(
                "SELECT password_hash IS NULL AND registered_at IS NULL FROM users WHERE username = ?1",
                params![admin],
                |r| r.get(0),
            )
            .optional()?;
        Ok(open.unwrap_or(true).then(|| admin.clone()))
    }

    /// Prüft eine lokale Registrierung. Ein Benutzername ist frei, wenn es kein Konto gibt oder
    /// nur eines, das noch nie benutzt wurde: first_admin oder ein von einem Administrator vorab
    /// angelegtes mit Adresse, die dann passen muss. Jede Adresse gehört zu
    /// höchstens einem Konto. Gibt das vorhandene Konto zurück, das die Registrierung übernimmt.
    pub fn check_registration(&self, username: &str, email: &str) -> Result<Option<User>> {
        let username = normalize_username(username);
        if !valid_local_username(&username) {
            return Err(crate::service::invalid(crate::tr!("err.username_rule")));
        }
        // first_admin steht in der Konfiguration; der Betreiber hat ihn gewählt
        let first_admin = self.config_admin.get().is_some_and(|a| *a == username);
        if reserved_username(&username) && !first_admin {
            return Err(crate::service::invalid(crate::tr!(
                "err.username_reserved",
                name = username
            )));
        }
        if !valid_email(email) {
            return Err(crate::service::invalid(crate::tr!("err.email_invalid")));
        }
        if let Some(admin) = self.first_admin_unregistered()?
            && admin != username
        {
            return Err(forbidden(crate::tr!("err.first_admin_first")));
        }
        let existing = self.user_by_name(&username)?;
        let taken = || crate::service::invalid(crate::tr!("err.username_taken"));
        if let Some(u) = &existing {
            let unused: bool = self.conn().query_row(
                "SELECT password_hash IS NULL AND registered_at IS NULL
                        AND NOT EXISTS (SELECT 1 FROM passkeys WHERE user_id = ?1)
                        AND NOT EXISTS (SELECT 1 FROM totp WHERE user_id = ?1 AND confirmed = 1)
                 FROM users WHERE id = ?1",
                params![u.id],
                |r| r.get(0),
            )?;
            // Ohne hinterlegte Adresse gäbe es keinen Nachweis, dass hier die gemeinte Person
            // kommt: das Konto bekäme samt Rolle, wer den Namen zuerst eintippt. Ausnahme ist
            // first_admin, dessen Ersteinrichtung SECURITY.md beschreibt.
            let first_admin = self.config_admin.get().is_some_and(|a| *a == username);
            let mail_fits = match u.email.as_deref() {
                Some(e) => e.eq_ignore_ascii_case(email),
                None => first_admin,
            };
            if !unused || !u.active || u.blocked || !mail_fits {
                return Err(taken());
            }
        }
        let other: bool = self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM users WHERE lower(email) = lower(?1) AND username != ?2)",
            params![email, username],
            |r| r.get(0),
        )?;
        if other {
            return Err(crate::service::invalid(crate::tr!("err.email_taken")));
        }
        Ok(existing)
    }

    /// Lokale Registrierung, die auf die Bestätigung per Mail wartet. Gibt das Token für den
    /// Link zurück; gespeichert ist nur sein Hash. Abgelaufene fallen dabei weg.
    pub fn pending_registration(
        &self,
        username: &str,
        email: &str,
        password_hash: &str,
    ) -> Result<String> {
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        let token = hex::encode(bytes);
        let t = now();
        let conn = self.conn();
        conn.execute(
            "DELETE FROM registrations WHERE expires_at < ?1",
            params![t],
        )?;
        conn.execute(
            "INSERT INTO registrations (username, email, password_hash, token_hash, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                normalize_username(username),
                email,
                password_hash,
                hash_token(&token),
                t,
                t + REGISTRATION_SECS
            ],
        )?;
        Ok(token)
    }

    /// Löst den Link aus der Bestätigungsmail ein: Benutzername, Adresse und Hash des Passworts.
    /// Jeder Link gilt einmal. Das Passwort aus der Registrierung muss noch einmal kommen: Sonst
    /// könnte jemand unter Name und Adresse einer anderen Person eine Registrierung mit seinem
    /// Passwort anstoßen, und wer den Link in seiner Mail öffnet, schlösse sie für ihn ab. Mit
    /// falschem Passwort bleibt der Link gültig.
    pub fn take_registration(
        &self,
        token: &str,
        password: &str,
    ) -> Result<Option<(String, String, String)>> {
        let token_hash = hash_token(token.trim());
        let conn = self.conn();
        let found: Option<(String, String, String)> = conn
            .query_row(
                "SELECT username, email, password_hash FROM registrations
                 WHERE token_hash = ?1 AND expires_at > ?2",
                params![token_hash, now()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some(found) = found else {
            let _ = hash_password(password);
            return Ok(None);
        };
        if !password_matches(password, &found.2) {
            return Ok(None);
        }
        let taken = conn.execute(
            "DELETE FROM registrations WHERE token_hash = ?1",
            params![token_hash],
        )?;
        Ok((taken == 1).then_some(found))
    }

    /// Lokale Registrierung: legt das Konto an (Rolle User) oder übernimmt ein unbenutztes,
    /// siehe [`Db::check_registration`]. `password_hash` kommt aus [`hash_password`].
    pub fn register_local(&self, username: &str, email: &str, password_hash: &str) -> Result<User> {
        let username = normalize_username(username);
        let existing = self.check_registration(&username, email)?;
        let id = match existing {
            Some(u) => u.id,
            None => self.create_user(&username, &username, Some(email), Role::User)?,
        };
        self.conn().execute(
            "UPDATE users SET email = ?2, password_hash = ?3, source = 'local' WHERE id = ?1",
            params![id, email, password_hash],
        )?;
        self.audit(
            &username,
            "user.register",
            &crate::l!("Lokale Registrierung", "local registration"),
        )?;
        self.existing_user(&username)
    }

    /// Setzt das Passwort für die Anmeldung mit Passwort.
    pub fn set_password(&self, actor: &str, username: &str, password: &str) -> Result<()> {
        let user = self.existing_user(username)?;
        let hash = hash_password(password)?;
        self.conn().execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![hash, user.id],
        )?;
        self.audit(actor, "user.password", username)
    }

    /// Anmeldung über das Verzeichnis (LDAP). Beim ersten Mal wird das Konto angelegt
    /// (Registrierung, Rolle User); die E-Mail-Adresse kommt aus dem Verzeichnis. Ein deaktiviertes
    /// Konto bleibt deaktiviert, auch wenn die Person noch im Verzeichnis steht — es wieder zu
    /// aktivieren ist Sache eines Administrators. Gesperrte und deaktivierte werden abgewiesen.
    pub fn directory_login(&self, username: &str, email: Option<&str>) -> Result<Option<User>> {
        match self.user_by_name(username)? {
            None => {
                self.create_user(username, username, email, Role::User)?;
                self.audit(
                    username,
                    "user.register",
                    &crate::l!("Registrierung über LDAP", "registration through LDAP"),
                )?;
            }
            Some(u) => {
                // Hat der Abgleich das Konto deaktiviert, zeigt die gelungene Anmeldung am
                // Verzeichnis, dass es dort wieder steht
                if !u.active && self.deactivated_by_directory()?.contains(&u.username) {
                    self.set_active_by_directory(&u.username, true)?;
                }
                if email.is_some() && u.email.as_deref() != email {
                    self.conn().execute(
                        "UPDATE users SET email = ?1 WHERE id = ?2",
                        params![email, u.id],
                    )?;
                }
            }
        }
        self.set_source(username, "ldap")?;
        Ok(self
            .user_by_name(username)?
            .filter(|u| u.active && !u.blocked))
    }

    /// Prüft Benutzername und Passwort aus der Datenbank; gesperrte und deaktivierte Benutzer
    /// werden abgewiesen.
    pub fn check_password(&self, username: &str, password: &str) -> Result<Option<User>> {
        let stored: Option<Option<String>> = self
            .conn()
            .query_row(
                "SELECT password_hash FROM users WHERE username = ?1",
                params![normalize_username(username)],
                |r| r.get(0),
            )
            .optional()?;
        let Some(Some(stored)) = stored else {
            // Gleich lange rechnen, ob es den Benutzer gibt oder nicht
            let _ = hash_password(password);
            return Ok(None);
        };
        if !password_matches(password, &stored) {
            return Ok(None);
        }
        Ok(self
            .user_by_name(username)?
            .filter(|u| u.active && !u.blocked))
    }

    /// ID der Sitzung zu einem Token, etwa zum Abmelden
    pub fn session_id(&self, token: &str) -> Result<Option<i64>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id FROM sessions WHERE token_hash = ?1",
                params![hash_token(token)],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Legt eine Sitzung an und gibt ihr Token im Klartext zurück; gespeichert wird nur der Hash.
    pub fn create_session(&self, user: &User, days: u32, note: &str) -> Result<(i64, String)> {
        let mut bytes = [0u8; 24];
        rand::rng().fill_bytes(&mut bytes);
        let token = format!("omega-session-{}", hex::encode(bytes));
        let t = now();
        let conn = self.conn();
        conn.execute(
            "INSERT INTO sessions (user_id, token_hash, prefix, created_at, expires_at, note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                user.id,
                hash_token(&token),
                &token[..22],
                t,
                t + i64::from(days) * 86_400,
                note
            ],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.audit(
            &user.username,
            "session.create",
            &crate::l!(
                "Sitzung #{id}, gültig {days} Tage ({note})",
                "session #{id}, valid for {days} days ({note})"
            ),
        )?;
        Ok((id, token))
    }

    /// Sitzung bei der Registrierung: gilt eine Stunde und erlaubt nur das Einrichten der Anmeldung
    pub fn start_enrollment(&self, session_id: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE sessions SET enrolling = 1, expires_at = ?2 WHERE id = ?1",
            params![session_id, now() + ENROLLMENT_SECS],
        )?;
        Ok(())
    }

    /// Registrierung abgeschlossen: aus der Sitzung wird eine gewöhnliche
    pub fn finish_enrollment(&self, token: &str, days: u32) -> Result<()> {
        self.conn().execute(
            "UPDATE sessions SET enrolling = 0, expires_at = ?2 WHERE token_hash = ?1",
            params![hash_token(token), now() + i64::from(days) * 86_400],
        )?;
        Ok(())
    }

    /// Vermerkt die abgeschlossene Registrierung; `true` nur beim ersten Mal
    pub fn mark_registered(&self, user: &User) -> Result<bool> {
        Ok(self.conn().execute(
            "UPDATE users SET registered_at = ?2 WHERE id = ?1 AND registered_at IS NULL",
            params![user.id, now()],
        )? == 1)
    }

    /// Darstellung der Oberfläche: "light" oder "dark" (Standard)
    pub fn theme(&self, user: &User) -> Result<&'static str> {
        let theme: Option<String> = self
            .read()
            .query_row(
                "SELECT theme FROM users WHERE id = ?1",
                params![user.id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(if theme.as_deref() == Some("light") {
            "light"
        } else {
            "dark"
        })
    }

    /// Setzt die Darstellung; der dunkle Standard wird als NULL gespeichert
    pub fn set_theme(&self, user: &User, light: bool) -> Result<()> {
        self.conn().execute(
            "UPDATE users SET theme = ?2 WHERE id = ?1",
            params![user.id, light.then_some("light")],
        )?;
        Ok(())
    }

    /// Selbst gewählte Sprache; None heißt die der Installation. Eine gespeicherte, die es nicht
    /// mehr gibt, zählt wie keine.
    pub fn language_setting(&self, user_id: i64) -> Result<Option<crate::i18n::Lang>> {
        let code: Option<String> = self
            .read()
            .query_row(
                "SELECT language FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(code.as_deref().and_then(crate::i18n::Lang::parse))
    }

    /// Sprache, in der jemand Oberfläche und Mails bekommt
    pub fn language(&self, user_id: i64) -> Result<crate::i18n::Lang> {
        Ok(self
            .language_setting(user_id)?
            .unwrap_or_else(crate::i18n::Lang::install))
    }

    /// Setzt die Sprache; None stellt auf die der Installation zurück
    pub fn set_language(&self, user: &User, lang: Option<crate::i18n::Lang>) -> Result<()> {
        self.conn().execute(
            "UPDATE users SET language = ?2 WHERE id = ?1",
            params![user.id, lang.map(|l| l.code())],
        )?;
        Ok(())
    }

    pub fn session_enrolling(&self, token: &str) -> Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT enrolling FROM sessions WHERE token_hash = ?1",
                params![hash_token(token)],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Benutzer einer gültigen Sitzung; gesperrte und deaktivierte Benutzer haben keine.
    pub fn session_user(&self, token: &str) -> Result<Option<User>> {
        let user_id: Option<i64> = self
            .conn()
            .query_row(
                "SELECT user_id FROM sessions WHERE token_hash = ?1 AND revoked_at IS NULL AND expires_at > ?2",
                params![hash_token(token), now()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match user_id {
            Some(id) => self.user(id)?.filter(|u| u.active && !u.blocked),
            None => None,
        })
    }

    pub fn sessions_of(&self, user: &User) -> Result<Vec<Session>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, prefix, created_at, expires_at, revoked_at IS NOT NULL, note FROM sessions
             WHERE user_id = ?1 ORDER BY id",
        )?;
        let list = stmt
            .query_map(params![user.id], |r| {
                Ok(Session {
                    id: r.get(0)?,
                    prefix: r.get(1)?,
                    created_at: r.get(2)?,
                    expires_at: r.get(3)?,
                    revoked: r.get(4)?,
                    note: r.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(list)
    }

    /// Widerruft alle Sitzungen der Person außer der mit `keep` (dem Token der aktuellen),
    /// etwa nachdem ein Gerät verloren ging. Liefert die Zahl der widerrufenen.
    pub fn revoke_other_sessions(&self, user: &User, keep: Option<&str>) -> Result<usize> {
        let keep = keep.map(hash_token).unwrap_or_default();
        let changed = self.conn().execute(
            "UPDATE sessions SET revoked_at = ?1
             WHERE user_id = ?2 AND revoked_at IS NULL AND token_hash != ?3",
            params![now(), user.id, keep],
        )?;
        if changed > 0 {
            self.audit(
                &user.username,
                "session.revoke",
                &crate::l!("{changed} Sitzungen beendet", "{changed} sessions ended"),
            )?;
        }
        Ok(changed)
    }

    pub fn revoke_session(&self, user: &User, id: i64) -> Result<bool> {
        let changed = self.conn().execute(
            "UPDATE sessions SET revoked_at = ?1 WHERE id = ?2 AND user_id = ?3 AND revoked_at IS NULL",
            params![now(), id, user.id],
        )?;
        if changed > 0 {
            self.audit(
                &user.username,
                "session.revoke",
                &crate::l!("Sitzung #{id}", "session #{id}"),
            )?;
        }
        Ok(changed > 0)
    }

    /// Gruppen, in denen der Benutzer Mitglied ist
    pub fn groups_of(&self, username: &str) -> Result<Vec<Group>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT g.id, g.name, g.owner_id FROM groups g JOIN group_members m ON m.group_id = g.id
             WHERE m.username = ?1 ORDER BY g.name",
        )?;
        let groups = stmt
            .query_map(params![normalize_username(username)], |r| {
                Ok(Group {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    owner_id: r.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(groups)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{quota::Limits, schedule::TimeSpec};

    fn user(id: i64, role: Role) -> Actor {
        Actor::User(User {
            id,
            username: format!("u{id}"),
            email: None,
            role,
            active: true,
            blocked: false,
            uncensored: false,
            source: "local".into(),
        })
    }

    fn quota(owner: i64, group: Option<i64>, user: Option<i64>) -> Quota {
        Quota {
            id: 1,
            name: "q".into(),
            time: TimeSpec::default(),
            models: None,
            tokens: Limits::default(),
            requests: Limits::default(),
            note: String::new(),
            owner_id: Some(owner),
            group_id: group,
            user_id: user,
            shared: false,
            uncensored: false,
            purpose: None,
        }
    }

    #[test]
    fn roles_build_on_each_other() {
        let (student, lecturer, admin) = (
            user(1, Role::User),
            user(2, Role::Lecturer),
            user(3, Role::Admin),
        );
        assert!(student.require(Role::User).is_ok());
        assert!(student.require(Role::Lecturer).is_err());
        assert!(lecturer.require(Role::User).is_ok());
        assert!(admin.require(Role::Lecturer).is_ok());
        assert!(Actor::System.require(Role::Admin).is_ok());
    }

    #[test]
    fn managing_groups_and_quotas() {
        let (lecturer, other, admin) = (
            user(2, Role::Lecturer),
            user(4, Role::Lecturer),
            user(3, Role::Admin),
        );
        assert!(lecturer.may_manage(Some(2)));
        assert!(!other.may_manage(Some(2)), "fremde Gruppe");
        assert!(admin.may_manage(Some(2)));
        assert!(
            !user(2, Role::User).may_manage(Some(2)),
            "User verwalten nichts, auch nach Herabstufung"
        );
        assert!(!lecturer.may_manage(None));
    }

    #[test]
    fn revoking_keys() {
        let (student, lecturer, admin) = (
            user(1, Role::User),
            user(2, Role::Lecturer),
            user(3, Role::Admin),
        );
        // eigener Key
        assert!(student.may_revoke(Some((1, Role::User)), None));
        assert!(!student.may_revoke(Some((5, Role::User)), None));
        // Lecturer: Keys gegen eigene Kontingente, nicht gegen fremde
        assert!(lecturer.may_revoke(Some((1, Role::User)), Some(2)));
        assert!(!lecturer.may_revoke(Some((1, Role::User)), Some(4)));
        // Administratoren: Keys von Usern und Lecturern, nicht von anderen Administratoren
        assert!(admin.may_revoke(Some((1, Role::User)), None));
        assert!(admin.may_revoke(Some((2, Role::Lecturer)), None));
        assert!(!admin.may_revoke(Some((6, Role::Admin)), None));
        assert!(
            admin.may_revoke(Some((3, Role::Admin)), None),
            "eigener Key"
        );
        assert!(admin.may_revoke(None, None), "Key ohne Inhaber");
        assert!(Actor::System.may_revoke(Some((6, Role::Admin)), None));
    }

    #[test]
    fn creating_keys() {
        let (student, lecturer, admin) = (
            user(1, Role::User),
            user(2, Role::Lecturer),
            user(3, Role::Admin),
        );
        let for_group = quota(2, Some(10), None);
        let for_student = quota(2, None, Some(1));
        // User: nur für zugeteilte Kontingente
        assert!(
            student
                .check_new_key(false, Some(&for_group), &[10])
                .is_ok()
        );
        assert!(
            student
                .check_new_key(false, Some(&for_group), &[11])
                .is_err(),
            "nicht Mitglied"
        );
        assert!(
            student
                .check_new_key(false, Some(&for_student), &[])
                .is_ok()
        );
        assert!(
            student.check_new_key(false, None, &[]).is_err(),
            "unbegrenzt nur ab Lecturer"
        );
        assert!(student.check_new_key(true, None, &[]).is_err());
        // Lecturer: unbegrenzt und eigene Kontingente, aber keine Super-Keys
        assert!(lecturer.check_new_key(false, None, &[]).is_ok());
        assert!(lecturer.check_new_key(false, Some(&for_group), &[]).is_ok());
        assert!(lecturer.check_new_key(true, None, &[]).is_err());
        assert!(admin.check_new_key(true, None, &[]).is_ok());
        // Administratoren verwalten fremde Kontingente, rechnen eigene Keys aber nicht darüber ab
        assert!(admin.may_see_quota(&for_group, &[]));
        assert!(admin.check_new_key(false, Some(&for_group), &[]).is_err());
        assert!(
            admin
                .check_new_key(false, Some(&quota(3, None, None)), &[])
                .is_ok(),
            "eigenes Kontingent"
        );
        assert!(
            Actor::System
                .check_new_key(false, Some(&for_group), &[])
                .is_ok()
        );
    }

    #[test]
    fn directory_login_registers_and_keeps_deactivation() {
        let db = Db::open(":memory:").unwrap();
        let user = db
            .directory_login("mueller", Some("alt@example.org"))
            .unwrap()
            .unwrap();
        assert_eq!(
            (user.role, user.email.as_deref()),
            (Role::User, Some("alt@example.org"))
        );
        // Deaktivierte bleiben abgewiesen, auch wenn sie noch im Verzeichnis stehen
        db.set_active("system", "mueller", false).unwrap();
        assert!(
            db.directory_login("mueller", Some("neu@example.org"))
                .unwrap()
                .is_none()
        );
        db.set_active("system", "mueller", true).unwrap();
        let user = db
            .directory_login("mueller", Some("neu@example.org"))
            .unwrap()
            .unwrap();
        assert!(user.active);
        assert_eq!(user.email.as_deref(), Some("neu@example.org"));
        db.set_blocked("system", "mueller", true).unwrap();
        assert!(db.directory_login("mueller", None).unwrap().is_none());
    }

    #[test]
    fn usernames_ignore_case() {
        // Ohne Verzeichnis angelegte Konten wie „Mueller“ fanden die kleingeschriebenen
        // Anmeldewege nicht, und LDAP legte ein zweites Konto an
        let db = Db::open(":memory:").unwrap();
        db.ensure_admin("Chefin").unwrap();
        assert!(db.is_config_admin("chefin") && db.is_config_admin("CHEFIN"));
        let id = db
            .create_user("system", " Mueller ", None, Role::User)
            .unwrap();
        let user = db.user_by_name("MUELLER").unwrap().unwrap();
        assert_eq!((user.id, user.username.as_str()), (id, "mueller"));
        assert!(
            db.create_user("system", "mueller", None, Role::User)
                .is_err()
        );
        assert_eq!(db.directory_login("mueller", None).unwrap().unwrap().id, id);
        let g = db
            .group(db.create_group("system", "ki", None).unwrap())
            .unwrap()
            .unwrap();
        assert!(db.add_member("system", &g, "Mueller").unwrap());
        assert!(
            !db.add_member("system", &g, "mueller").unwrap(),
            "schon Mitglied"
        );
        assert_eq!(db.groups_of("MUELLER").unwrap().len(), 1);
        assert!(db.remove_member("system", &g, "MUELLER").unwrap());
    }

    #[test]
    fn revoking_other_sessions_keeps_the_current_one() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "anna", None, Role::User).unwrap();
        let anna = db.user_by_name("anna").unwrap().unwrap();
        let (_, current) = db.create_session(&anna, 7, "hier").unwrap();
        let (_, laptop) = db.create_session(&anna, 7, "Laptop").unwrap();
        assert_eq!(db.revoke_other_sessions(&anna, Some(&current)).unwrap(), 1);
        assert!(db.session_user(&current).unwrap().is_some());
        assert!(db.session_user(&laptop).unwrap().is_none());
        assert_eq!(db.revoke_other_sessions(&anna, None).unwrap(), 1);
        assert!(db.session_user(&current).unwrap().is_none());
    }

    #[test]
    fn super_keys_end_with_the_admin_role() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "chef", None, Role::Admin).unwrap();
        db.create_user("system", "chef2", None, Role::Admin)
            .unwrap();
        let chef = db.user_by_name("chef").unwrap().unwrap().id;
        let (_, super_key) = db.create_key("chef", "s", true, None, Some(chef)).unwrap();
        let (_, plain_key) = db.create_key("chef", "n", false, None, Some(chef)).unwrap();
        // Rolle bleibt: der Super-Key bleibt
        db.set_role("chef2", "chef", Role::Admin).unwrap();
        assert!(db.authenticate(&super_key).unwrap().is_ok());
        db.set_role("chef2", "chef", Role::Lecturer).unwrap();
        assert!(db.authenticate(&super_key).unwrap().is_err(), "Super-Key");
        assert!(db.authenticate(&plain_key).unwrap().is_ok(), "normaler Key");
        let detail = db.audit_log(1).unwrap().remove(0).3;
        assert!(detail.ends_with("; 1 Super-Keys widerrufen"), "{detail}");
        // Zurück zum Administrator: der widerrufene Key kehrt nicht zurück
        db.set_role("chef2", "chef", Role::Admin).unwrap();
        assert!(db.authenticate(&super_key).unwrap().is_err());
    }

    #[test]
    fn uncensored_permission_ends_with_the_role() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "dozent", None, Role::Lecturer)
            .unwrap();
        db.set_uncensored_permission("admin", "dozent", true)
            .unwrap();
        db.set_role("admin", "dozent", Role::Lecturer).unwrap();
        assert!(
            db.user_by_name("dozent").unwrap().unwrap().uncensored,
            "gleiche Rolle"
        );
        db.set_role("admin", "dozent", Role::User).unwrap();
        db.set_role("admin", "dozent", Role::Lecturer).unwrap();
        assert!(
            !db.user_by_name("dozent")
                .unwrap()
                .unwrap()
                .may_grant_uncensored()
        );
    }

    #[test]
    fn config_admin_stays_admin() {
        let db = Db::open(":memory:").unwrap();
        db.ensure_admin("chefin").unwrap();
        db.create_user("system", "zweiter", None, Role::Admin)
            .unwrap();
        assert!(db.set_role("system", "chefin", Role::User).is_err());
        assert!(db.set_blocked("system", "chefin", true).is_err());
        assert!(db.set_role("system", "zweiter", Role::User).is_ok());
    }

    #[test]
    fn deactivating_protects_config_admin_and_last_admin() {
        // Deaktivieren schließt genauso aus wie Sperren; die Guards von set_blocked müssen
        // deshalb auch hier greifen (LDAP-Abgleich und user deactivate laufen darüber)
        let db = Db::open(":memory:").unwrap();
        db.ensure_admin("chefin").unwrap();
        assert!(
            db.set_active("system", "chefin", false).is_err(),
            "Konfigurationskonto bleibt aktiv"
        );
        // Ein normaler Nutzer lässt sich deaktivieren
        db.create_user("system", "student", None, Role::User)
            .unwrap();
        assert!(db.set_active("system", "student", false).is_ok());
        // Der letzte aktive Administrator darf nicht deaktiviert werden
        assert!(
            db.set_active("system", "chefin", true).is_ok(),
            "reaktivieren geht immer"
        );
        assert!(
            db.set_active("system", "chefin", false).is_err(),
            "letzter Administrator"
        );
    }

    #[test]
    fn language_defaults_to_installation() {
        let db = Db::open(":memory:").unwrap();
        let student = db
            .create_user("system", "student", None, Role::User)
            .unwrap();
        let student = db.user(student).unwrap().unwrap();
        assert_eq!(db.language_setting(student.id).unwrap(), None);
        assert_eq!(
            db.language(student.id).unwrap(),
            crate::i18n::Lang::install()
        );
        let en = crate::i18n::Lang::parse("en").unwrap();
        db.set_language(&student, Some(en)).unwrap();
        assert_eq!(db.language(student.id).unwrap(), en);
        db.set_language(&student, None).unwrap();
        assert_eq!(db.language_setting(student.id).unwrap(), None);
    }

    #[test]
    fn theme_defaults_to_dark() {
        let db = Db::open(":memory:").unwrap();
        let id = db
            .create_user("system", "student", None, Role::User)
            .unwrap();
        let student = db.user(id).unwrap().unwrap();
        assert_eq!(db.theme(&student).unwrap(), "dark");
        db.set_theme(&student, true).unwrap();
        assert_eq!(db.theme(&student).unwrap(), "light");
        db.set_theme(&student, false).unwrap();
        assert_eq!(db.theme(&student).unwrap(), "dark");
    }

    #[test]
    fn deleted_group_leaves_exclusive_entries() {
        let db = Db::open(":memory:").unwrap();
        let id = db.create_group("system", "kurs", None).unwrap();
        let other = db.create_group("system", "andere", None).unwrap();
        let both = format!(r#"{{"users":[],"keys":[],"groups":[{id},{other}]}}"#);
        let only = format!(r#"{{"users":[],"keys":[],"groups":[{id}]}}"#);
        for subjects in [&both, &only] {
            db.conn()
                .execute(
                    "INSERT INTO schedule (kind, subjects, note, created_at) VALUES ('exklusiv', ?1, '', 0)",
                    params![subjects],
                )
                .unwrap();
        }
        let group = db.group_by_name("kurs").unwrap().unwrap();
        db.delete_group("system", &group).unwrap();
        let left: Vec<String> = db
            .conn()
            .prepare("SELECT subjects FROM schedule ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // Der Eintrag nur für die gelöschte Gruppe fällt weg, der andere behält die zweite
        assert_eq!(left.len(), 1);
        assert!(left[0].contains(&format!("[{other}]")), "{}", left[0]);
    }

    #[test]
    fn reserved_usernames_are_refused() {
        for bad in ["system", "cli", "key", "kontingent", "ki", "42", "1.2"] {
            assert!(reserved_username(bad), "{bad}");
        }
        for ok in ["anna", "key2", "a42", "sys"] {
            assert!(!reserved_username(ok), "{ok}");
        }
        let db = Db::open(":memory:").unwrap();
        assert!(db.check_registration("system", "s@example.org").is_err());
        assert!(db.check_registration("anna", "a@example.org").is_ok());
    }

    #[test]
    fn local_usernames_and_addresses() {
        for ok in ["anna", "a.b-c_d", "0x"] {
            assert!(valid_local_username(ok), "{ok}");
        }
        for bad in ["", "Anna", ".anna", "an na", "anna@x", "ä", &"a".repeat(65)] {
            assert!(!valid_local_username(bad), "{bad}");
        }
        assert!(valid_email("anna@example.org"));
        for bad in [
            "anna",
            "@example.org",
            "anna@example",
            "an na@example.org",
            "a@.org",
        ] {
            assert!(!valid_email(bad), "{bad}");
        }
    }

    #[test]
    fn first_admin_registers_first() {
        let db = Db::open(":memory:").unwrap();
        db.ensure_admin("chefin").unwrap();
        assert_eq!(
            db.first_admin_unregistered().unwrap().as_deref(),
            Some("chefin")
        );
        let hash = hash_password("geheim-geheim").unwrap();
        // Vorher darf sich niemand sonst registrieren
        assert!(
            db.register_local("anna", "anna@example.org", &hash)
                .is_err()
        );
        // first_admin übernimmt das angelegte Konto und bleibt Administrator
        let admin = db
            .register_local("Chefin", "chefin@example.org", &hash)
            .unwrap();
        assert_eq!((admin.role, admin.source.as_str()), (Role::Admin, "local"));
        assert_eq!(admin.email.as_deref(), Some("chefin@example.org"));
        assert!(db.has_password(&admin).unwrap());
        assert_eq!(db.first_admin_unregistered().unwrap(), None);
        let anna = db
            .register_local("anna", "anna@example.org", &hash)
            .unwrap();
        assert_eq!(anna.role, Role::User);
        assert!(
            db.check_password("anna", "geheim-geheim")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn registration_needs_a_free_name_and_address() {
        let db = Db::open(":memory:").unwrap();
        let hash = hash_password("geheim-geheim").unwrap();
        db.register_local("anna", "anna@example.org", &hash)
            .unwrap();
        // Name vergeben, Adresse vergeben (ohne Rücksicht auf Groß- und Kleinschreibung)
        assert!(db.check_registration("anna", "neu@example.org").is_err());
        assert!(db.check_registration("bert", "ANNA@example.org").is_err());
        // Ein vorab angelegtes, nie benutztes Konto lässt sich nur mit seiner Adresse übernehmen
        db.create_user("system", "carla", Some("carla@example.org"), Role::Lecturer)
            .unwrap();
        assert!(db.check_registration("carla", "fremd@example.org").is_err());
        let carla = db
            .register_local("carla", "Carla@example.org", &hash)
            .unwrap();
        assert_eq!(carla.role, Role::Lecturer);
        // Ein gesperrtes nie benutztes Konto lässt sich nicht übernehmen
        db.create_user("system", "dora", None, Role::User).unwrap();
        db.set_blocked("system", "dora", true).unwrap();
        assert!(db.check_registration("dora", "dora@example.org").is_err());
        // Ohne hinterlegte Adresse übernimmt niemand ein vorab angelegtes Konto samt Rolle …
        db.create_user("system", "emil", None, Role::Admin).unwrap();
        assert!(db.check_registration("emil", "emil@example.org").is_err());
        // … außer first_admin bei der Ersteinrichtung
        db.ensure_admin("fritz").unwrap();
        let fritz = db
            .register_local("fritz", "fritz@example.org", &hash)
            .unwrap();
        assert_eq!(fritz.role, Role::Admin);
    }

    #[test]
    fn pending_registration_is_taken_once() {
        let db = Db::open(":memory:").unwrap();
        let hash = hash_password("geheim-geheim").unwrap();
        let token = db
            .pending_registration("Anna", "anna@example.org", &hash)
            .unwrap();
        // Bis zur Bestätigung gibt es kein Konto
        assert!(db.user_by_name("anna").unwrap().is_none());
        // Mit einem anderen Passwort als bei der Registrierung gilt der Link nicht, bleibt aber
        assert!(
            db.take_registration(&token, "fremdes-passwort")
                .unwrap()
                .is_none()
        );
        let (name, email, stored) = db
            .take_registration(&token, "geheim-geheim")
            .unwrap()
            .unwrap();
        assert_eq!(
            (name.as_str(), email.as_str()),
            ("anna", "anna@example.org")
        );
        assert_eq!(stored, hash);
        assert!(
            db.take_registration(&token, "geheim-geheim")
                .unwrap()
                .is_none()
        );
        assert!(
            db.take_registration("falsch", "geheim-geheim")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn directory_login_marks_the_source() {
        let db = Db::open(":memory:").unwrap();
        let user = db
            .directory_login("student", Some("s@example.org"))
            .unwrap()
            .unwrap();
        assert_eq!(user.source, "ldap");
    }

    #[test]
    fn unknown_roles_are_refused() {
        for role in [Role::User, Role::Lecturer, Role::Admin] {
            assert_eq!(Role::parse(role.as_str()).unwrap(), role);
        }
        let err = Role::parse("root").unwrap_err().to_string();
        assert!(err.contains("\"root\""), "{err}");
    }

    #[test]
    fn operator_may_grant_uncensored() {
        assert!(Actor::System.may_grant_uncensored());
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "dozent", None, Role::Lecturer)
            .unwrap();
        let dozent = Actor::User(db.user_by_name("dozent").unwrap().unwrap());
        assert!(!dozent.may_grant_uncensored(), "ohne Erlaubnis");
    }

    #[test]
    fn config_admin_is_promoted_when_the_account_exists() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "chefin", None, Role::User)
            .unwrap();
        db.ensure_admin("Chefin").unwrap();
        assert_eq!(
            db.user_by_name("chefin").unwrap().unwrap().role,
            Role::Admin
        );
        assert_eq!(db.audit_log(1).unwrap()[0].2, "user.role");
        // Ein zweiter Start ändert nichts mehr
        let before = db.audit_log(100).unwrap().len();
        db.ensure_admin("chefin").unwrap();
        assert_eq!(db.audit_log(100).unwrap().len(), before);
    }

    #[test]
    fn blank_usernames_are_refused() {
        let db = Db::open(":memory:").unwrap();
        assert!(db.create_user("system", "  ", None, Role::User).is_err());
        assert!(
            db.create_user("system", "anna b", None, Role::User)
                .is_err()
        );
        assert!(db.list_users().unwrap().is_empty());
    }

    #[test]
    fn last_admin_keeps_role_and_access() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "chef", None, Role::Admin).unwrap();
        assert!(db.set_role("system", "chef", Role::User).is_err());
        assert!(db.set_blocked("system", "chef", true).is_err());
        assert!(db.set_active("system", "chef", false).is_err());
        let chef = db.user_by_name("chef").unwrap().unwrap();
        assert!(chef.role == Role::Admin && chef.active && !chef.blocked);
        // Mit einem zweiten Administrator geht es
        db.create_user("system", "chefin", None, Role::Admin)
            .unwrap();
        db.set_active("system", "chef", false).unwrap();
        // Der deaktivierte zählt nicht mehr: die zweite ist jetzt die letzte
        assert!(db.set_blocked("system", "chefin", true).is_err());
    }

    #[test]
    fn registration_needs_a_valid_address() {
        let db = Db::open(":memory:").unwrap();
        assert!(db.check_registration("anna", "keine-adresse").is_err());
        assert!(db.check_registration("anna", "anna@example.org").is_ok());
    }

    #[test]
    fn password_check_without_password() {
        let db = Db::open(":memory:").unwrap();
        assert!(
            db.check_password("niemand", "geheim-geheim")
                .unwrap()
                .is_none()
        );
        db.create_user("system", "anna", None, Role::User).unwrap();
        assert!(
            db.check_password("anna", "geheim-geheim")
                .unwrap()
                .is_none(),
            "Konto ohne Passwort"
        );
        db.set_password("system", "anna", "geheim-geheim").unwrap();
        assert!(
            db.check_password("Anna", "geheim-geheim")
                .unwrap()
                .is_some()
        );
        assert!(
            db.check_password("anna", "falsch-falsch")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn revoking_a_session_twice() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "anna", None, Role::User).unwrap();
        let anna = db.user_by_name("anna").unwrap().unwrap();
        let (id, token) = db.create_session(&anna, 7, "Laptop").unwrap();
        assert!(db.revoke_session(&anna, id).unwrap());
        assert!(db.session_user(&token).unwrap().is_none());
        assert!(!db.revoke_session(&anna, id).unwrap(), "schon beendet");
        assert_eq!(
            db.audit_log(100)
                .unwrap()
                .iter()
                .filter(|e| e.2 == "session.revoke")
                .count(),
            1
        );
    }
}
