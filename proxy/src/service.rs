//! Verwaltung: alle Abläufe für Kommandozeile und Verwaltungs-API. Jede Funktion prüft zuerst mit
//! den Regeln aus [`crate::accounts`], ob der Handelnde sie ausführen darf, und liefert Daten statt
//! Text. Fehler mit einer [`Fault`] sagen, ob etwas verboten, nicht vorhanden oder ungültig war.

use std::{collections::BTreeMap, fmt};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::{
    accounts::{Actor, Group, Role, Session, User},
    config::RecordingConfig,
    dashboard::{HourUsage, Periods},
    db::{ApiKey, Db, PoolOut, Scope},
    engines::{self, Engine},
    gdpr,
    i18n::Lang,
    mail::Template,
    modalities::{self, ModelInfo},
    quota::{self, Limits, Period, Quota},
    recording::{Recording, Vault},
    schedule::{self, Entry, Kind, TimeSpec, Weekly},
    scheduler::Scheduler,
    uncensored,
};

/// Art eines Fehlers, für die Statuscodes der API
#[derive(Debug)]
pub enum Fault {
    Forbidden(String),
    NotFound(String),
    Invalid(String),
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Forbidden(m) | Fault::NotFound(m) | Fault::Invalid(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Fault {}

pub fn forbidden(m: impl Into<String>) -> anyhow::Error {
    Fault::Forbidden(m.into()).into()
}

pub fn not_found(m: impl Into<String>) -> anyhow::Error {
    Fault::NotFound(m.into()).into()
}

/// Längstes Passwort; Argon2 rechnet sonst beliebig lange an fremden Eingaben
pub const MAX_PASSWORD_BYTES: usize = 1024;

pub fn invalid(m: impl Into<String>) -> anyhow::Error {
    Fault::Invalid(m.into()).into()
}

/// Wann etwas gilt, wie auf der Kommandozeile: "2026-11-24 08:00", "+10m", Wochentage "mo,mi",
/// Uhrzeit "08:00-11:15"
#[derive(Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct TimeInput {
    pub from: Option<String>,
    pub until: Option<String>,
    pub weekly: Option<String>,
    pub time: Option<String>,
    /// Nur jede n-te Woche, gezählt ab der Woche von `from`
    pub every: Option<u32>,
    #[serde(default)]
    pub note: String,
}

impl TimeInput {
    pub fn spec(&self, now: DateTime<Local>) -> Result<TimeSpec> {
        let parse = |s: &Option<String>| -> Result<Option<DateTime<Local>>> {
            s.as_deref()
                .map(|s| schedule::parse_when(s, now).map_err(|e| invalid(format!("{e:#}"))))
                .transpose()
        };
        let (from, until) = (parse(&self.from)?, parse(&self.until)?);
        // Weiter voraus plant niemand; die Prüfung des Zeitplans liefe sonst Tag für Tag bis dahin
        let horizon = now + chrono::Duration::days(5 * 366);
        if from.into_iter().chain(until).any(|t| t > horizon) {
            return Err(invalid(crate::tr!("err.five_years")));
        }
        if let (Some(f), Some(u)) = (from, until)
            && f >= u
        {
            return Err(invalid(crate::tr!("err.end_after_start")));
        }
        if until.is_some_and(|u| u <= now) {
            return Err(invalid(crate::tr!("err.in_past")));
        }
        let weekly = match (&self.weekly, &self.time) {
            (Some(days), Some(time)) => {
                let (start, end) =
                    schedule::parse_time_range(time).map_err(|e| invalid(format!("{e:#}")))?;
                Some(Weekly {
                    days: schedule::parse_days(days).map_err(|e| invalid(format!("{e:#}")))?,
                    start,
                    end,
                    every: 1,
                })
            }
            (Some(days), None) => Some(Weekly::whole_days(
                schedule::parse_days(days).map_err(|e| invalid(format!("{e:#}")))?,
            )),
            (None, None) => None,
            (None, Some(_)) => return Err(invalid(crate::tr!("err.time_needs_days"))),
        };
        let weekly = match (weekly, self.every.unwrap_or(1)) {
            (w, 1) => w,
            (None, _) => {
                return Err(invalid(crate::tr!("err.rhythm_weekly")));
            }
            (Some(_), 0) | (Some(_), 53..) => {
                return Err(invalid(crate::tr!("err.rhythm_range")));
            }
            (Some(_), _) if from.is_none() => {
                return Err(invalid(crate::tr!("err.rhythm_start")));
            }
            (Some(w), every) => Some(Weekly { every, ..w }),
        };
        Ok(TimeSpec {
            from: from.map(|t| t.timestamp()),
            until: until.map(|t| t.timestamp()),
            weekly,
        })
    }
}

/// "ollama/qwen3" -> (Engine, "ollama", "qwen3:latest")
pub fn parse_model(s: &str) -> Result<(Engine, String, String)> {
    let (engine_name, model) = s
        .split_once('/')
        .ok_or_else(|| invalid(crate::tr!("err.model_format")))?;
    let engine = Engine::parse(engine_name)
        .ok_or_else(|| invalid(crate::tr!("err.unknown_engine", engine_name = engine_name)))?;
    Ok((
        engine,
        engine_name.to_string(),
        engines::normalize_model(engine, model),
    ))
}

/// Prüft Modalitäten gegen die erlaubten und bringt sie in deren Reihenfolge; leer ist nicht
/// erlaubt
fn checked_modalities(list: &[String], allowed: &[&str]) -> Result<Vec<String>> {
    if let Some(bad) = list.iter().find(|m| !allowed.contains(&m.as_str())) {
        return Err(invalid(crate::tr!("err.modality_unknown", modality = bad)));
    }
    let list = modalities::ordered(list, allowed);
    if list.is_empty() {
        return Err(invalid(crate::tr!("err.modality_empty")));
    }
    Ok(list)
}

/// Ein Modell im Modellkatalog
#[derive(Serialize)]
pub struct CatalogModel {
    pub id: String,
    pub engine: &'static str,
    pub model: String,
    pub nodes: Vec<String>,
    pub uncensored: bool,
    /// Einsatzzweck in der Sprache der Anfrage, sonst in einer anderen (siehe [`ModelInfo::purpose`])
    pub purpose: String,
    #[serde(flatten)]
    pub info: ModelInfo,
}

/// Ein- und Ausgabe (beide oder keins; keins: die Erkennung gilt) und Einsatzzweck je Sprache
/// (Code wie "de"; leere fallen weg) eines Modells
#[derive(Deserialize)]
pub struct ModelInfoInput {
    pub model: String,
    pub input: Option<Vec<String>>,
    pub output: Option<Vec<String>>,
    #[serde(default)]
    pub purposes: BTreeMap<String, String>,
}

/// Prüft Modellangaben gegen die Engines und liefert sie als "engine/modell".
fn checked_models(sched: &Scheduler, models: &[String]) -> Result<Vec<String>> {
    models
        .iter()
        .map(|m| {
            let (engine, engine_name, model) = parse_model(m)?;
            if sched.nodes_offering(engine, &model).is_empty() {
                return Err(not_found(crate::tr!(
                    "err.model_nowhere",
                    engine_name = engine_name,
                    model = model
                )));
            }
            Ok(format!("{engine_name}/{model}"))
        })
        .collect()
}

#[derive(Serialize)]
pub struct UserInfo {
    #[serde(flatten)]
    pub user: User,
    pub groups: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserInput {
    pub username: String,
    pub email: Option<String>,
    #[serde(default = "default_role")]
    pub role: String,
}

fn default_role() -> String {
    "user".into()
}

/// Änderungen an einem Benutzer; nur angegebene Felder werden geändert.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct UserPatch {
    pub role: Option<String>,
    pub blocked: Option<bool>,
    pub active: Option<bool>,
}

#[derive(Serialize)]
pub struct GroupInfo {
    #[serde(flatten)]
    pub group: Group,
    pub owner: Option<String>,
    pub members: usize,
}

#[derive(Serialize)]
pub struct Member {
    pub username: String,
    /// "user", "lecturer", "admin", "locked", "disabled" oder "no_account"
    pub state: String,
}

#[derive(Serialize)]
pub struct GroupDetail {
    #[serde(flatten)]
    pub group: Group,
    pub owner: Option<String>,
    pub members: Vec<Member>,
    pub quotas: Vec<Quota>,
}

/// Ergebnis beim Aufnehmen in eine Gruppe
#[derive(Serialize)]
pub enum Membership {
    New,
    /// Mitglied, sobald ein Konto angelegt ist
    NoAccount,
    Existing,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyInput {
    pub name: String,
    pub quota_id: Option<i64>,
    #[serde(default)]
    pub is_super: bool,
    /// Inhaber, falls nicht der Handelnde (Administratoren)
    pub owner: Option<String>,
    /// Ein uncensored Key: erreicht nur uncensored Modelle
    #[serde(default)]
    pub uncensored: bool,
    /// Wofür ein eigener uncensored Key gebraucht wird (ohne fremdes Kontingent)
    #[serde(default)]
    pub purpose: Option<String>,
}

#[derive(Serialize)]
pub struct NewKey {
    pub id: i64,
    /// Der Key im Klartext; er wird nur dieses eine Mal angezeigt.
    pub key: String,
}

#[derive(Serialize)]
pub struct QuotaRef {
    pub id: i64,
    pub name: String,
}

#[derive(Serialize)]
pub struct KeyInfo {
    #[serde(flatten)]
    pub key: ApiKey,
    pub owner: Option<String>,
    pub quota: Option<QuotaRef>,
    pub usage: Periods,
    /// Stand einer laufenden Aufzeichnung, z. B. "zeichnet auf: noch 23 von 40"
    pub recording: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaInput {
    pub name: String,
    pub group: Option<String>,
    pub user: Option<String>,
    /// Bei einer Gruppe: Grenzen für alle zusammen statt je Mitglied
    #[serde(default)]
    pub shared: bool,
    #[serde(default)]
    pub tokens: Limits,
    #[serde(default)]
    pub requests: Limits,
    pub models: Option<Vec<String>>,
    /// Gibt nur uncensored Modelle frei
    #[serde(default)]
    pub uncensored: bool,
    /// Bei uncensored: wofür das Kontingent angelegt wird
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(flatten)]
    pub time: TimeInput,
}

#[derive(Serialize)]
pub struct QuotaInfo {
    #[serde(flatten)]
    pub quota: Quota,
    /// Gruppe oder Person, der das Kontingent zugeteilt ist
    pub target: Option<String>,
    pub owner: Option<String>,
    pub keys: usize,
    pub describe: String,
    /// Darf der Aufrufer eigene Keys darüber abrechnen (zugeteilt oder selbst angelegt)
    pub usable: bool,
}

#[derive(Serialize)]
pub struct PersonUsage {
    /// None für Keys ohne Inhaber und für den gemeinsamen Topf einer Gruppe
    pub user: Option<String>,
    /// Gemeinsamer Verbrauch der ganzen Gruppe; dagegen wird bei gemeinsamen Kontingenten geprüft
    #[serde(default)]
    pub group_total: bool,
    pub usage: Periods,
}

#[derive(Serialize)]
pub struct QuotaDetail {
    #[serde(flatten)]
    pub info: QuotaInfo,
    /// Verwaltende sehen alle Personen, sonst nur die eigene
    pub usage: Vec<PersonUsage>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum ScheduleInput {
    Pin {
        model: String,
        node: Option<String>,
        #[serde(flatten)]
        time: TimeInput,
    },
    Exclusive {
        #[serde(default)]
        groups: Vec<String>,
        #[serde(default)]
        users: Vec<String>,
        #[serde(default)]
        keys: Vec<i64>,
        #[serde(flatten)]
        time: TimeInput,
    },
    Window {
        models: Vec<String>,
        #[serde(flatten)]
        time: TimeInput,
    },
    Maintenance {
        node: String,
        #[serde(flatten)]
        time: TimeInput,
    },
}

#[derive(Serialize)]
pub struct ScheduleInfo {
    #[serde(flatten)]
    pub entry: Entry,
    pub subject: String,
    pub describe: String,
    pub active: bool,
    /// Benutzername von created_by
    pub creator: Option<String>,
    /// Darf der Aufrufer den Eintrag bearbeiten (nur eigene)
    pub editable: bool,
    /// Bei Exklusiv die Namen statt der IDs, für das Bearbeiten
    pub names: Option<ExclusiveNames>,
    /// Bei Pins der erwartete Speicherbedarf
    pub mb: Option<u64>,
}

#[derive(Serialize)]
pub struct RecordingInfo {
    #[serde(flatten)]
    pub recording: Recording,
    pub state: String,
    /// recording, ready, deleted oder expired
    pub phase: &'static str,
}

#[derive(Serialize)]
pub struct AuditEntry {
    pub ts: i64,
    pub actor: String,
    pub action: String,
    pub detail: String,
}

#[derive(Serialize)]
pub struct ManagedOverview {
    pub groups: Vec<GroupInfo>,
    pub quotas: Vec<QuotaDetail>,
}

#[derive(Serialize)]
pub struct SystemOverview {
    pub usage: Periods,
    pub hourly: Vec<HourUsage>,
    pub users: usize,
    pub keys: usize,
}

/// Was der Handelnde von den uncensored Modellen sieht und darf
#[derive(Serialize)]
pub struct UncensoredView {
    /// Sieht die uncensored Modelle in den Listen
    pub sees: bool,
    /// Darf uncensored Kontingente und eigene uncensored Keys anlegen
    pub may_grant: bool,
    /// Die uncensored Modelle als engine/modell; leer, wenn er sie nicht sieht
    pub models: Vec<String>,
    /// Hinweis, für welche Zwecke sie genutzt werden dürfen
    pub notice: String,
}

/// Uncensored verwalten (Administratoren): die markierten Modelle und die Lecturer
#[derive(Serialize)]
pub struct UncensoredOverview {
    pub models: Vec<String>,
    pub lecturers: Vec<LecturerGrant>,
}

#[derive(Serialize)]
pub struct LecturerGrant {
    pub username: String,
    pub uncensored: bool,
}

/// Persönliches Dashboard: User sehen ihre Keys und Kontingente, Lecturer zusätzlich ihre Gruppen
/// und Kontingente mit dem Verbrauch je Person, Administratoren zusätzlich das ganze System.
#[derive(Serialize)]
pub struct PersonalDashboard {
    pub user: Option<User>,
    pub groups: Vec<String>,
    pub keys: Vec<KeyInfo>,
    pub quotas: Vec<QuotaDetail>,
    pub managed: Option<ManagedOverview>,
    pub system: Option<SystemOverview>,
    pub uncensored: UncensoredView,
}

type KeyOwners = (Option<(i64, Role)>, Option<i64>);

pub struct Service<'a> {
    pub db: &'a Db,
    pub actor: &'a Actor,
}

impl<'a> Service<'a> {
    pub fn new(db: &'a Db, actor: &'a Actor) -> Self {
        Self { db, actor }
    }

    fn who(&self) -> &str {
        self.actor.name()
    }

    fn user(&self, name: &str) -> Result<User> {
        self.db
            .user_by_name(name)?
            .ok_or_else(|| not_found(crate::tr!("err.no_user", name = name)))
    }

    fn group(&self, name: &str) -> Result<Group> {
        self.db
            .group_by_name(name)?
            .ok_or_else(|| not_found(crate::tr!("err.no_group", name = name)))
    }

    pub fn managed_group(&self, name: &str) -> Result<Group> {
        let g = self.group(name)?;
        if !self.actor.may_manage(g.owner_id) {
            return Err(forbidden(crate::tr!(
                "err.group_not_managed",
                name = name,
                who = self.who()
            )));
        }
        Ok(g)
    }

    fn quota(&self, id: i64) -> Result<Quota> {
        self.db
            .quota(id)?
            .ok_or_else(|| not_found(crate::tr!("err.no_quota", id = id)))
    }

    fn key(&self, id: i64) -> Result<ApiKey> {
        self.db
            .key(id)?
            .ok_or_else(|| not_found(crate::tr!("err.no_key", id = id)))
    }

    fn username(&self, id: Option<i64>) -> Result<Option<String>> {
        Ok(match id {
            None => None,
            Some(id) => Some(
                self.db
                    .user(id)?
                    .map(|u| u.username)
                    .unwrap_or_else(|| format!("#{id}")),
            ),
        })
    }

    fn groups_of(&self, user: Option<&User>) -> Result<Vec<i64>> {
        Ok(match user {
            Some(u) => self
                .db
                .groups_of(&u.username)?
                .into_iter()
                .map(|g| g.id)
                .collect(),
            None => Vec::new(),
        })
    }

    fn my_groups(&self) -> Result<Vec<i64>> {
        match self.actor {
            Actor::System => Ok(Vec::new()),
            Actor::User(u) => self.groups_of(Some(u)),
        }
    }

    // Benutzer (Administratoren)

    pub fn list_users(&self) -> Result<Vec<UserInfo>> {
        self.actor.require(Role::Admin)?;
        self.db
            .list_users()?
            .into_iter()
            .map(|u| {
                let groups = self
                    .db
                    .groups_of(&u.username)?
                    .into_iter()
                    .map(|g| g.name)
                    .collect();
                Ok(UserInfo { user: u, groups })
            })
            .collect()
    }

    pub fn add_user(&self, input: &UserInput) -> Result<User> {
        self.actor.require(Role::Admin)?;
        let role = Role::parse(&input.role).map_err(|e| invalid(format!("{e:#}")))?;
        let name = crate::accounts::normalize_username(&input.username);
        if crate::accounts::reserved_username(&name) {
            return Err(invalid(crate::tr!("err.username_reserved", name = name)));
        }
        self.db
            .create_user(self.who(), &input.username, input.email.as_deref(), role)
            .map_err(|e| invalid(format!("{e:#}")))?;
        self.user(&input.username)
    }

    pub fn update_user(&self, username: &str, patch: &UserPatch) -> Result<User> {
        self.actor.require(Role::Admin)?;
        // Über die ID verglichen: der Name kann anders geschrieben sein
        let myself = self.actor.user_id() == Some(self.user(username)?.id);
        if let Some(role) = &patch.role {
            let role = Role::parse(role).map_err(|e| invalid(format!("{e:#}")))?;
            self.db
                .set_role(self.who(), username, role)
                .map_err(|e| invalid(format!("{e:#}")))?;
        }
        if let Some(blocked) = patch.blocked {
            if blocked && myself {
                return Err(invalid(crate::tr!("err.lock_self")));
            }
            self.db
                .set_blocked(self.who(), username, blocked)
                .map_err(|e| invalid(format!("{e:#}")))?;
        }
        if let Some(active) = patch.active {
            if !active && myself {
                return Err(invalid(crate::tr!("err.disable_self")));
            }
            self.db
                .set_active(self.who(), username, active)
                .map_err(|e| invalid(format!("{e:#}")))?;
        }
        self.user(username)
    }

    /// Passwort setzen: Administratoren für alle, sonst nur das eigene
    /// Setzt ein Passwort. Das eigene nur mit dem bisherigen, falls es eines gibt: Eine offene
    /// Sitzung allein genügt nicht, um jemanden aus dem Konto auszusperren. Wer aus dem
    /// Verzeichnis kommt, ändert sein Passwort dort; ein Administrator kann trotzdem eines setzen.
    pub fn set_password(
        &self,
        username: &str,
        password: &str,
        current: Option<&str>,
        min_length: usize,
    ) -> Result<()> {
        let own = crate::accounts::normalize_username(username) == self.who();
        if self.actor.role() < Role::Admin && !own {
            return Err(forbidden(crate::tr!("err.own_password")));
        }
        if password.chars().count() < min_length {
            return Err(invalid(crate::tr!(
                "err.password_min_len",
                min_length = min_length
            )));
        }
        if password.len() > MAX_PASSWORD_BYTES {
            return Err(invalid(crate::tr!("err.password_long")));
        }
        let user = self.user(username)?;
        if own && let Actor::User(_) = self.actor {
            if user.source == "ldap" && self.actor.role() < Role::Admin {
                return Err(forbidden(crate::tr!("err.password_directory")));
            }
            if self.db.has_password(&user)? {
                let known = current
                    .map(|c| self.db.check_password(username, c))
                    .transpose()?
                    .flatten()
                    .is_some();
                if !known {
                    return Err(invalid(crate::tr!("err.password_current_wrong")));
                }
            }
        }
        self.db.set_password(self.who(), username, password)?;
        // Setzt jemand anderes das Passwort (etwa nach einem Kontodiebstahl), enden alle
        // Sitzungen; beim eigenen beendet der Aufrufer die anderen und behält seine
        if !own {
            self.db.revoke_other_sessions(&user, None)?;
        }
        Ok(())
    }

    // Gruppen (Lecturer)

    pub fn create_group(&self, name: &str) -> Result<Group> {
        self.actor.require(Role::Lecturer)?;
        self.db
            .create_group(self.who(), name, self.actor.user_id())
            .map_err(|e| invalid(format!("{e:#}")))?;
        self.group(name)
    }

    /// Verwaltete Gruppen und die, in denen der Handelnde Mitglied ist
    pub fn list_groups(&self) -> Result<Vec<GroupInfo>> {
        let mine = self.my_groups()?;
        self.db
            .list_groups()?
            .into_iter()
            .filter(|g| self.actor.may_manage(g.owner_id) || mine.contains(&g.id))
            .map(|g| {
                Ok(GroupInfo {
                    members: self.db.members(&g)?.len(),
                    owner: self.username(g.owner_id)?,
                    group: g,
                })
            })
            .collect()
    }

    pub fn show_group(&self, name: &str) -> Result<GroupDetail> {
        let g = self.managed_group(name)?;
        let members = self
            .db
            .members(&g)?
            .into_iter()
            .map(|(username, user)| {
                let state = match user {
                    None => "no_account".to_string(),
                    Some(u) if u.blocked => "locked".into(),
                    Some(u) if !u.active => "disabled".into(),
                    Some(u) => u.role.as_str().into(),
                };
                Member { username, state }
            })
            .collect();
        let quotas = self
            .db
            .list_quotas()?
            .into_iter()
            .filter(|q| q.group_id == Some(g.id))
            .collect();
        Ok(GroupDetail {
            owner: self.username(g.owner_id)?,
            group: g,
            members,
            quotas,
        })
    }

    /// Nimmt Personen auf und benachrichtigt sie: wer ein Konto hat, dass er dabei ist, wer
    /// keines hat, mit der Bitte, sich zu registrieren. Die Adresse von Personen ohne Konto
    /// kommt aus dem Verzeichnis (`None`, wenn unbekannt; dann gibt es keine Einladung).
    pub fn add_members(
        &self,
        name: &str,
        people: &[(String, Option<String>)],
    ) -> Result<Vec<(String, Membership)>> {
        let g = self.managed_group(name)?;
        people
            .iter()
            .map(|(u, email)| {
                let added = match (
                    self.db.add_member(self.who(), &g, u)?,
                    self.db.user_by_name(u)?,
                ) {
                    (false, _) => Membership::Existing,
                    (true, Some(user)) => {
                        let lang = self.db.language(user.id)?;
                        lang.with(|| {
                            self.db.notify(
                                user.email.as_deref(),
                                lang,
                                Template::GroupAdded,
                                &[
                                    ("username", u),
                                    ("group", &g.name),
                                    ("by", &self.signature()),
                                ],
                                None,
                            )
                        })?;
                        Membership::New
                    }
                    (true, None) => {
                        let lang = crate::i18n::Lang::install();
                        lang.with(|| {
                            self.db.notify(
                                email.as_deref(),
                                lang,
                                Template::GroupInvite,
                                &[
                                    ("username", u),
                                    ("group", &g.name),
                                    ("by", &self.signature()),
                                ],
                                None,
                            )
                        })?;
                        Membership::NoAccount
                    }
                };
                Ok((u.clone(), added))
            })
            .collect()
    }

    /// Wer in Mails als Handelnder steht
    /// Wer etwas getan hat, für Mails; in der aktuellen Sprache
    fn signature(&self) -> String {
        match self.actor {
            Actor::System => crate::tr!("mail.by_operator"),
            Actor::User(u) => u.username.clone(),
        }
    }

    pub fn remove_member(&self, name: &str, username: &str) -> Result<()> {
        let g = self.managed_group(name)?;
        if !self.db.remove_member(self.who(), &g, username)? {
            return Err(not_found(crate::tr!(
                "err.not_member",
                username = username,
                name = name
            )));
        }
        Ok(())
    }

    pub fn delete_group(&self, name: &str) -> Result<()> {
        let g = self.managed_group(name)?;
        self.db
            .delete_group(self.who(), &g)
            .map_err(|e| invalid(format!("{e:#}")))
    }

    // Keys

    /// Inhaber (mit Rolle) und Lecturer des Kontingents eines Keys, für die Rechteprüfung
    fn key_owners(&self, key: &ApiKey) -> Result<KeyOwners> {
        let owner = match key.user_id {
            Some(id) => self.db.user(id)?.map(|u| (u.id, u.role)),
            None => None,
        };
        let quota_owner = match key.quota_id {
            Some(q) => self.db.quota(q)?.and_then(|q| q.owner_id),
            None => None,
        };
        Ok((owner, quota_owner))
    }

    /// Legt einen Key an. `confirmed` sagt, womit der Handelnde einen uncensored Key bestätigt
    /// hat (Passkey, Authenticator-App); ohne Bestätigung legen ihn nur Administratoren an.
    pub fn create_key(&self, input: &KeyInput, confirmed: Option<&str>) -> Result<NewKey> {
        if input.uncensored {
            return self.create_uncensored_key(input, confirmed);
        }
        let owner = match &input.owner {
            Some(name) => {
                self.actor
                    .require(Role::Admin)
                    .context(crate::tr!("err.keys_for_others"))?;
                Some(self.user(name)?)
            }
            None => match self.actor {
                Actor::User(u) => Some(u.clone()),
                Actor::System => None,
            },
        };
        let quota = input.quota_id.map(|id| self.quota(id)).transpose()?;
        // Für den Inhaber gelten dieselben Regeln, als legte er den Key selbst an.
        match &owner {
            Some(o) => Actor::User(o.clone()).check_new_key(
                input.is_super,
                quota.as_ref(),
                &self.groups_of(Some(o))?,
            )?,
            None => self
                .actor
                .check_new_key(input.is_super, quota.as_ref(), &[])?,
        }
        if quota.as_ref().is_some_and(|q| q.uncensored) {
            return Err(invalid(crate::tr!("err.quota_needs_unc_key")));
        }
        if input.name.trim().is_empty() {
            return Err(invalid(crate::tr!("err.key_name")));
        }
        let (id, key) = self
            .db
            .create_key(
                self.who(),
                &input.name,
                input.is_super,
                quota.map(|q| q.id),
                owner.map(|o| o.id),
            )
            .map_err(|e| invalid(format!("{e:#}")))?;
        Ok(NewKey { id, key })
    }

    /// Ob ein uncensored Key eine Bestätigung mit Passkey oder Authenticator-App braucht:
    /// bei Usern und Lecturern ja, bei Administratoren und dem Betreiber nicht
    pub fn uncensored_key_needs_confirmation(&self) -> bool {
        matches!(self.actor, Actor::User(u) if u.role < Role::Admin)
    }

    /// Uncensored Keys legt jeder nur für sich selbst an. Gegen ein zugeteiltes uncensored
    /// Kontingent darf das jeder, dem es zugeteilt ist; ohne Kontingent oder am eigenen nur, wer
    /// uncensored freigeben darf, und dann mit Zweck.
    fn create_uncensored_key(&self, input: &KeyInput, confirmed: Option<&str>) -> Result<NewKey> {
        if input.is_super {
            return Err(invalid(crate::tr!("err.super_anything")));
        }
        if input.owner.is_some() {
            return Err(forbidden(crate::tr!("err.unc_own")));
        }
        let quota = input.quota_id.map(|id| self.quota(id)).transpose()?;
        if let Some(q) = &quota
            && !q.uncensored
        {
            return Err(invalid(crate::tr!("err.quota_not_unc", quota = q.name)));
        }
        self.actor
            .check_new_key(false, quota.as_ref(), &self.my_groups()?)?;
        // Ohne fremdes Kontingent gibt man sich den Zugang selbst
        let own = quota
            .as_ref()
            .is_none_or(|q| q.owner_id.is_some() && q.owner_id == self.actor.user_id());
        let purpose = if own {
            if !self.actor.may_grant_uncensored() {
                return Err(forbidden(crate::tr!("err.unc_key_permission")));
            }
            Some(
                uncensored::purpose(input.purpose.as_deref())
                    .map_err(|e| invalid(format!("{e:#}")))?,
            )
        } else {
            None
        };
        if self.uncensored_key_needs_confirmation() && confirmed.is_none() {
            return Err(forbidden(crate::tr!("err.unc_confirm")));
        }
        if input.name.trim().is_empty() {
            return Err(invalid(crate::tr!("err.key_name")));
        }
        let note = confirmed
            .map(|how| crate::l!("bestätigt mit {how}", "confirmed with {how}"))
            .unwrap_or_default();
        let (id, key) = self
            .db
            .create_uncensored_key(
                self.who(),
                &input.name,
                quota.as_ref().map(|q| q.id),
                self.actor.user_id(),
                purpose.as_deref(),
                &note,
            )
            .map_err(|e| invalid(format!("{e:#}")))?;
        // Users und Lecturer bekommen den Hinweis noch einmal per Mail
        if let Actor::User(me) = self.actor
            && me.role < Role::Admin
        {
            let lang = self.db.language(me.id)?;
            let why = purpose
                .or_else(|| quota.as_ref().and_then(|q| q.purpose.clone()))
                .unwrap_or_else(|| "–".into());
            lang.with(|| {
                let quota_name = quota
                    .as_ref()
                    .map(|q| crate::tr!("mail.quota_named", name = q.name))
                    .unwrap_or_else(|| crate::tr!("mail.no_quota"));
                self.db.notify(
                    me.email.as_deref(),
                    lang,
                    Template::UncensoredKey,
                    &[
                        ("username", &me.username),
                        ("key", input.name.trim()),
                        ("quota", &quota_name),
                        ("purpose", &why),
                        ("notice", &crate::tr!("unc.notice")),
                    ],
                    None,
                )
            })?;
        }
        Ok(NewKey { id, key })
    }

    fn key_info(&self, k: ApiKey, quotas: &[Quota], now: DateTime<Local>) -> Result<KeyInfo> {
        Ok(KeyInfo {
            owner: self.username(k.user_id)?,
            quota: k.quota_id.map(|id| QuotaRef {
                id,
                name: quotas
                    .iter()
                    .find(|q| q.id == id)
                    .map(|q| q.name.clone())
                    .unwrap_or_default(),
            }),
            usage: self.db.usage_of(Scope::Key(k.id), now)?.into(),
            recording: self
                .db
                .active_recording(k.id)?
                .map(|r| r.state(now.timestamp())),
            key: k,
        })
    }

    /// Keys, die der Handelnde sehen darf: eigene, als Lecturer die gegen seine Kontingente, als
    /// Administrator die aller Users und Lecturer
    pub fn list_keys(&self) -> Result<Vec<KeyInfo>> {
        let now = Local::now();
        let quotas = self.db.list_quotas()?;
        let mut list = Vec::new();
        for k in self.db.list_keys()? {
            let (owner, quota_owner) = self.key_owners(&k)?;
            if self.actor.may_revoke(owner, quota_owner) {
                list.push(self.key_info(k, &quotas, now)?);
            }
        }
        Ok(list)
    }

    /// Nur die eigenen Keys
    fn own_keys(&self) -> Result<Vec<KeyInfo>> {
        let now = Local::now();
        let quotas = self.db.list_quotas()?;
        let me = self.actor.user_id();
        self.db
            .list_keys()?
            .into_iter()
            .filter(|k| me.is_some() && k.user_id == me)
            .map(|k| self.key_info(k, &quotas, now))
            .collect()
    }

    pub fn revoke_key(&self, id: i64) -> Result<()> {
        let k = self.key(id)?;
        let (owner, quota_owner) = self.key_owners(&k)?;
        if !self.actor.may_revoke(owner, quota_owner) {
            return Err(forbidden(crate::tr!(
                "err.revoke_forbidden",
                id = id,
                who = self.who()
            )));
        }
        if !self.db.revoke_key(self.who(), id)? {
            return Err(invalid(crate::tr!("err.already_revoked", id = id)));
        }
        Ok(())
    }

    /// Kontingent eines Keys ändern; None heißt unbegrenzt. Ein Kontingent zu geben ist Verwaltung
    /// (Regel wie beim Widerrufen); es zu nehmen ist eine Erweiterung: unbegrenzt stellen darf nur
    /// der Inhaber selbst, und nur wenn er einen solchen Key auch selbst anlegen dürfte, oder der
    /// Betreiber auf der Kommandozeile. Dasselbe gilt für Kontingente ohne alle Mengengrenzen —
    /// sie wirken unbegrenzt und wären sonst ein Einfallstor an der Regel vorbei.
    pub fn set_key_quota(&self, id: i64, quota: Option<i64>) -> Result<()> {
        let k = self.key(id)?;
        let (owner, quota_owner) = self.key_owners(&k)?;
        if !self.actor.may_revoke(owner, quota_owner) {
            return Err(forbidden(crate::tr!(
                "err.change_forbidden",
                id = id,
                who = self.who()
            )));
        }
        if let Some(q) = quota {
            let q = self.quota(q)?;
            let holder = k.user_id.map(|u| self.db.user(u)).transpose()?.flatten();
            let usable = match &holder {
                Some(h) => Actor::User(h.clone()).may_use_quota(&q, &self.groups_of(Some(h))?),
                None => true,
            };
            if !usable && !self.actor.may_manage(q.owner_id) {
                return Err(forbidden(crate::tr!("err.quota_not_owner", quota = q.name)));
            }
            if !q.has_limits() {
                self.require_unlimited(id, owner)?;
            }
        } else {
            self.require_unlimited(id, owner)?;
            if k.uncensored && !self.actor.may_grant_uncensored() {
                return Err(forbidden(crate::tr!("err.unc_no_quota")));
            }
        }
        self.db
            .set_key_quota(self.who(), id, quota)
            .map_err(|e| invalid(format!("{e:#}")))
    }

    /// Unbegrenzt stellen — direkt oder über ein Kontingent ohne Grenzen — darf nur der Inhaber
    /// selbst (ab Lecturer, wie beim Anlegen eines unbegrenzten Keys) oder der Betreiber
    fn require_unlimited(&self, id: i64, owner: Option<(i64, Role)>) -> Result<()> {
        let is_owner = owner.is_some_and(|(oid, _)| self.actor.user_id() == Some(oid));
        if is_owner {
            self.actor
                .require(Role::Lecturer)
                .context(crate::tr!("err.unlimited_lecturer"))?;
        } else if !matches!(self.actor, Actor::System) {
            return Err(forbidden(crate::tr!("err.owner_unlimited", id = id)));
        }
        Ok(())
    }

    // Kontingente (Lecturer)

    pub fn create_quota(&self, sched: &Scheduler, input: &QuotaInput) -> Result<QuotaInfo> {
        self.actor
            .require(Role::Lecturer)
            .context(crate::tr!("err.quotas_lecturer"))?;
        if input.group.is_some() && input.user.is_some() {
            return Err(invalid(crate::tr!("err.group_or_person")));
        }
        if input.shared && input.group.is_none() {
            return Err(invalid(crate::tr!("err.shared_group")));
        }
        if input.models.as_ref().is_some_and(|m| m.is_empty()) {
            return Err(invalid(crate::tr!("err.pick_model")));
        }
        let purpose = if input.uncensored {
            if !self.actor.may_grant_uncensored() {
                return Err(forbidden(crate::tr!("err.unc_quota_permission")));
            }
            Some(
                uncensored::purpose(input.purpose.as_deref())
                    .map_err(|e| invalid(format!("{e:#}")))?,
            )
        } else {
            None
        };
        let group_id = input
            .group
            .as_deref()
            .map(|g| self.managed_group(g).map(|g| g.id))
            .transpose()?;
        let user_id = input
            .user
            .as_deref()
            .map(|u| self.user(u).map(|u| u.id))
            .transpose()?;
        let models = input
            .models
            .as_ref()
            .map(|m| checked_models(sched, m))
            .transpose()?;
        // Ein uncensored Kontingent gibt nur uncensored Modelle frei, ein normales keine
        let marked = self.db.uncensored_models()?;
        for m in models.iter().flatten() {
            match (input.uncensored, marked.contains(m)) {
                (true, false) => {
                    return Err(invalid(crate::tr!("err.not_unc", m = m)));
                }
                (false, true) => {
                    return Err(invalid(crate::tr!("err.is_unc", m = m)));
                }
                _ => {}
            }
        }
        let now = Local::now();
        let mut time = input.time.spec(now)?;
        // Die Höchstdauer gibt es nur wegen der Löschfrist: ältere Nutzungsdaten fehlen dann
        if self.db.expire_usage_enabled() {
            quota::limit_validity(&mut time, now).map_err(invalid)?;
        }
        let quota = Quota {
            id: 0,
            name: input.name.clone(),
            time,
            models,
            tokens: input.tokens,
            requests: input.requests,
            note: input.time.note.clone(),
            owner_id: self.actor.user_id(),
            group_id,
            user_id,
            shared: input.shared,
            uncensored: input.uncensored,
            purpose,
        };
        let id = self
            .db
            .create_quota(self.who(), &quota)
            .map_err(|e| invalid(format!("{e:#}")))?;
        let quota = self.quota(id)?;
        self.announce_quota(&quota)?;
        self.quota_info(quota)
    }

    /// Mail an die Person bzw. an alle Mitglieder der Gruppe mit Konto; wer noch keines hat,
    /// wurde beim Aufnehmen in die Gruppe schon eingeladen
    fn announce_quota(&self, q: &Quota) -> Result<()> {
        let (recipients, group): (Vec<User>, Option<String>) = match (q.group_id, q.user_id) {
            (Some(g), _) => {
                let Some(g) = self.db.group(g)? else {
                    return Ok(());
                };
                let users = self
                    .db
                    .members(&g)?
                    .into_iter()
                    .filter_map(|(_, u)| u)
                    .collect();
                (users, Some(g.name))
            }
            (None, Some(u)) => (self.db.user(u)?.into_iter().collect(), None),
            (None, None) => return Ok(()),
        };
        for user in recipients.iter().filter(|u| u.active && !u.blocked) {
            let lang = self.db.language(user.id)?;
            lang.with(|| {
                let target = match &group {
                    Some(name) => crate::tr!("mail.target_group", name = name),
                    None => crate::tr!("mail.target_you"),
                };
                self.db.notify(
                    user.email.as_deref(),
                    lang,
                    Template::QuotaGranted,
                    &[
                        ("username", &user.username),
                        ("quota", &q.name),
                        ("target", &target),
                        ("describe", &q.describe()),
                        ("by", &self.signature()),
                    ],
                    None,
                )
            })?;
        }
        Ok(())
    }

    fn quota_info(&self, q: Quota) -> Result<QuotaInfo> {
        let target = match (q.group_id, q.user_id) {
            (Some(g), _) => self
                .db
                .group(g)?
                .map(|g| crate::tr!("quota.target_group", name = g.name)),
            (_, Some(u)) => self.username(Some(u))?,
            _ => None,
        };
        let keys = self
            .db
            .list_keys()?
            .iter()
            .filter(|k| k.quota_id == Some(q.id) && !k.revoked)
            .count();
        let usable = self.actor.may_use_quota(&q, &self.my_groups()?);
        Ok(QuotaInfo {
            target,
            owner: self.username(q.owner_id)?,
            keys,
            describe: q.describe(),
            usable,
            quota: q,
        })
    }

    /// Kontingente, die der Handelnde verwaltet oder nutzen darf
    pub fn list_quotas(&self) -> Result<Vec<QuotaInfo>> {
        let mine = self.my_groups()?;
        self.db
            .list_quotas()?
            .into_iter()
            .filter(|q| self.actor.may_see_quota(q, &mine))
            .map(|q| self.quota_info(q))
            .collect()
    }

    pub fn show_quota(&self, id: i64) -> Result<QuotaDetail> {
        let q = self.quota(id)?;
        if !self.actor.may_see_quota(&q, &self.my_groups()?) {
            return Err(forbidden(crate::tr!(
                "err.quota_hidden",
                who = self.who(),
                quota = q.name
            )));
        }
        let now = Local::now();
        // Wer verwaltet, sieht den Verbrauch aller; sonst nur den eigenen.
        let users: Vec<i64> = if self.actor.may_manage(q.owner_id) {
            let mut ids: Vec<i64> = self
                .db
                .quota_usage_by_user(id, Period::Total, now)?
                .into_iter()
                .map(|(u, _)| u)
                .collect();
            ids.dedup();
            ids
        } else {
            vec![self.actor.user_id().unwrap_or(0)]
        };
        // Bei einem gemeinsamen Kontingent steht der Topf der Gruppe unter Benutzer 0 vorn.
        let mut users = users;
        if q.shared {
            users.retain(|u| *u != 0);
            users.insert(0, 0);
        }
        let usage = users
            .into_iter()
            .map(|u| {
                let user = if u == 0 {
                    None
                } else {
                    self.username(Some(u))?
                };
                Ok(PersonUsage {
                    user,
                    group_total: q.shared && u == 0,
                    usage: self.db.usage_of(Scope::Quota(id, u), now)?.into(),
                })
            })
            .collect::<Result<_>>()?;
        Ok(QuotaDetail {
            info: self.quota_info(q)?,
            usage,
        })
    }

    pub fn remove_quota(&self, id: i64) -> Result<()> {
        let q = self.quota(id)?;
        if !self.actor.may_manage(q.owner_id) {
            return Err(forbidden(crate::tr!(
                "err.quota_not_managed",
                quota = q.name,
                who = self.who()
            )));
        }
        self.db
            .remove_quota(self.who(), id)
            .map_err(|e| invalid(format!("{e:#}")))
    }

    // Uncensored

    /// Ob der Handelnde die uncensored Modelle sieht: Administratoren, Lecturer mit Erlaubnis
    /// und wer ein zeitlich gültiges uncensored Kontingent zugeteilt hat
    pub fn sees_uncensored(&self) -> Result<bool> {
        match self.actor {
            Actor::System => Ok(true),
            Actor::User(u) if u.may_grant_uncensored() => Ok(true),
            Actor::User(u) => self
                .db
                .has_uncensored_quota(&u.username, u.id, crate::db::now()),
        }
    }

    pub fn uncensored_view(&self) -> Result<UncensoredView> {
        let sees = self.sees_uncensored()?;
        Ok(UncensoredView {
            sees,
            may_grant: self.actor.may_grant_uncensored(),
            models: if sees {
                self.db.uncensored_models()?
            } else {
                Vec::new()
            },
            notice: crate::tr!("unc.notice"),
        })
    }

    pub fn uncensored_overview(&self) -> Result<UncensoredOverview> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.unc_admin"))?;
        Ok(UncensoredOverview {
            models: self.db.uncensored_models()?,
            lecturers: self
                .db
                .lecturers()?
                .into_iter()
                .map(|(username, uncensored)| LecturerGrant {
                    username,
                    uncensored,
                })
                .collect(),
        })
    }

    /// Markiert ein Modell (engine/modell) als uncensored oder hebt das auf
    pub fn mark_uncensored(&self, model: &str, uncensored: bool) -> Result<()> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.unc_admin"))?;
        let (_, engine, model) = parse_model(model)?;
        self.db
            .set_model_uncensored(self.who(), &format!("{engine}/{model}"), uncensored)?;
        Ok(())
    }

    pub fn set_uncensored_permission(&self, username: &str, allowed: bool) -> Result<()> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.unc_grant_admin"))?;
        self.db
            .set_uncensored_permission(self.who(), username, allowed)
            .map_err(|e| invalid(format!("{e:#}")))
    }

    // Modellkatalog (Administratoren)

    /// Alle angebotenen Modelle mit Ein- und Ausgabe, Einsatzzweck und Erkennung
    pub fn model_catalog(&self, sched: &Scheduler) -> Result<Vec<CatalogModel>> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.catalog_admin"))?;
        let mut infos = self.db.model_infos()?;
        let marked = self.db.uncensored_models()?;
        Ok(sched
            .catalog_entries()
            .into_iter()
            .map(|(engine, model, nodes)| {
                let id = format!(
                    "{}/{}",
                    engine.as_str(),
                    engines::normalize_model(engine, &model)
                );
                let info = infos.remove(&id).unwrap_or_default();
                CatalogModel {
                    engine: engine.as_str(),
                    uncensored: marked.contains(&id),
                    purpose: info.purpose(Lang::current()).to_string(),
                    info,
                    id,
                    model,
                    nodes: nodes.into_iter().map(|(n, _)| n).collect(),
                }
            })
            .collect())
    }

    /// Legt Ein- und Ausgabe eines Modells fest (None: die Erkennung gilt) und seinen
    /// Einsatzzweck
    pub fn set_model_info(&self, sched: &Scheduler, input: &ModelInfoInput) -> Result<()> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.catalog_admin"))?;
        let (engine, engine_name, model) = parse_model(&input.model)?;
        if sched.nodes_offering(engine, &model).is_empty() {
            return Err(not_found(crate::tr!(
                "err.model_nowhere",
                engine_name = engine_name,
                model = model
            )));
        }
        // Ein- und Ausgabe gibt es nur zusammen von Hand
        let (inputs, outputs) = match (&input.input, &input.output) {
            (Some(i), Some(o)) => (
                Some(checked_modalities(i, &modalities::INPUTS)?),
                Some(checked_modalities(o, &modalities::OUTPUTS)?),
            ),
            (None, None) => (None, None),
            _ => return Err(invalid(crate::tr!("err.modality_empty"))),
        };
        // Je Sprache ein Text; nur Sprachen, die der Proxy kennt
        let mut purposes = BTreeMap::new();
        for (code, text) in &input.purposes {
            if !Lang::all().any(|l| l.code() == code) {
                return Err(invalid(crate::tr!("err.purpose_language", language = code)));
            }
            let text = text.trim();
            if text.chars().count() > modalities::MAX_PURPOSE {
                return Err(invalid(crate::tr!(
                    "err.model_purpose_long",
                    max = modalities::MAX_PURPOSE
                )));
            }
            purposes.insert(code.clone(), text.to_string());
        }
        self.db.set_model_info(
            self.who(),
            &format!("{engine_name}/{model}"),
            inputs,
            outputs,
            &purposes,
        )?;
        Ok(())
    }

    /// Fragt die Engines erneut nach allen Modellen; liefert, wie viele erkannt wurden
    pub async fn detect_modalities(&self, sched: &Scheduler) -> Result<usize> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.catalog_admin"))?;
        modalities::detect(sched, self.db, true).await
    }

    // Zeitplan (Administratoren)

    fn schedule_info(
        &self,
        sched: Option<&Scheduler>,
        e: Entry,
        now: DateTime<Local>,
    ) -> ScheduleInfo {
        let mb = match (&e.kind, sched) {
            (
                Kind::Pin {
                    node,
                    engine,
                    model,
                },
                Some(s),
            ) => match (s.node_index(node), Engine::parse(engine)) {
                (Some(n), Some(engine)) => Some(s.need_mb(n, engine, model)),
                _ => None,
            },
            _ => None,
        };
        let creator = e
            .created_by
            .and_then(|id| self.db.user(id).ok().flatten())
            .map(|u| u.username);
        let names = match &e.kind {
            Kind::Exclusive { users, groups, .. } => Some(ExclusiveNames {
                users: users
                    .iter()
                    .filter_map(|id| self.db.user(*id).ok().flatten())
                    .map(|u| u.username)
                    .collect(),
                groups: groups
                    .iter()
                    .filter_map(|id| self.db.group(*id).ok().flatten())
                    .map(|g| g.name)
                    .collect(),
            }),
            _ => None,
        };
        let subject = self.display_subject(&e);
        let editable = e.created_by.is_some() && e.created_by == self.my_id();
        ScheduleInfo {
            subject,
            describe: e.time.describe(),
            active: e.active_at(now),
            creator,
            editable,
            names,
            mb,
            entry: e,
        }
    }

    /// Gegenstand für die Anzeige: bei Exklusiv die Namen der Gruppen, Personen und Keys statt der IDs.
    /// Zu etwas Gehörtes, das es nicht mehr gibt, bleibt als #id stehen.
    fn display_subject(&self, e: &Entry) -> String {
        let Kind::Exclusive {
            keys,
            users,
            groups,
        } = &e.kind
        else {
            return e.subject();
        };
        let known_keys = self.db.list_keys().unwrap_or_default();
        [
            (!keys.is_empty()).then(|| {
                schedule::named_list(
                    keys,
                    &crate::tr!("sched.key_one"),
                    &crate::tr!("sched.key_many"),
                    |id| {
                        known_keys
                            .iter()
                            .find(|k| k.id == id)
                            .map(|k| k.name.clone())
                    },
                )
            }),
            (!users.is_empty()).then(|| {
                schedule::named_list(
                    users,
                    &crate::tr!("sched.user_one"),
                    &crate::tr!("sched.user_many"),
                    |id| self.db.user(id).ok().flatten().map(|u| u.username),
                )
            }),
            (!groups.is_empty()).then(|| {
                schedule::named_list(
                    groups,
                    &crate::tr!("sched.group_one"),
                    &crate::tr!("sched.group_many"),
                    |id| self.db.group(id).ok().flatten().map(|g| g.name),
                )
            }),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; ")
    }

    fn my_id(&self) -> Option<i64> {
        match self.actor {
            Actor::User(u) => Some(u.id),
            Actor::System => None,
        }
    }

    pub fn list_schedule(&self) -> Result<Vec<ScheduleInfo>> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.schedule_admin"))?;
        let now = Local::now();
        Ok(self
            .db
            .list_schedule()?
            .into_iter()
            .map(|e| self.schedule_info(None, e, now))
            .collect())
    }

    pub fn add_schedule(&self, sched: &Scheduler, input: &ScheduleInput) -> Result<ScheduleInfo> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.schedule_admin"))?;
        let now = Local::now();
        let entry = self.schedule_entry(sched, input, now)?;
        let mut all = self.db.list_schedule()?;
        all.push(entry.clone());
        check_schedule(sched, &all, now)?;
        let id = self.db.add_schedule(self.who(), &entry)?;
        let entry = Entry { id, ..entry };
        Ok(self.schedule_info(Some(sched), entry, now))
    }

    /// Einen eigenen Eintrag ersetzen; geprüft wird gegen den Zeitplan ohne die alte Fassung.
    pub fn update_schedule(
        &self,
        sched: &Scheduler,
        id: i64,
        input: &ScheduleInput,
    ) -> Result<ScheduleInfo> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.schedule_admin"))?;
        let now = Local::now();
        let mut all = self.db.list_schedule()?;
        let old = all
            .iter()
            .find(|e| e.id == id)
            .ok_or_else(|| not_found(crate::tr!("err.no_entry", id = id)))?;
        if old.created_by.is_none() || old.created_by != self.my_id() {
            return Err(forbidden(crate::tr!("err.own_entries")));
        }
        let entry = Entry {
            id,
            ..self.schedule_entry(sched, input, now)?
        };
        all.retain(|e| e.id != id);
        all.push(entry.clone());
        check_schedule(sched, &all, now)?;
        self.db.update_schedule(self.who(), &entry)?;
        Ok(self.schedule_info(Some(sched), entry, now))
    }

    fn schedule_entry(
        &self,
        sched: &Scheduler,
        input: &ScheduleInput,
        now: DateTime<Local>,
    ) -> Result<Entry> {
        let (kind, time) = match input {
            ScheduleInput::Pin { model, node, time } => {
                let (engine, engine_name, model) = parse_model(model)?;
                let offering = sched.nodes_offering(engine, &model);
                let node = match node {
                    Some(name) => {
                        let i = sched.node_index(name).ok_or_else(|| {
                            not_found(crate::tr!("err.unknown_node", name = name))
                        })?;
                        if !offering.contains(&i) {
                            return Err(not_found(crate::tr!(
                                "err.node_lacks_model",
                                name = name,
                                engine_name = engine_name,
                                model = model
                            )));
                        }
                        i
                    }
                    None => match offering.as_slice() {
                        [] => {
                            return Err(not_found(crate::tr!(
                                "err.model_nowhere",
                                engine_name = engine_name,
                                model = model
                            )));
                        }
                        [i] => *i,
                        several => {
                            return Err(invalid(crate::tr!(
                                "err.model_several_nodes",
                                engine_name = engine_name,
                                model = model,
                                nodes = several
                                    .iter()
                                    .map(|&i| sched.nodes[i].name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )));
                        }
                    },
                };
                if sched.budget(node).is_none() {
                    return Err(invalid(crate::tr!(
                        "err.memory_unknown",
                        node = sched.nodes[node].name
                    )));
                }
                (
                    Kind::Pin {
                        node: sched.nodes[node].name.clone(),
                        engine: engine_name,
                        model,
                    },
                    time,
                )
            }
            ScheduleInput::Exclusive {
                groups,
                users,
                keys,
                time,
            } => {
                if groups.is_empty() && users.is_empty() && keys.is_empty() {
                    return Err(invalid(crate::tr!("err.exclusive_whom")));
                }
                let known = self.db.list_keys()?;
                for id in keys {
                    if !known.iter().any(|k| k.id == *id && !k.revoked) {
                        return Err(not_found(crate::tr!("err.no_active_key", id = id)));
                    }
                }
                let groups = groups
                    .iter()
                    .map(|g| self.group(g).map(|g| g.id))
                    .collect::<Result<_>>()?;
                let users = users
                    .iter()
                    .map(|u| self.user(u).map(|u| u.id))
                    .collect::<Result<_>>()?;
                (
                    Kind::Exclusive {
                        keys: keys.clone(),
                        users,
                        groups,
                    },
                    time,
                )
            }
            ScheduleInput::Window { models, time } => (
                Kind::Window {
                    models: checked_models(sched, models)?,
                },
                time,
            ),
            ScheduleInput::Maintenance { node, time } => {
                if sched.node_index(node).is_none() {
                    return Err(not_found(crate::tr!("err.unknown_node_n", node = node)));
                }
                (Kind::Maintenance { node: node.clone() }, time)
            }
        };
        Ok(Entry {
            id: 0,
            kind,
            time: time.spec(now)?,
            note: time.note.clone(),
            created_by: self.my_id(),
        })
    }

    pub fn remove_schedule(&self, id: i64) -> Result<()> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.schedule_admin"))?;
        if !self.db.remove_schedule(self.who(), id)? {
            return Err(not_found(crate::tr!("err.no_entry", id = id)));
        }
        Ok(())
    }

    // DSGVO: Auskunft und Löschung (Administratoren)

    fn gdpr_subject(&self, username: &str) -> Result<User> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.gdpr_admin"))?;
        self.user(username)
    }

    /// Auskunft über sich selbst; das darf jede angemeldete Person
    pub fn gdpr_self_report(&self) -> Result<gdpr::Report> {
        let me = match self.actor {
            Actor::User(u) => u,
            Actor::System => {
                return Err(invalid(crate::tr!("err.self_report")));
            }
        };
        let report = gdpr::report(self.db, me)?;
        self.db.audit(
            self.who(),
            "gdpr.report",
            &crate::l!(
                "Datenauskunft über sich selbst erstellt ({})",
                "data access report about themselves created ({})",
                me.username
            ),
        )?;
        Ok(report)
    }

    /// Für die Rückfrage vor einer Löschung; anders als die Auskunft nicht im Audit-Log
    pub fn gdpr_preview(&self, username: &str) -> Result<gdpr::Report> {
        let user = self.gdpr_subject(username)?;
        gdpr::report(self.db, &user)
    }

    pub fn gdpr_report(&self, username: &str) -> Result<gdpr::Report> {
        let user = self.gdpr_subject(username)?;
        let report = gdpr::report(self.db, &user)?;
        self.db.audit(
            self.who(),
            "gdpr.report",
            &crate::l!(
                "Datenauskunft über {username} erstellt",
                "data access report about {username} created"
            ),
        )?;
        Ok(report)
    }

    pub fn gdpr_delete(&self, username: &str, confirm: &str) -> Result<gdpr::Deleted> {
        let user = self.gdpr_subject(username)?;
        if user.role == Role::Admin {
            return Err(forbidden(crate::tr!("err.admin_delete")));
        }
        if !gdpr::confirm_word_ok(confirm) {
            return Err(invalid(crate::tr!(
                "err.gdpr_confirm",
                word = crate::tr!("gdpr.confirm_word")
            )));
        }
        let deleted = gdpr::delete(self.db, &user, self.my_id())?;
        // Ohne Namen: die Person ist gelöscht.
        self.db.audit(
            self.who(),
            "gdpr.delete",
            &crate::l!(
                "Daten einer Person gelöscht (vorher Benutzer #{}, {}): {} Keys, {} Anfragen, {} Aufzeichnungen, {} Sitzungen; {} Gruppen und {} Kontingente übernommen", "data of a person deleted (formerly user #{}, {}): {} keys, {} requests, {} recordings, {} sessions; {} groups and {} quotas taken over",
                user.id,
                user.role.label(),
                deleted.keys,
                deleted.usage,
                deleted.recordings,
                deleted.sessions,
                deleted.groups_transferred,
                deleted.quotas_transferred
            ),
        )?;
        Ok(deleted)
    }

    // Rechner aus dem Pool nehmen (Administratoren)

    pub fn take_out_of_pool(&self, nodes: &[String], node: &str, reason: &str) -> Result<()> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.pool_out_admin"))?;
        if !nodes.iter().any(|n| n == node) {
            return Err(not_found(crate::tr!("err.unknown_node_n", node = node)));
        }
        self.db.pool_out(self.who(), node, reason.trim())
    }

    pub fn return_to_pool(&self, nodes: &[String], node: &str) -> Result<()> {
        self.actor
            .require(Role::Admin)
            .context(crate::tr!("err.pool_in_admin"))?;
        if !nodes.iter().any(|n| n == node) {
            return Err(not_found(crate::tr!("err.unknown_node_n", node = node)));
        }
        if !self.db.pool_in(self.who(), node)? {
            return Err(invalid(crate::tr!("err.not_manual", node = node)));
        }
        Ok(())
    }

    pub fn pool_list(&self) -> Result<Vec<PoolOut>> {
        self.actor.require(Role::Admin)?;
        self.db.pool_out_list()
    }

    // Aufzeichnungen: privat, nur der Inhaber des Keys

    fn me(&self) -> Result<&User> {
        match self.actor {
            Actor::User(u) => Ok(u),
            Actor::System => Err(forbidden(crate::tr!("err.rec_owner"))),
        }
    }

    fn own_key(&self, id: i64) -> Result<ApiKey> {
        let me = self.me()?;
        let k = self.key(id)?;
        if k.user_id != Some(me.id) {
            return Err(forbidden(crate::tr!(
                "err.key_not_yours",
                id = id,
                name = me.username
            )));
        }
        if k.revoked {
            return Err(invalid(crate::tr!("err.key_revoked", id = id)));
        }
        Ok(k)
    }

    fn recording_info(&self, mut r: Recording) -> RecordingInfo {
        let now = Local::now().timestamp();
        r.end_reason = r.end_reason.as_deref().map(crate::recording::end_reason);
        RecordingInfo {
            state: r.state(now),
            phase: r.phase(now),
            recording: r,
        }
    }

    pub fn start_recording(
        &self,
        key: i64,
        count: u32,
        cfg: &RecordingConfig,
        vault: &Vault,
    ) -> Result<RecordingInfo> {
        self.own_key(key)?;
        let me = self.me()?;
        let id = self
            .db
            .start_recording(&me.username, key, me.id, count, cfg, vault)
            .map_err(|e| invalid(format!("{e:#}")))?;
        Ok(self.recording_info(
            self.db
                .recording(id)?
                .with_context(|| crate::l!("Aufzeichnung verschwunden", "recording disappeared"))?,
        ))
    }

    pub fn stop_recording(&self, key: i64, cfg: &RecordingConfig) -> Result<RecordingInfo> {
        self.own_key(key)?;
        let rec = self
            .db
            .active_recording(key)?
            .ok_or_else(|| not_found(crate::tr!("err.no_rec_running", key = key)))?;
        self.db
            .end_recording(self.who(), rec.id, "vom Benutzer beendet", cfg)?;
        Ok(self.recording_info(
            self.db
                .recording(rec.id)?
                .with_context(|| crate::l!("Aufzeichnung verschwunden", "recording disappeared"))?,
        ))
    }

    pub fn list_recordings(&self) -> Result<Vec<RecordingInfo>> {
        let me = self.me()?;
        Ok(self
            .db
            .recordings_of(me.id)?
            .into_iter()
            .map(|r| self.recording_info(r))
            .collect())
    }

    /// Entschlüsselte Einträge einer fertigen Aufzeichnung. Ist der Download vollständig, muss
    /// der Aufrufer [`Service::recording_downloaded`] aufrufen.
    pub fn recording_lines(&self, id: i64, vault: &Vault) -> Result<Vec<String>> {
        let me = self.me()?;
        let r = self
            .db
            .recording(id)?
            .ok_or_else(|| not_found(crate::tr!("err.no_rec", id = id)))?;
        if r.user_id != me.id {
            return Err(forbidden(crate::tr!(
                "err.rec_not_yours",
                id = id,
                name = me.username
            )));
        }
        let now = Local::now().timestamp();
        if r.ended_at.is_none() {
            return Err(invalid(crate::tr!(
                "err.rec_running_still",
                id = id,
                state = r.state(now)
            )));
        }
        if r.deleted_at.is_some() || r.ready_until.is_none_or(|u| u <= now) {
            return Err(not_found(crate::tr!("err.rec_gone", id = id)));
        }
        self.db.recording_lines(id, vault)
    }

    pub fn recording_downloaded(&self, id: i64, grace: bool) -> Result<()> {
        // Löscht die Aufzeichnung — dieselbe Eigentumsprüfung wie beim Lesen, damit die
        // Methode auch außerhalb des Download-Storms niemandem fremde Aufzeichnungen löscht
        let me = self.me()?;
        let r = self
            .db
            .recording(id)?
            .ok_or_else(|| not_found(crate::tr!("err.no_rec", id = id)))?;
        if r.user_id != me.id {
            return Err(forbidden(crate::tr!(
                "err.rec_not_yours",
                id = id,
                name = me.username
            )));
        }
        self.db.recording_downloaded(self.who(), id, grace)
    }

    // Sitzungen der Verwaltungs-API

    pub fn create_session(&self, days: u32, note: &str) -> Result<(Session, String)> {
        let me = match self.actor {
            Actor::User(u) => u,
            Actor::System => {
                return Err(forbidden(crate::tr!("err.session_user")));
            }
        };
        if !(1..=365).contains(&days) {
            return Err(invalid(crate::tr!("err.session_days")));
        }
        let (id, token) = self.db.create_session(me, days, note)?;
        let session = self
            .db
            .sessions_of(me)?
            .into_iter()
            .find(|s| s.id == id)
            .with_context(|| crate::l!("Sitzung verschwunden", "session disappeared"))?;
        Ok((session, token))
    }

    pub fn list_sessions(&self) -> Result<Vec<Session>> {
        self.db.sessions_of(self.me()?)
    }

    pub fn revoke_session(&self, id: i64) -> Result<()> {
        if !self.db.revoke_session(self.me()?, id)? {
            return Err(not_found(crate::tr!("err.no_session", id = id)));
        }
        Ok(())
    }

    // Betrieb (Administratoren)

    /// Eine Seite des Audit-Logs, neueste zuerst; Suche wie `Db::audit_page`
    pub fn audit(
        &self,
        search: &str,
        codes: &[String],
        limit: u32,
        offset: u32,
    ) -> Result<Vec<AuditEntry>> {
        self.actor.require(Role::Admin)?;
        Ok(self
            .db
            .audit_page(search, codes, limit, offset)?
            .into_iter()
            .map(|(ts, actor, action, detail)| AuditEntry {
                ts,
                actor,
                action,
                detail,
            })
            .collect())
    }

    pub fn prune_usage(&self, days: u32) -> Result<usize> {
        self.actor.require(Role::Admin)?;
        self.db.prune_usage(self.who(), days)
    }

    // Dashboards

    pub fn personal_dashboard(&self) -> Result<PersonalDashboard> {
        let now = Local::now();
        let user = match self.actor {
            Actor::User(u) => Some(u.clone()),
            Actor::System => None,
        };
        let groups = match &user {
            Some(u) => self
                .db
                .groups_of(&u.username)?
                .into_iter()
                .map(|g| g.name)
                .collect(),
            None => Vec::new(),
        };
        let mine = self.my_groups()?;
        // Eigene Kontingente: zugeteilte mit dem eigenen Verbrauch
        let quotas = self
            .db
            .list_quotas()?
            .into_iter()
            .filter(|q| {
                (q.user_id.is_some() && q.user_id == self.actor.user_id())
                    || q.group_id.is_some_and(|g| mine.contains(&g))
            })
            .map(|q| {
                // Bei einem gemeinsamen Kontingent zählt der Topf der Gruppe.
                let me = self.actor.user_id().unwrap_or(0);
                let mut usage = Vec::new();
                if q.shared {
                    usage.push(PersonUsage {
                        user: None,
                        group_total: true,
                        usage: self.db.usage_of(Scope::Quota(q.id, 0), now)?.into(),
                    });
                }
                usage.push(PersonUsage {
                    user: user.as_ref().map(|u| u.username.clone()),
                    group_total: false,
                    usage: self.db.usage_of(Scope::Quota(q.id, me), now)?.into(),
                });
                Ok(QuotaDetail {
                    info: self.quota_info(q)?,
                    usage,
                })
            })
            .collect::<Result<_>>()?;
        let managed = if self.actor.role() >= Role::Lecturer {
            let groups = self
                .list_groups()?
                .into_iter()
                .filter(|g| self.actor.may_manage(g.group.owner_id))
                .collect();
            let quotas = self
                .db
                .list_quotas()?
                .into_iter()
                .filter(|q| self.actor.may_manage(q.owner_id))
                .map(|q| self.show_quota(q.id))
                .collect::<Result<_>>()?;
            Some(ManagedOverview { groups, quotas })
        } else {
            None
        };
        let system = if self.actor.role() >= Role::Admin {
            Some(SystemOverview {
                usage: self.db.usage_of(Scope::System, now)?.into(),
                hourly: self.db.hourly_usage(24, now)?,
                users: self.db.list_users()?.len(),
                keys: self.db.list_keys()?.iter().filter(|k| !k.revoked).count(),
            })
        } else {
            None
        };
        Ok(PersonalDashboard {
            user,
            groups,
            keys: self.own_keys()?,
            quotas,
            managed,
            system,
            uncensored: self.uncensored_view()?,
        })
    }
}

#[derive(Serialize)]
pub struct ExclusiveNames {
    pub users: Vec<String>,
    pub groups: Vec<String>,
}

/// Prüft den ganzen Zeitplan gegen Speicher und Überschneidungen
fn check_schedule(sched: &Scheduler, all: &[Entry], now: DateTime<Local>) -> Result<()> {
    let need = |e: &Entry| match &e.kind {
        Kind::Pin {
            node,
            engine,
            model,
        } => match (sched.node_index(node), Engine::parse(engine)) {
            (Some(n), Some(engine)) => sched.need_mb(n, engine, model),
            _ => 0,
        },
        _ => 0,
    };
    schedule::check_conflicts(all, now, need, |name| {
        sched
            .node_index(name)
            .and_then(|n| sched.budget(n))
            .unwrap_or(0)
    })
    .map_err(|e| {
        invalid(crate::tr!(
            "err.schedule_conflict",
            error = format!("{e:#}")
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Fehlermeldung eines Aufrufs, der scheitern muss
    fn error<T>(r: Result<T>) -> String {
        match r {
            Ok(_) => panic!("erwartet einen Fehler"),
            Err(e) => format!("{e:#}"),
        }
    }

    fn input<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
        serde_json::from_value(v).unwrap()
    }

    fn actor(db: &Db, name: &str, role: Role) -> Actor {
        db.create_user("system", name, None, role).unwrap();
        Actor::User(db.user_by_name(name).unwrap().unwrap())
    }

    #[test]
    fn password_set_by_an_admin_ends_the_sessions() {
        let db = Db::open(":memory:").unwrap();
        let admin = actor(&db, "chefin", Role::Admin);
        db.create_user("system", "anna", None, Role::User).unwrap();
        let anna = db.user_by_name("anna").unwrap().unwrap();
        let (_, token) = db.create_session(&anna, 7, "gestohlen").unwrap();
        Service::new(&db, &admin)
            .set_password("anna", "neues-passwort", None, 10)
            .unwrap();
        assert!(db.session_user(&token).unwrap().is_none());
    }

    /// Kontingent eines Lecturers, einer Person zugeteilt; mit Grenze, denn eines ohne alle
    /// Grenzen wirkt unbegrenzt und unterliegt einer eigenen Regel (siehe unten)
    fn quota(db: &Db, owner: i64, target: i64) -> i64 {
        let name = format!("q{}-{}", target, db.list_quotas().unwrap().len() + 1);
        db.create_quota(
            "system",
            &Quota {
                id: 0,
                name,
                time: TimeSpec::default(),
                models: None,
                tokens: Limits {
                    day: Some(100_000),
                    ..Default::default()
                },
                requests: Limits::default(),
                note: String::new(),
                owner_id: Some(owner),
                group_id: None,
                user_id: Some(target),
                shared: false,
                uncensored: false,
                purpose: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn quota_with_only_revoked_keys_can_be_removed() {
        let db = Db::open(":memory:").unwrap();
        let lecturer = actor(&db, "dozent", Role::Lecturer);
        let anna = db.create_user("system", "anna", None, Role::User).unwrap();
        let q = quota(&db, lecturer.user_id().unwrap(), anna);
        let (key, _) = db
            .create_key("system", "k", false, Some(q), Some(anna))
            .unwrap();
        assert!(
            db.remove_quota("system", q).is_err(),
            "gültiger Key hängt dran"
        );
        db.revoke_key("system", key).unwrap();
        db.remove_quota("system", q).unwrap();
        assert!(db.quota(q).unwrap().is_none());
    }

    #[test]
    fn quota_maximum_applies_only_with_retention() {
        // Die Höchstdauer von zwölf Monaten gibt es nur wegen der Löschfrist; eine private
        // Installation ohne Löschfrist legt Kontingente beliebig lange an
        for enabled in [false, true] {
            let db = std::sync::Arc::new(Db::open(":memory:").unwrap());
            db.expire_usage.set(enabled).unwrap();
            let sched = Scheduler::new(
                Vec::new(),
                crate::config::SchedulerConfig::default(),
                db.clone(),
            )
            .unwrap();
            let lecturer = actor(&db, "dozent", Role::Lecturer);
            db.create_user("system", "anna", None, Role::User).unwrap();
            let input = |name: &str, until: Option<&str>| QuotaInput {
                name: name.into(),
                group: None,
                user: Some("anna".into()),
                shared: false,
                tokens: Limits {
                    day: Some(1000),
                    ..Default::default()
                },
                requests: Limits::default(),
                models: None,
                uncensored: false,
                purpose: None,
                time: TimeInput {
                    until: until.map(Into::into),
                    ..Default::default()
                },
            };
            let svc = Service::new(&db, &lecturer);
            let long = svc.create_quota(&sched, &input("lang", Some("+500d")));
            assert_eq!(long.is_ok(), !enabled, "Löschfrist {enabled}");
            let open = svc.create_quota(&sched, &input("offen", None)).unwrap();
            assert_eq!(
                open.quota.time.until.is_some(),
                enabled,
                "Löschfrist {enabled}"
            );
        }
    }

    #[test]
    fn times_reach_at_most_five_years_ahead() {
        // Ein Beginn im Jahr 9999 ließe die Prüfung des Zeitplans Millionen Tage durchgehen
        let now = Local::now();
        let at = |from: &str| {
            TimeInput {
                from: Some(from.into()),
                ..Default::default()
            }
            .spec(now)
        };
        assert!(at("+1000d").is_ok());
        assert!(at("+2000d").is_err());
        assert!(at("9999-01-01").is_err());
        let until = TimeInput {
            until: Some("+2000d".into()),
            ..Default::default()
        };
        assert!(until.spec(now).is_err());
    }

    #[test]
    fn members_and_quotas_are_announced() {
        let db = Db::open(":memory:").unwrap();
        let lecturer = actor(&db, "dozent", Role::Lecturer);
        db.create_user("system", "mit", Some("mit@example.org"), Role::User)
            .unwrap();
        db.create_user("system", "ohne-adresse", None, Role::User)
            .unwrap();
        let svc = Service::new(&db, &lecturer);
        svc.create_group("ki").unwrap();
        let people = [
            ("mit".to_string(), None),
            ("ohne-adresse".to_string(), None),
            ("neu".to_string(), Some("neu@example.org".to_string())),
            ("unbekannt".to_string(), None),
        ];
        svc.add_members("ki", &people).unwrap();
        // Ein zweites Mal ändert nichts und schickt nichts
        svc.add_members("ki", &people[..1]).unwrap();
        let mails = db.outbox().unwrap();
        let to: Vec<_> = mails.iter().map(|m| m.to.as_deref().unwrap()).collect();
        assert_eq!(to, ["mit@example.org", "neu@example.org"]);
        assert!(mails[0].body.contains("dozent hat dich"));
        assert!(mails[1].subject.starts_with("Einladung"));

        let g = db.group_by_name("ki").unwrap().unwrap();
        let q = Quota {
            id: 0,
            name: "Praktikum".into(),
            time: TimeSpec::default(),
            models: None,
            tokens: Limits::default(),
            requests: Limits::default(),
            note: String::new(),
            owner_id: lecturer.user_id(),
            group_id: Some(g.id),
            user_id: None,
            shared: false,
            uncensored: false,
            purpose: None,
        };
        svc.announce_quota(&q).unwrap();
        let mails = db.outbox().unwrap();
        assert_eq!(mails.len(), 3, "nur Mitglieder mit Konto und Adresse");
        assert_eq!(mails[2].subject, "Neues Kontingent: Praktikum");
        assert!(mails[2].body.contains("deiner Gruppe „ki“"));
    }

    #[test]
    fn unlimited_keys_need_ownership() {
        let db = Db::open(":memory:").unwrap();
        let lecturer = actor(&db, "dozent", Role::Lecturer);
        let student = actor(&db, "student", Role::User);
        let admin = actor(&db, "admin", Role::Admin);
        let (lecturer_id, student_id) = (lecturer.user_id().unwrap(), student.user_id().unwrap());
        let q = quota(&db, lecturer_id, student_id);
        let (key, _) = db
            .create_key("system", "student", false, Some(q), Some(student_id))
            .unwrap();

        // Der Wegfall des Kontingents ist eine Erweiterung: kein Fremder darf sie vornehmen,
        // auch nicht der Lecturer des Kontingents und nicht die Administration.
        assert!(
            Service::new(&db, &lecturer)
                .set_key_quota(key, None)
                .is_err(),
            "Lecturer macht fremden Key unbegrenzt"
        );
        assert!(
            Service::new(&db, &admin).set_key_quota(key, None).is_err(),
            "Administrator macht fremden Key unbegrenzt"
        );
        // Der Inhaber selbst dürfte es nur ab Lecturer
        assert!(
            Service::new(&db, &student)
                .set_key_quota(key, None)
                .is_err(),
            "User-Stellen bleibt verboten"
        );
        // Der Betreiber auf der Kommandozeile kann es immer
        assert!(
            Service::new(&db, &Actor::System)
                .set_key_quota(key, None)
                .is_ok()
        );
    }

    #[test]
    fn owner_can_widen_own_key() {
        let db = Db::open(":memory:").unwrap();
        let lecturer = actor(&db, "dozent", Role::Lecturer);
        let lecturer_id = lecturer.user_id().unwrap();
        let q = quota(&db, lecturer_id, lecturer_id);
        let (key, _) = db
            .create_key("system", "eigen", false, Some(q), Some(lecturer_id))
            .unwrap();
        assert!(
            Service::new(&db, &lecturer)
                .set_key_quota(key, None)
                .is_ok()
        );
    }

    #[test]
    fn assigning_a_quota_stays_management() {
        // Das Begrenzen bleibt bei der Regel zum Widerrufen: der Lecturer des Kontingents darf
        // Keys auf seine Kontingente setzen, auch fremde.
        let db = Db::open(":memory:").unwrap();
        let lecturer = actor(&db, "dozent", Role::Lecturer);
        let student = actor(&db, "student", Role::User);
        let (lecturer_id, student_id) = (lecturer.user_id().unwrap(), student.user_id().unwrap());
        let (key, _) = db
            .create_key("system", "student", false, None, Some(student_id))
            .unwrap();
        let q = quota(&db, lecturer_id, student_id);
        // Der Lecturer kennt den Key noch nicht (kein Kontingent daran) und darf ihn nicht anfassen
        assert!(
            Service::new(&db, &lecturer)
                .set_key_quota(key, Some(q))
                .is_err()
        );
        // Ein Key auf seinem Kontingent darf er auf ein anderes seiner Kontingente setzen
        let q2 = quota(&db, lecturer_id, student_id);
        let (key2, _) = db
            .create_key("system", "student2", false, Some(q), Some(student_id))
            .unwrap();
        assert!(
            Service::new(&db, &lecturer)
                .set_key_quota(key2, Some(q2))
                .is_ok()
        );
    }

    #[test]
    fn a_quota_without_limits_is_unlimited_too() {
        // Die Lücke: check_usage lässt ein Kontingent ohne alle Mengengrenzen durch; wer fremde
        // Keys widerrufen darf, konnte sich so ein Kontingent anlegen und zuweisen — derselbe
        // Effekt wie unbegrenzt stellen, über eine Kontingent-ID. Es folgt nun derselben Regel
        let db = Db::open(":memory:").unwrap();
        let lecturer = actor(&db, "dozent", Role::Lecturer);
        let student = actor(&db, "student", Role::User);
        let (lecturer_id, student_id) = (lecturer.user_id().unwrap(), student.user_id().unwrap());
        let open = db
            .create_quota(
                "system",
                &Quota {
                    id: 0,
                    name: "ohne-grenzen".into(),
                    time: TimeSpec::default(),
                    models: None,
                    tokens: Limits::default(),
                    requests: Limits::default(),
                    note: String::new(),
                    owner_id: Some(lecturer_id),
                    group_id: None,
                    user_id: Some(student_id),
                    shared: false,
                    uncensored: false,
                    purpose: None,
                },
            )
            .unwrap();
        // Der Key hängt an einem begrenzten Kontingent des Lecturers, damit er ihn überhaupt
        // anfassen darf (may_revoke) — und genau dann scheitert die grenzenlose Zuweisung
        let q = quota(&db, lecturer_id, student_id);
        let (key, _) = db
            .create_key("system", "student", false, Some(q), Some(student_id))
            .unwrap();
        assert!(
            Service::new(&db, &lecturer)
                .set_key_quota(key, Some(open))
                .is_err(),
            "Lecturer macht fremden Key grenzenlos"
        );
        // Der Betreiber auf der Kommandozeile kann es
        assert!(
            Service::new(&db, &Actor::System)
                .set_key_quota(key, Some(open))
                .is_ok()
        );
    }

    /// Ein uncensored Kontingent eines Lecturers für eine Person
    fn uncensored_quota(db: &Db, owner: i64, target: i64) -> i64 {
        db.create_quota(
            "system",
            &Quota {
                id: 0,
                name: format!("u{}-{}", target, db.list_quotas().unwrap().len() + 1),
                time: TimeSpec::default(),
                models: None,
                tokens: Limits {
                    day: Some(100_000),
                    ..Default::default()
                },
                requests: Limits::default(),
                note: String::new(),
                owner_id: Some(owner),
                group_id: None,
                user_id: Some(target),
                shared: false,
                uncensored: true,
                purpose: Some("Penetrationstest im Praktikum".into()),
            },
        )
        .unwrap()
    }

    fn uncensored_key(name: &str, quota_id: Option<i64>, purpose: Option<&str>) -> KeyInput {
        KeyInput {
            name: name.into(),
            quota_id,
            is_super: false,
            owner: None,
            uncensored: true,
            purpose: purpose.map(str::to_string),
        }
    }

    /// Das Konto frisch aus der Datenbank, etwa nach einer geänderten Erlaubnis
    fn reload(db: &Db, name: &str) -> Actor {
        Actor::User(db.user_by_name(name).unwrap().unwrap())
    }

    #[test]
    fn own_uncensored_keys_need_permission_purpose_and_confirmation() {
        let db = Db::open(":memory:").unwrap();
        db.create_user(
            "system",
            "dozent",
            Some("dozent@example.org"),
            Role::Lecturer,
        )
        .unwrap();
        let lecturer = reload(&db, "dozent");
        let purpose = Some("Red Team im abgesprochenen Pentest");
        assert!(
            Service::new(&db, &lecturer)
                .create_key(&uncensored_key("u", None, purpose), Some("Passkey"))
                .is_err(),
            "ohne Erlaubnis"
        );
        db.set_uncensored_permission("admin", "dozent", true)
            .unwrap();
        let lecturer = reload(&db, "dozent");
        let svc = Service::new(&db, &lecturer);
        assert!(
            svc.create_key(&uncensored_key("u", None, None), Some("Passkey"))
                .is_err(),
            "ohne Zweck"
        );
        assert!(
            svc.create_key(&uncensored_key("u", None, purpose), None)
                .is_err(),
            "ohne Bestätigung"
        );
        let mut for_other = uncensored_key("u", None, purpose);
        for_other.owner = Some("dozent".into());
        assert!(svc.create_key(&for_other, Some("Passkey")).is_err());
        let key = svc
            .create_key(&uncensored_key("u", None, purpose), Some("Passkey"))
            .unwrap();
        let caller = db.authenticate(&key.key).unwrap().unwrap();
        assert!(caller.uncensored);
        // Hinweis per Mail, Zweck und Bestätigung im Audit-Log
        let mails = db.outbox().unwrap();
        assert_eq!(mails.len(), 1);
        assert!(mails[0].body.contains("Red Team im abgesprochenen Pentest"));
        let (_, _, action, detail) = db.audit_log(1).unwrap().remove(0);
        assert_eq!(action, "key.create.uncensored");
        assert!(detail.contains("Zweck: Red Team") && detail.contains("bestätigt mit Passkey"));

        // Ohne Erlaubnis gilt der eigene Key nicht mehr
        db.set_uncensored_permission("admin", "dozent", false)
            .unwrap();
        assert!(db.authenticate(&key.key).unwrap().is_err());
        db.set_uncensored_permission("admin", "dozent", true)
            .unwrap();
        assert!(db.authenticate(&key.key).unwrap().is_ok());
    }

    #[test]
    fn administrators_need_no_confirmation_and_get_no_mail() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "admin", Some("admin@example.org"), Role::Admin)
            .unwrap();
        let admin = reload(&db, "admin");
        let key = Service::new(&db, &admin)
            .create_key(
                &uncensored_key("u", None, Some("KI-Forschung zu Jailbreaks")),
                None,
            )
            .unwrap();
        assert!(db.authenticate(&key.key).unwrap().unwrap().uncensored);
        assert!(db.outbox().unwrap().is_empty());
    }

    #[test]
    fn assigned_uncensored_quotas_outlive_the_lecturers_permission() {
        let db = Db::open(":memory:").unwrap();
        let lecturer = actor(&db, "dozent", Role::Lecturer);
        let student = actor(&db, "student", Role::User);
        let (lecturer_id, student_id) = (lecturer.user_id().unwrap(), student.user_id().unwrap());
        let uq = uncensored_quota(&db, lecturer_id, student_id);
        let normal = quota(&db, lecturer_id, student_id);
        let svc = Service::new(&db, &student);
        assert!(svc.sees_uncensored().unwrap(), "zugeteiltes Kontingent");
        // Gegen ein uncensored Kontingent nur ein uncensored Key, und umgekehrt
        let mut plain = uncensored_key("n", Some(uq), None);
        plain.uncensored = false;
        assert!(svc.create_key(&plain, None).is_err());
        assert!(
            svc.create_key(&uncensored_key("u", Some(normal), None), Some("Passkey"))
                .is_err()
        );
        assert!(
            svc.create_key(
                &uncensored_key("u", None, Some("ohne Kontingent ...")),
                Some("Passkey")
            )
            .is_err(),
            "User haben keine eigenen"
        );
        let key = svc
            .create_key(
                &uncensored_key("u", Some(uq), None),
                Some("Authenticator-App"),
            )
            .unwrap();
        // Der Lecturer hatte nie eine Erlaubnis: das Kontingent gilt trotzdem
        assert!(db.authenticate(&key.key).unwrap().unwrap().uncensored);
        let mails = db.outbox().unwrap();
        assert!(mails.is_empty(), "ohne Adresse keine Mail");

        // Keys wechseln nicht die Art
        let (plain_key, _) = db
            .create_key("system", "n", false, Some(normal), Some(student_id))
            .unwrap();
        let system = Service::new(&db, &Actor::System);
        assert!(system.set_key_quota(plain_key, Some(uq)).is_err());
        assert!(system.set_key_quota(key.id, Some(normal)).is_err());
        let uq2 = uncensored_quota(&db, lecturer_id, student_id);
        assert!(system.set_key_quota(key.id, Some(uq2)).is_ok());
    }

    #[test]
    fn others_do_not_see_uncensored_models() {
        let db = Db::open(":memory:").unwrap();
        db.set_model_uncensored("admin", "ollama/frei:latest", true)
            .unwrap();
        let student = actor(&db, "student", Role::User);
        let lecturer = actor(&db, "dozent", Role::Lecturer);
        let admin = actor(&db, "admin", Role::Admin);
        assert!(!Service::new(&db, &student).sees_uncensored().unwrap());
        assert!(
            Service::new(&db, &student)
                .uncensored_view()
                .unwrap()
                .models
                .is_empty()
        );
        assert!(!Service::new(&db, &lecturer).sees_uncensored().unwrap());
        assert!(Service::new(&db, &admin).sees_uncensored().unwrap());
        db.set_uncensored_permission("admin", "dozent", true)
            .unwrap();
        assert!(
            Service::new(&db, &reload(&db, "dozent"))
                .sees_uncensored()
                .unwrap()
        );
        // Ein abgelaufenes Kontingent zählt nicht
        let (lecturer_id, student_id) = (lecturer.user_id().unwrap(), student.user_id().unwrap());
        let q = uncensored_quota(&db, lecturer_id, student_id);
        assert!(Service::new(&db, &student).sees_uncensored().unwrap());
        db.conn()
            .execute(
                "UPDATE quotas SET valid_until = ?1 WHERE id = ?2",
                rusqlite::params![crate::db::now() - 10, q],
            )
            .unwrap();
        assert!(!Service::new(&db, &student).sees_uncensored().unwrap());
    }

    #[test]
    fn messages_follow_the_language() {
        let db = Db::open(":memory:").unwrap();
        let svc = Service::new(&db, &Actor::System);
        let en = crate::i18n::Lang::parse("en").unwrap();
        let err = en.with(|| svc.show_group("fehlt").err().unwrap());
        assert_eq!(format!("{err:#}"), "no group fehlt");
        let err = svc.show_group("fehlt").err().unwrap();
        assert_eq!(format!("{err:#}"), "keine Gruppe fehlt");
    }

    #[test]
    fn time_input_rejects_impossible_periods() {
        let now = Local::now();
        let spec = |v: serde_json::Value| input::<TimeInput>(v).spec(now);
        assert!(error(spec(json!({ "until": "+2000d" }))).contains(&crate::tr!("err.five_years")));
        assert!(
            error(spec(json!({ "from": "+2h", "until": "+1h" })))
                .contains(&crate::tr!("err.end_after_start"))
        );
        assert!(error(spec(json!({ "until": "2001-01-01" }))).contains(&crate::tr!("err.in_past")));
        assert!(!error(spec(json!({ "weekly": "xyz" }))).is_empty());
        assert!(!error(spec(json!({ "weekly": "mo", "time": "25:00-26:00" }))).is_empty());
        assert!(
            error(spec(json!({ "time": "10:00-12:00" })))
                .contains(&crate::tr!("err.time_needs_days"))
        );
        assert!(error(spec(json!({ "every": 2 }))).contains(&crate::tr!("err.rhythm_weekly")));
        assert!(
            error(spec(json!({ "weekly": "mo", "every": 0 })))
                .contains(&crate::tr!("err.rhythm_range"))
        );
        assert!(
            error(spec(json!({ "weekly": "mo", "every": 53 })))
                .contains(&crate::tr!("err.rhythm_range"))
        );
        assert!(
            error(spec(json!({ "weekly": "mo", "every": 2 })))
                .contains(&crate::tr!("err.rhythm_start"))
        );
        let ok =
            spec(json!({ "weekly": "mo,mi", "time": "08:00-10:00", "every": 2, "from": "+1d" }))
                .unwrap();
        assert_eq!(ok.weekly.unwrap().every, 2);
    }

    #[test]
    fn user_and_password_rules() {
        let db = Db::open(":memory:").unwrap();
        let admin = actor(&db, "chefin", Role::Admin);
        let svc = Service::new(&db, &admin);
        let reserved = error(svc.add_user(&input(json!({ "username": "System" }))));
        assert!(reserved.contains("system"), "{reserved}");
        assert!(
            error(svc.update_user(
                "chefin",
                &UserPatch {
                    active: Some(false),
                    ..Default::default()
                }
            ))
            .contains(&crate::tr!("err.disable_self"))
        );
        let anna = actor(&db, "anna", Role::User);
        let as_anna = Service::new(&db, &anna);
        assert!(
            error(as_anna.set_password("chefin", "lang-genug-1", None, 4))
                .contains(&crate::tr!("err.own_password"))
        );
        assert!(
            error(as_anna.set_password("anna", "kurz", None, 10))
                .contains(&crate::tr!("err.password_min_len", min_length = 10))
        );
        assert!(
            error(as_anna.set_password("anna", &"x".repeat(MAX_PASSWORD_BYTES + 1), None, 4))
                .contains(&crate::tr!("err.password_long"))
        );
        // Das erste eigene Passwort braucht kein bisheriges, jedes weitere schon
        as_anna.set_password("anna", "erstes-pw", None, 4).unwrap();
        assert!(
            error(as_anna.set_password("anna", "zweites-pw", Some("falsch"), 4))
                .contains(&crate::tr!("err.password_current_wrong"))
        );
        as_anna
            .set_password("anna", "zweites-pw", Some("erstes-pw"), 4)
            .unwrap();
        // Konten aus dem Verzeichnis haben das Passwort dort
        db.create_user("system", "lena", None, Role::User).unwrap();
        db.set_source("lena", "ldap").unwrap();
        let lena = Actor::User(db.user_by_name("lena").unwrap().unwrap());
        assert!(
            error(Service::new(&db, &lena).set_password("lena", "lena-pw-1", None, 4))
                .contains(&crate::tr!("err.password_directory"))
        );
    }

    #[test]
    fn key_rules() {
        let db = Db::open(":memory:").unwrap();
        let admin = actor(&db, "chefin", Role::Admin);
        let svc = Service::new(&db, &admin);
        assert!(
            error(svc.create_key(&input(json!({ "name": "  " })), None))
                .contains(&crate::tr!("err.key_name"))
        );
        assert!(
            error(svc.create_key(
                &input(
                    json!({ "name": "x", "is_super": true, "uncensored": true, "purpose": "Test" })
                ),
                None
            ))
            .contains(&crate::tr!("err.super_anything"))
        );
        assert!(
            error(svc.create_key(
                &input(json!({ "name": " ", "uncensored": true, "purpose": "Penetrationstest im Labor" })),
                None
            ))
            .contains(&crate::tr!("err.key_name"))
        );
        let key = svc
            .create_key(&input(json!({ "name": "k" })), None)
            .unwrap();
        svc.revoke_key(key.id).unwrap();
        assert!(
            error(svc.revoke_key(key.id)).contains(&crate::tr!("err.already_revoked", id = key.id))
        );
    }

    #[test]
    fn quota_rules() {
        let db = std::sync::Arc::new(Db::open(":memory:").unwrap());
        let sched = Scheduler::new(
            Vec::new(),
            crate::config::SchedulerConfig::default(),
            db.clone(),
        )
        .unwrap();
        let lecturer = actor(&db, "dozent", Role::Lecturer);
        let svc = Service::new(&db, &lecturer);
        svc.create_group("kurs").unwrap();
        db.create_user("system", "anna", None, Role::User).unwrap();
        let create = |v: serde_json::Value| svc.create_quota(&sched, &input(v));
        assert!(
            error(create(
                json!({ "name": "q", "group": "kurs", "user": "anna" })
            ))
            .contains(&crate::tr!("err.group_or_person"))
        );
        assert!(
            error(create(
                json!({ "name": "q", "user": "anna", "shared": true })
            ))
            .contains(&crate::tr!("err.shared_group"))
        );
        assert!(
            error(create(json!({ "name": "q", "user": "anna", "models": [] })))
                .contains(&crate::tr!("err.pick_model"))
        );
        let q = create(json!({ "name": "q", "user": "anna", "requests": { "day": 5 } })).unwrap();
        // Eine andere Person sieht das Kontingent nicht
        let ben = actor(&db, "ben", Role::User);
        let hidden = error(Service::new(&db, &ben).show_quota(q.quota.id));
        assert!(hidden.contains("ben") && hidden.contains("q"), "{hidden}");
    }

    #[test]
    fn schedule_rules() {
        let db = std::sync::Arc::new(Db::open(":memory:").unwrap());
        let sched = Scheduler::new(
            Vec::new(),
            crate::config::SchedulerConfig::default(),
            db.clone(),
        )
        .unwrap();
        let chefin = actor(&db, "chefin", Role::Admin);
        let svc = Service::new(&db, &chefin);
        db.create_user("system", "anna", None, Role::User).unwrap();
        let add = |v: serde_json::Value| svc.add_schedule(&sched, &input(v));
        assert!(
            error(add(json!({ "kind": "exclusive", "until": "+1h" })))
                .contains(&crate::tr!("err.exclusive_whom"))
        );
        assert!(
            error(add(
                json!({ "kind": "exclusive", "keys": [999], "until": "+1h" })
            ))
            .contains(&crate::tr!("err.no_active_key", id = 999))
        );
        assert!(
            error(add(
                json!({ "kind": "pin", "model": "ollama/x", "node": "gibts", "until": "+1h" })
            ))
            .contains(&crate::tr!("err.unknown_node", name = "gibts"))
        );
        let entry =
            add(json!({ "kind": "exclusive", "users": ["anna"], "from": "+1h", "until": "+2h" }))
                .unwrap();
        // Einträge ändert nur, wer sie angelegt hat
        let other = actor(&db, "zweite", Role::Admin);
        let change =
            json!({ "kind": "exclusive", "users": ["anna"], "from": "+1h", "until": "+3h" });
        assert!(
            error(Service::new(&db, &other).update_schedule(
                &sched,
                entry.entry.id,
                &input(change.clone())
            ))
            .contains(&crate::tr!("err.own_entries"))
        );
        svc.update_schedule(&sched, entry.entry.id, &input(change))
            .unwrap();
    }
}
