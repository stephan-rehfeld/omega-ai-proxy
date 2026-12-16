//! Datenauskunft (Art. 15 DSGVO) und Löschung (Art. 17 DSGVO) für eine Person.
//!
//! Die Auskunft enthält alles, was der Proxy über die Person speichert, aber nichts über andere:
//! Namen und E-Mail-Adressen anderer Personen werden geschwärzt, Notizen fremder Einträge
//! weggelassen. Die Löschung entfernt die Daten der Person; wo andere betroffen sind (ihre
//! Gruppen, Kontingente, das Audit-Log), wird übertragen oder pseudonymisiert statt gelöscht.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use chrono::{Local, TimeZone};
use rusqlite::params;
use serde::Serialize;

use crate::{
    accounts::{Role, User},
    db::{Db, now},
};

/// Steht im Audit-Log anstelle anderer Personen und gelöschter Personen
#[cfg(test)]
pub const OTHER: &str = "[andere Person]";

/// Platzhalter für andere Personen in der Auskunft, in der aktuellen Sprache
fn other() -> String {
    crate::tr!("gdpr.other")
}
pub const DELETED: &str = "[gelöschte Person]";
/// Wort, das zur Bestätigung einer Löschung eingetippt werden muss
pub const CONFIRM_WORD: &str = "LÖSCHEN";

/// Das Bestätigungswort in einer der Sprachen, etwa LÖSCHEN oder DELETE
pub fn confirm_word_ok(confirm: &str) -> bool {
    confirm == CONFIRM_WORD
        || crate::i18n::Lang::all().any(|l| confirm == l.text("gdpr.confirm_word"))
}

#[derive(Serialize)]
pub struct Report {
    pub generated_at: i64,
    /// Nach so vielen Monaten löscht der Proxy die Metadaten der Anfragen; ohne Löschfrist leer
    pub usage_retention_months: Option<u32>,
    pub user: User,
    pub created_at: i64,
    pub has_password: bool,
    pub has_totp: bool,
    /// Gewählte Darstellung der Oberfläche: "light" oder "dark"
    pub theme: &'static str,
    pub passkeys: Vec<PasskeyLine>,
    pub memberships: Vec<Membership>,
    pub owned_groups: Vec<OwnedGroup>,
    pub quotas_assigned: Vec<QuotaLine>,
    pub quotas_owned: Vec<QuotaLine>,
    pub keys: Vec<KeyLine>,
    pub sessions: Vec<SessionLine>,
    pub usage: Vec<UsageLine>,
    /// Anfragen vergangener Tage, zusammengefasst je Tag bzw. Woche (siehe `rollup`)
    pub usage_summary: Vec<UsageSummaryLine>,
    pub counters: Vec<CounterLine>,
    pub recordings: Vec<RecordingLine>,
    pub schedule: Vec<ScheduleLine>,
    pub pool: Vec<PoolLine>,
    pub audit: Vec<AuditLine>,
    pub outbox: Vec<MailLine>,
}

#[derive(Serialize)]
pub struct Membership {
    pub group: String,
    pub added_at: i64,
}

#[derive(Serialize)]
pub struct OwnedGroup {
    pub name: String,
    pub created_at: i64,
    pub members: i64,
}

#[derive(Serialize)]
pub struct QuotaLine {
    pub name: String,
    pub describe: String,
    /// Für zugeteilte: wie (direkt oder über eine Gruppe); für eigene: an wen
    pub relation: String,
}

#[derive(Serialize)]
pub struct KeyLine {
    pub name: String,
    pub prefix: String,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
    pub is_super: bool,
    pub quota: Option<String>,
}

#[derive(Serialize)]
pub struct PasskeyLine {
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

#[derive(Serialize)]
pub struct SessionLine {
    pub prefix: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub revoked_at: Option<i64>,
    pub note: String,
}

#[derive(Serialize)]
pub struct UsageLine {
    pub ts: i64,
    pub key: String,
    pub engine: String,
    pub model: Option<String>,
    pub path: String,
    pub status: i64,
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub duration_ms: i64,
    pub wait_load_ms: Option<i64>,
    pub wait_queue_ms: Option<i64>,
    pub aborted: bool,
}

#[derive(Serialize)]
pub struct UsageSummaryLine {
    /// "day" oder "week"
    pub span: String,
    pub start: i64,
    pub key: String,
    pub engine: String,
    pub model: Option<String>,
    pub requests: i64,
    pub answered: i64,
    pub aborted: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub duration_ms: i64,
}

#[derive(Serialize)]
pub struct CounterLine {
    pub scope: String,
    pub period: String,
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

#[derive(Serialize)]
pub struct RecordingLine {
    pub id: i64,
    pub key: String,
    pub count: i64,
    pub written: i64,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub end_reason: Option<String>,
    pub ready_until: Option<i64>,
    pub downloaded_at: Option<i64>,
    pub deleted_at: Option<i64>,
    /// Noch gespeicherte, verschlüsselte Einträge
    pub stored: i64,
}

#[derive(Serialize)]
pub struct ScheduleLine {
    pub relation: String,
    pub kind: String,
    pub describe: String,
    pub note: Option<String>,
}

#[derive(Serialize)]
pub struct PoolLine {
    pub node: String,
    pub reason: String,
    pub since: i64,
}

#[derive(Serialize)]
pub struct AuditLine {
    pub ts: i64,
    pub actor: String,
    pub action: String,
    pub detail: String,
}

#[derive(Serialize)]
pub struct MailLine {
    pub ts: i64,
    pub subject: String,
    pub sent_at: Option<i64>,
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

/// Positionen, an denen `word` als ganzes Wort vorkommt
fn word_positions(hay: &str, word: &str) -> Vec<usize> {
    if word.is_empty() {
        return Vec::new();
    }
    hay.match_indices(word)
        .map(|(i, _)| i)
        .filter(|&i| {
            let before = hay[..i].chars().next_back();
            let after = hay[i + word.len()..].chars().next();
            !before.is_some_and(is_name_char) && !after.is_some_and(is_name_char)
        })
        .collect()
}

fn contains_word(hay: &str, word: &str) -> bool {
    !word_positions(hay, word).is_empty()
}

fn replace_word(hay: &str, word: &str, with: &str) -> String {
    let mut out = String::with_capacity(hay.len());
    let mut last = 0;
    for i in word_positions(hay, word) {
        if i < last {
            continue;
        }
        out.push_str(&hay[last..i]);
        out.push_str(with);
        last = i + word.len();
    }
    out.push_str(&hay[last..]);
    out
}

/// Namen und E-Mail-Adressen anderer Personen schwärzen, die eigenen (`true`) stehen lassen. An
/// jeder Wortgrenze gewinnt der längste passende Name: so ersetzt weder ein kürzerer Name einen
/// Teil eines längeren, noch bleibt ein fremder Name stehen, der im eigenen vorkommt (`anna` bei
/// `anna-maria`), noch ein fremder, der den eigenen enthält (`anna.mueller@…` bei `anna`).
/// `names` ist nach Länge absteigend sortiert.
fn redact(text: &str, names: &[(String, bool)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(c) = text[i..].chars().next() {
        let word_start = !text[..i].chars().next_back().is_some_and(is_name_char);
        let hit = word_start
            .then(|| {
                names.iter().find(|(name, _)| {
                    !name.is_empty()
                        && text[i..].starts_with(name.as_str())
                        && !text[i + name.len()..]
                            .chars()
                            .next()
                            .is_some_and(is_name_char)
                })
            })
            .flatten();
        match hit {
            Some((name, own)) => {
                if *own {
                    out.push_str(name);
                } else {
                    out.push_str(&other());
                }
                i += name.len();
            }
            None => {
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    out
}

fn system_actor(actor: &str) -> bool {
    matches!(
        actor,
        "system" | "scheduler" | "cli" | "ldap" | "ldap-abgleich"
    )
}

pub fn report(db: &Db, user: &User) -> Result<Report> {
    let conn = db.read();
    let id = user.id;
    let (created_at, has_password, light): (i64, bool, bool) = conn.query_row(
        "SELECT created_at, password_hash IS NOT NULL, theme IS 'light' FROM users WHERE id = ?1",
        params![id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;

    let has_totp: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM totp WHERE user_id = ?1 AND confirmed = 1)",
        params![id],
        |r| r.get(0),
    )?;
    let passkeys: Vec<PasskeyLine> = conn
        .prepare(
            "SELECT name, created_at, last_used_at FROM passkeys WHERE user_id = ?1 ORDER BY id",
        )?
        .query_map(params![id], |r| {
            Ok(PasskeyLine {
                name: r.get(0)?,
                created_at: r.get(1)?,
                last_used_at: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let memberships: Vec<Membership> = conn
        .prepare(
            "SELECT g.name, m.added_at FROM group_members m JOIN groups g ON g.id = m.group_id
             WHERE m.username = ?1 ORDER BY g.name",
        )?
        .query_map(params![user.username], |r| {
            Ok(Membership {
                group: r.get(0)?,
                added_at: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let my_groups: Vec<i64> = conn
        .prepare("SELECT group_id FROM group_members WHERE username = ?1")?
        .query_map(params![user.username], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let owned_groups: Vec<OwnedGroup> = conn
        .prepare(
            "SELECT g.name, g.created_at, (SELECT count(*) FROM group_members m WHERE m.group_id = g.id)
             FROM groups g WHERE g.owner_id = ?1 ORDER BY g.name",
        )?
        .query_map(params![id], |r| Ok(OwnedGroup { name: r.get(0)?, created_at: r.get(1)?, members: r.get(2)? }))?
        .collect::<rusqlite::Result<_>>()?;

    let keys: Vec<(i64, KeyLine)> = conn
        .prepare(
            "SELECT k.id, k.name, k.prefix, k.created_at, k.revoked_at, k.is_super, q.name
             FROM api_keys k LEFT JOIN quotas q ON q.id = k.quota_id WHERE k.user_id = ?1 ORDER BY k.id",
        )?
        .query_map(params![id], |r| {
            Ok((
                r.get(0)?,
                KeyLine {
                    name: r.get(1)?,
                    prefix: r.get(2)?,
                    created_at: r.get(3)?,
                    revoked_at: r.get(4)?,
                    is_super: r.get(5)?,
                    quota: r.get(6)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let key_name = |key_id: i64| {
        keys.iter()
            .find(|(k, _)| *k == key_id)
            .map(|(_, k)| k.name.clone())
            .unwrap_or_else(|| format!("#{key_id}"))
    };
    let key_ids: Vec<i64> = keys.iter().map(|(k, _)| *k).collect();
    let in_keys = |key_id: i64| key_ids.contains(&key_id);

    let sessions: Vec<SessionLine> = conn
        .prepare("SELECT prefix, created_at, expires_at, revoked_at, note FROM sessions WHERE user_id = ?1 ORDER BY id")?
        .query_map(params![id], |r| {
            Ok(SessionLine { prefix: r.get(0)?, created_at: r.get(1)?, expires_at: r.get(2)?, revoked_at: r.get(3)?, note: r.get(4)? })
        })?
        .collect::<rusqlite::Result<_>>()?;

    // Nutzung: über die eigenen Keys oder ausdrücklich dieser Person zugeordnet
    let mut usage = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT ts, key_id, engine, model, path, status, prompt_tokens, completion_tokens, duration_ms, aborted, user_id, wait_load_ms, wait_queue_ms
             FROM usage ORDER BY ts",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let key_id: i64 = r.get(1)?;
            let user_id: Option<i64> = r.get(10)?;
            if !in_keys(key_id) && user_id != Some(id) {
                continue;
            }
            usage.push(UsageLine {
                ts: r.get(0)?,
                key: key_name(key_id),
                engine: r.get(2)?,
                model: r.get(3)?,
                path: r.get(4)?,
                status: r.get(5)?,
                prompt_tokens: r.get(6)?,
                completion_tokens: r.get(7)?,
                duration_ms: r.get(8)?,
                wait_load_ms: r.get(11)?,
                wait_queue_ms: r.get(12)?,
                aborted: r.get(9)?,
            });
        }
    }

    let mut usage_summary = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT span, start, key_id, engine, model, requests, answered, aborted, prompt_tokens,
                    completion_tokens, duration_ms, user_id
             FROM usage_summary ORDER BY start, key_id, engine, model",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let key_id: i64 = r.get(2)?;
            let user_id: Option<i64> = r.get(11)?;
            if !in_keys(key_id) && user_id != Some(id) {
                continue;
            }
            usage_summary.push(UsageSummaryLine {
                span: r.get(0)?,
                start: r.get(1)?,
                key: key_name(key_id),
                engine: r.get(3)?,
                model: r.get(4)?,
                requests: r.get(5)?,
                answered: r.get(6)?,
                aborted: r.get(7)?,
                prompt_tokens: r.get(8)?,
                completion_tokens: r.get(9)?,
                duration_ms: r.get(10)?,
            });
        }
    }

    let mut counters = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT c.scope, c.scope_id, c.user_id, c.period, c.requests, c.prompt_tokens, c.completion_tokens, q.name
             FROM usage_counters c LEFT JOIN quotas q ON c.scope = 'quota' AND q.id = c.scope_id
             ORDER BY c.scope, c.scope_id, c.period",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let (scope, scope_id, user_id): (String, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let label = match scope.as_str() {
                "key" if in_keys(scope_id) => {
                    crate::tr!("gdpr.r.counter_key", name = key_name(scope_id))
                }
                "quota" if user_id == id => crate::tr!(
                    "gdpr.r.counter_quota",
                    name = r.get::<_, Option<String>>(7)?.unwrap_or_default()
                ),
                _ => continue,
            };
            counters.push(CounterLine {
                scope: label,
                period: r.get(3)?,
                requests: r.get(4)?,
                prompt_tokens: r.get(5)?,
                completion_tokens: r.get(6)?,
            });
        }
    }

    let recordings: Vec<RecordingLine> = conn
        .prepare(
            "SELECT r.id, r.key_id, r.count, r.written, r.started_at, r.ended_at, r.end_reason, r.ready_until,
                    r.downloaded_at, r.deleted_at,
                    (SELECT count(*) FROM recording_entries e WHERE e.recording_id = r.id)
             FROM recordings r WHERE r.user_id = ?1 ORDER BY r.id",
        )?
        .query_map(params![id], |r| {
            Ok(RecordingLine {
                id: r.get(0)?,
                key: key_name(r.get(1)?),
                count: r.get(2)?,
                written: r.get(3)?,
                started_at: r.get(4)?,
                ended_at: r.get(5)?,
                end_reason: r.get(6)?,
                ready_until: r.get(7)?,
                downloaded_at: r.get(8)?,
                deleted_at: r.get(9)?,
                stored: r.get(10)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let pool: Vec<PoolLine> = conn
        .prepare("SELECT node, reason, since FROM pool_out WHERE by_user = ?1 ORDER BY node")?
        .query_map(params![user.username], |r| {
            Ok(PoolLine {
                node: r.get(0)?,
                reason: r.get(1)?,
                since: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    // Andere Personen, die im Audit-Log geschwärzt werden
    let mut others: Vec<(String, bool)> = conn
        .prepare("SELECT username, coalesce(email, '') FROM users WHERE id != ?1")?
        .query_map(params![id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .flat_map(|(u, e)| [u, e])
        .filter(|s| !s.is_empty())
        .map(|s| (s, false))
        .chain(
            [Some(user.username.clone()), user.email.clone()]
                .into_iter()
                .flatten()
                .map(|s| (s, true)),
        )
        .collect();
    others.sort_by_key(|(s, _)| std::cmp::Reverse(s.len()));
    let mine = |text: &str| {
        contains_word(text, &user.username)
            || user
                .email
                .as_deref()
                .is_some_and(|e| contains_word(text, e))
    };
    let mut audit = Vec::new();
    {
        let mut stmt =
            conn.prepare("SELECT ts, actor, action, detail FROM audit_log ORDER BY id")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let (actor, detail): (String, String) = (r.get(1)?, r.get(3)?);
            if actor != user.username && !mine(&detail) {
                continue;
            }
            let actor = if actor == user.username || system_actor(&actor) {
                actor
            } else {
                other()
            };
            audit.push(AuditLine {
                ts: r.get(0)?,
                actor,
                action: r.get(2)?,
                detail: redact(&detail, &others),
            });
        }
    }

    let outbox: Vec<MailLine> = match &user.email {
        Some(email) => conn
            // Teilt sich ein anderes Konto die Adresse, lässt sich keine Mail einer Person zuordnen
            .prepare(
                "SELECT ts, subject, sent_at FROM outbox WHERE to_addr = ?1
                 AND NOT EXISTS (SELECT 1 FROM users WHERE email = ?1 AND id != ?2) ORDER BY id",
            )?
            .query_map(params![email, id], |r| {
                Ok(MailLine {
                    ts: r.get(0)?,
                    subject: r.get(1)?,
                    sent_at: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?,
        None => Vec::new(),
    };
    drop(conn);

    // Kontingente und Zeitplan über die üblichen Wege, damit die Beschreibungen stimmen
    let mut quotas_assigned = Vec::new();
    let mut quotas_owned = Vec::new();
    for q in db.list_quotas()? {
        if q.user_id == Some(id) {
            quotas_assigned.push(QuotaLine {
                name: q.name.clone(),
                describe: q.describe(),
                relation: crate::tr!("gdpr.r.rel_direct"),
            });
        } else if let Some(g) = q.group_id.filter(|g| my_groups.contains(g)) {
            let group = db.group(g)?.map(|g| g.name).unwrap_or_default();
            quotas_assigned.push(QuotaLine {
                name: q.name.clone(),
                describe: q.describe(),
                relation: crate::tr!("gdpr.r.rel_via_group", group = group),
            });
        }
        if q.owner_id == Some(id) {
            let relation = match (q.group_id, q.user_id) {
                (Some(g), _) => crate::tr!(
                    "gdpr.r.rel_to_group",
                    group = db.group(g)?.map(|g| g.name).unwrap_or_default()
                ),
                (_, Some(u)) if u == id => crate::tr!("gdpr.r.rel_to_self"),
                (_, Some(_)) => crate::tr!("gdpr.r.rel_to", name = other()),
                _ => crate::tr!("gdpr.r.rel_unassigned"),
            };
            quotas_owned.push(QuotaLine {
                describe: q.describe(),
                name: q.name,
                relation,
            });
        }
    }
    let mut schedule = Vec::new();
    for e in db.list_schedule()? {
        let named = match &e.kind {
            crate::schedule::Kind::Exclusive { users, keys, .. } => {
                users.contains(&id) || keys.iter().any(|k| in_keys(*k))
            }
            _ => false,
        };
        let own = e.created_by == Some(id);
        if !own && !named {
            continue;
        }
        let relation = match (own, named) {
            (true, true) => crate::tr!("gdpr.r.sched_own_named"),
            (true, false) => crate::tr!("gdpr.r.sched_own"),
            _ => crate::tr!("gdpr.r.sched_named"),
        };
        // Bei fremden Einträgen weder Gegenstand noch Notiz: sie können andere betreffen.
        let describe = if own && !matches!(e.kind, crate::schedule::Kind::Exclusive { .. }) {
            format!("{}, {}", e.subject(), e.time.describe())
        } else {
            e.time.describe()
        };
        schedule.push(ScheduleLine {
            relation,
            kind: e.kind_label(),
            describe,
            note: own.then(|| e.note.clone()),
        });
    }

    Ok(Report {
        generated_at: now(),
        usage_retention_months: db
            .expire_usage_enabled()
            .then_some(crate::db::USAGE_RETENTION_MONTHS),
        user: user.clone(),
        created_at,
        has_password,
        has_totp,
        theme: if light { "light" } else { "dark" },
        passkeys,
        memberships,
        owned_groups,
        quotas_assigned,
        quotas_owned,
        keys: keys.into_iter().map(|(_, k)| k).collect(),
        sessions,
        usage,
        usage_summary,
        counters,
        recordings,
        schedule,
        pool,
        audit,
        outbox,
    })
}

#[derive(Serialize, Default)]
pub struct Deleted {
    pub keys: usize,
    pub sessions: usize,
    pub passkeys: usize,
    pub usage: usize,
    pub counters: usize,
    pub recordings: usize,
    pub memberships: usize,
    pub quotas: usize,
    pub groups_transferred: usize,
    pub quotas_transferred: usize,
    pub schedule_changed: usize,
    pub audit_pseudonymized: usize,
    pub mails: usize,
}

/// Löscht die Daten einer Person. Gruppen und Kontingente, die sie für andere verwaltet, gehen an
/// `heir` (die löschende Person); im Audit-Log werden Name und E-Mail ersetzt.
pub fn delete(db: &Db, user: &User, heir: Option<i64>) -> Result<Deleted> {
    if user.role == Role::Admin {
        bail!(crate::tr!("err.admin_delete"));
    }
    let id = user.id;
    let mut conn = db.conn();
    let tx = conn.transaction()?;
    let mut d = Deleted::default();
    let key_ids: Vec<i64> = tx
        .prepare("SELECT id FROM api_keys WHERE user_id = ?1")?
        .query_map(params![id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let keys_sql = key_ids
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let keys_sql = if keys_sql.is_empty() {
        "NULL".to_string()
    } else {
        keys_sql
    };

    tx.execute(
        &format!(
            "DELETE FROM recording_entries WHERE recording_id IN
             (SELECT id FROM recordings WHERE user_id = ?1 OR key_id IN ({keys_sql}))"
        ),
        params![id],
    )?;
    d.recordings = tx.execute(
        &format!("DELETE FROM recordings WHERE user_id = ?1 OR key_id IN ({keys_sql})"),
        params![id],
    )?;
    d.usage = tx.execute(
        &format!("DELETE FROM usage WHERE user_id = ?1 OR key_id IN ({keys_sql})"),
        params![id],
    )? + tx.execute(
        &format!("DELETE FROM usage_summary WHERE user_id = ?1 OR key_id IN ({keys_sql})"),
        params![id],
    )?;
    d.counters = tx.execute(
        &format!(
            "DELETE FROM usage_counters WHERE (scope = 'quota' AND user_id = ?1) OR (scope = 'key' AND scope_id IN ({keys_sql}))"
        ),
        params![id],
    )?;
    d.sessions = tx.execute("DELETE FROM sessions WHERE user_id = ?1", params![id])?;
    tx.execute("DELETE FROM totp WHERE user_id = ?1", params![id])?;
    tx.execute("DELETE FROM recovery_codes WHERE user_id = ?1", params![id])?;
    tx.execute("DELETE FROM magic_links WHERE user_id = ?1", params![id])?;
    // Unbestätigte Registrierungen unter dem Namen oder der Adresse der Person
    tx.execute(
        "DELETE FROM registrations WHERE username = ?1 OR lower(email) = lower(?2)",
        params![user.username, user.email.as_deref().unwrap_or("")],
    )?;
    d.passkeys = tx.execute("DELETE FROM passkeys WHERE user_id = ?1", params![id])?;
    d.keys = tx.execute("DELETE FROM api_keys WHERE user_id = ?1", params![id])?;
    d.memberships = tx.execute(
        "DELETE FROM group_members WHERE username = ?1",
        params![user.username],
    )?;
    d.groups_transferred = tx.execute(
        "UPDATE groups SET owner_id = ?2 WHERE owner_id = ?1",
        params![id, heir],
    )?;
    d.quotas_transferred = tx.execute(
        "UPDATE quotas SET owner_id = ?2 WHERE owner_id = ?1",
        params![id, heir],
    )?;
    // Kontingente nur für diese Person: weg, außer andere Keys rechnen noch darüber ab
    d.quotas = tx.execute(
        "DELETE FROM quotas WHERE user_id = ?1 AND NOT EXISTS (SELECT 1 FROM api_keys k WHERE k.quota_id = quotas.id)",
        params![id],
    )?;
    tx.execute(
        "UPDATE quotas SET user_id = NULL WHERE user_id = ?1",
        params![id],
    )?;

    // Zeitplan: Ersteller vergessen, aus exklusiven Einträgen entfernen
    d.schedule_changed = tx.execute(
        "UPDATE schedule SET created_by = NULL WHERE created_by = ?1",
        params![id],
    )?;
    d.schedule_changed +=
        remove_from_exclusive(&tx, &[("users", vec![id]), ("keys", key_ids.clone())])?;
    tx.execute(
        "UPDATE pool_out SET by_user = ?2 WHERE by_user = ?1",
        params![user.username, DELETED],
    )?;
    // Wer ein Modell als uncensored markiert hat (nur Administratoren)
    tx.execute(
        "UPDATE uncensored_models SET marked_by = ?2 WHERE marked_by = ?1",
        params![user.username, DELETED],
    )?;

    // Audit-Log: Name und E-Mail ersetzen
    let rows: Vec<(i64, String, String)> = tx
        .prepare("SELECT id, actor, detail FROM audit_log")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (row, actor, detail) in rows {
        let mut new_detail = replace_word(&detail, &user.username, DELETED);
        if let Some(e) = &user.email {
            new_detail = replace_word(&new_detail, e, DELETED);
        }
        let new_actor = if actor == user.username {
            DELETED.to_string()
        } else {
            actor.clone()
        };
        if new_detail != detail || new_actor != actor {
            tx.execute(
                "UPDATE audit_log SET actor = ?2, detail = ?3 WHERE id = ?1",
                params![row, new_actor, new_detail],
            )?;
            d.audit_pseudonymized += 1;
        }
    }
    if let Some(e) = &user.email {
        d.mails = tx.execute(
            "DELETE FROM outbox WHERE to_addr = ?1
             AND NOT EXISTS (SELECT 1 FROM users WHERE email = ?1 AND id != ?2)",
            params![e, id],
        )?;
    }
    tx.execute("DELETE FROM users WHERE id = ?1", params![id])?;
    tx.commit()?;
    Ok(d)
}

// ---------- Druckbare Auskunft ----------

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn ts(t: i64) -> String {
    Local
        .timestamp_opt(t, 0)
        .single()
        .map(|t| {
            t.format(crate::i18n::Lang::current().text("fmt.datetime_s"))
                .to_string()
        })
        .unwrap_or_default()
}

fn opt_ts(t: Option<i64>) -> String {
    t.map(ts).unwrap_or_else(|| "–".into())
}

fn table(head: &[&str], rows: Vec<Vec<String>>, empty: &str) -> String {
    if rows.is_empty() {
        return format!("<p class=\"empty\">{}</p>", esc(empty));
    }
    let mut out = String::from("<table><thead><tr>");
    for h in head {
        out.push_str(&format!("<th>{}</th>", esc(h)));
    }
    out.push_str("</tr></thead><tbody>");
    for row in rows {
        out.push_str("<tr>");
        for cell in row {
            out.push_str(&format!("<td>{}</td>", esc(&cell)));
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table>");
    out
}

fn section(out: &mut String, n: usize, title: &str, intro: &str, body: String) {
    out.push_str(&format!("<section><h2>{n}. {}</h2>", esc(title)));
    if !intro.is_empty() {
        out.push_str(&format!("<p class=\"intro\">{}</p>", esc(intro)));
    }
    out.push_str(&body);
    out.push_str("</section>");
}

const STYLE: &str = r#"
@page { size: A4; margin: 18mm 16mm; }
* { box-sizing: border-box; }
body { margin: 0; padding: 32px; font: 10.5pt/1.45 -apple-system, "Segoe UI", "Helvetica Neue", Arial, sans-serif; color: #111; background: #fff; }
main { max-width: 1000px; margin: 0 auto; }
h1 { font-size: 20pt; margin: 0 0 4px; }
h2 { font-size: 13pt; margin: 28px 0 6px; padding-bottom: 4px; border-bottom: 1.5px solid #111; break-after: avoid; }
.meta { color: #444; margin: 0 0 18px; }
.intro, .empty { color: #444; margin: 4px 0 8px; }
dl { display: grid; grid-template-columns: max-content 1fr; gap: 3px 18px; margin: 8px 0; }
dt { color: #444; }
dd { margin: 0; }
table { width: 100%; border-collapse: collapse; margin: 6px 0; font-size: 9pt; }
th, td { text-align: left; vertical-align: top; padding: 3px 6px; border-bottom: 0.5px solid #bbb; }
th { border-bottom: 1px solid #111; font-weight: 600; }
tr { break-inside: avoid; }
td { word-break: break-word; }
.mono { font-family: ui-monospace, "SF Mono", Menlo, Consolas, monospace; }
.note { border: 1px solid #bbb; padding: 10px 12px; margin: 14px 0; background: #f6f6f6; }
.screen { margin-bottom: 18px; color: #444; }
@media print { body { padding: 0; } .screen { display: none; } section { break-inside: auto; } }
"#;

/// Druckbare HTML-Seite ohne Skripte und ohne externe Quellen, in der aktuellen Sprache
pub fn render_html(r: &Report) -> String {
    let t = |k: &str| crate::i18n::tr(k, &[]);
    let empty = t("gdpr.r.none");
    let dash = || "–".to_string();
    let u = &r.user;
    let role = u.role.label();
    let state = if u.blocked {
        t("member.locked")
    } else if !u.active {
        t("member.disabled")
    } else {
        t("key.active")
    };
    let mut out = format!(
        "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{title}</title><style>{STYLE}</style></head><body><main>\
         <p class=\"screen\">{print}</p>\
         <h1>{heading}</h1>\
         <p class=\"meta\">{meta}</p>\
         <div class=\"note\">{note}</div>",
        lang = crate::i18n::Lang::current().code(),
        title = esc(&crate::tr!("gdpr.r.title", name = u.username)),
        print = esc(&t("gdpr.r.print")),
        heading = esc(&t("gdpr.r.heading")),
        meta = crate::tr!(
            "gdpr.r.meta",
            generated = esc(&ts(r.generated_at)),
            name = format!("<b>{}</b>", esc(&u.username))
        ),
        note = esc(&crate::tr!(
            "gdpr.r.note",
            other = other(),
            retention = match r.usage_retention_months {
                Some(months) => crate::tr!("gdpr.r.retention_months", months = months),
                None => t("gdpr.r.retention_none"),
            }
        )),
    );
    let mut n = 0;
    let mut next = || {
        n += 1;
        n
    };

    section(
        &mut out,
        next(),
        &t("account.title"),
        "",
        format!(
            "<dl><dt>{}</dt><dd class=\"mono\">{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd>\
             <dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd>\
             <dt>{}</dt><dd>{}</dd></dl>\
             <p class=\"intro\">{}</p><p class=\"intro\">{}</p>",
            esc(&t("login.username")),
            esc(&u.username),
            esc(&t("col.email")),
            esc(u.email.as_deref().unwrap_or("–")),
            esc(&t("col.role")),
            esc(&role),
            esc(&t("gdpr.r.state")),
            esc(&state),
            esc(&t("gdpr.r.created_on")),
            esc(&ts(r.created_at)),
            esc(&t("gdpr.r.internal_id")),
            u.id,
            esc(&t("account.display")),
            esc(&if r.theme == "light" {
                t("account.theme_light")
            } else {
                t("gdpr.r.theme_dark")
            }),
            esc(&if r.has_password {
                t("gdpr.r.password_set")
            } else {
                t("gdpr.r.password_unset")
            }),
            esc(&if r.has_totp {
                t("gdpr.r.totp_set")
            } else {
                t("gdpr.r.totp_unset")
            }),
        ),
    );
    section(
        &mut out,
        next(),
        &t("passkey.title"),
        &t("gdpr.r.passkeys_intro"),
        table(
            &[&t("col.name"), &t("col.created"), &t("col.last_used")],
            r.passkeys
                .iter()
                .map(|p| vec![p.name.clone(), ts(p.created_at), opt_ts(p.last_used_at)])
                .collect(),
            &empty,
        ),
    );
    section(
        &mut out,
        next(),
        &t("col.groups"),
        &t("gdpr.r.groups_intro"),
        table(
            &[
                &t("col.group"),
                &t("gdpr.r.relation"),
                &t("gdpr.r.since"),
                &t("groups.members"),
            ],
            r.memberships
                .iter()
                .map(|m| vec![m.group.clone(), t("gdpr.r.member"), ts(m.added_at), dash()])
                .chain(r.owned_groups.iter().map(|g| {
                    vec![
                        g.name.clone(),
                        t("gdpr.r.manages"),
                        ts(g.created_at),
                        g.members.to_string(),
                    ]
                }))
                .collect(),
            &empty,
        ),
    );
    section(
        &mut out,
        next(),
        &t("overview.quotas"),
        &t("gdpr.r.quotas_intro"),
        table(
            &[
                &t("col.quota"),
                &t("gdpr.r.relation"),
                &t("gdpr.r.limits_times"),
            ],
            r.quotas_assigned
                .iter()
                .map(|q| {
                    vec![
                        q.name.clone(),
                        crate::tr!("gdpr.r.assigned", relation = q.relation),
                        q.describe.clone(),
                    ]
                })
                .chain(r.quotas_owned.iter().map(|q| {
                    vec![
                        q.name.clone(),
                        crate::tr!("gdpr.r.created", relation = q.relation),
                        q.describe.clone(),
                    ]
                }))
                .collect(),
            &empty,
        ),
    );
    section(
        &mut out,
        next(),
        &t("page.keys"),
        &t("gdpr.r.keys_intro"),
        table(
            &[
                &t("col.name"),
                &t("gdpr.r.start"),
                &t("col.created"),
                &t("gdpr.r.revoked"),
                &t("quota.kind"),
                &t("col.quota"),
            ],
            r.keys
                .iter()
                .map(|k| {
                    vec![
                        k.name.clone(),
                        format!("{}…", k.prefix),
                        ts(k.created_at),
                        opt_ts(k.revoked_at),
                        if k.is_super {
                            t("key.super")
                        } else {
                            t("col.key")
                        },
                        k.quota.clone().unwrap_or_else(dash),
                    ]
                })
                .collect(),
            &empty,
        ),
    );
    section(
        &mut out,
        next(),
        &t("gdpr.r.sessions"),
        &t("gdpr.r.sessions_intro"),
        table(
            &[
                &t("gdpr.r.start"),
                &t("col.created"),
                &t("sessions.valid_until"),
                &t("gdpr.r.ended"),
                &t("gdpr.r.occasion"),
            ],
            r.sessions
                .iter()
                .map(|s| {
                    vec![
                        format!("{}…", s.prefix),
                        ts(s.created_at),
                        ts(s.expires_at),
                        opt_ts(s.revoked_at),
                        s.note.clone(),
                    ]
                })
                .collect(),
            &empty,
        ),
    );

    // Nutzung: erst je Monat, dann zusammengefasst je Tag bzw. Woche, dann jede Anfrage
    let mut months: BTreeMap<String, (i64, i64, i64)> = BTreeMap::new();
    let month_of = |t: i64| {
        Local
            .timestamp_opt(t, 0)
            .single()
            .map(|t| t.format("%Y-%m").to_string())
            .unwrap_or_default()
    };
    for l in &r.usage_summary {
        let e = months.entry(month_of(l.start)).or_default();
        e.0 += l.requests;
        e.1 += l.prompt_tokens;
        e.2 += l.completion_tokens;
    }
    for l in &r.usage {
        let e = months.entry(month_of(l.ts)).or_default();
        e.0 += 1;
        e.1 += l.prompt_tokens.unwrap_or(0);
        e.2 += l.completion_tokens.unwrap_or(0);
    }
    let summary = table(
        &[
            &t("gdpr.r.month"),
            &t("usage.requests"),
            &t("gdpr.r.tokens_in"),
            &t("gdpr.r.tokens_out"),
        ],
        months
            .into_iter()
            .map(|(m, (n, p, c))| vec![m, n.to_string(), p.to_string(), c.to_string()])
            .collect(),
        &t("gdpr.r.no_requests"),
    );
    let date_format = t("fmt.date");
    let date = |ts: i64| {
        Local
            .timestamp_opt(ts, 0)
            .single()
            .map(|d| d.format(&date_format).to_string())
            .unwrap_or_default()
    };
    let summarized = table(
        &[
            &t("usage.span"),
            &t("quota.valid_from"),
            &t("col.key"),
            &t("gdpr.r.interface"),
            &t("col.model"),
            &t("usage.requests"),
            &t("gdpr.r.answered"),
            &t("gdpr.r.aborted_of"),
            &t("gdpr.r.tokens_in_short"),
            &t("gdpr.r.tokens_out_short"),
            &t("gdpr.r.duration"),
        ],
        r.usage_summary
            .iter()
            .map(|l| {
                vec![
                    if l.span == "week" {
                        t("gdpr.r.week")
                    } else {
                        t("gdpr.r.day")
                    },
                    date(l.start),
                    l.key.clone(),
                    l.engine.clone(),
                    l.model.clone().unwrap_or_else(dash),
                    l.requests.to_string(),
                    l.answered.to_string(),
                    l.aborted.to_string(),
                    l.prompt_tokens.to_string(),
                    l.completion_tokens.to_string(),
                    format!("{} ms", l.duration_ms),
                ]
            })
            .collect(),
        "",
    );
    let detail = table(
        &[
            &t("audit.time"),
            &t("col.key"),
            &t("gdpr.r.interface"),
            &t("col.model"),
            &t("gdpr.r.path"),
            &t("col.status"),
            &t("gdpr.r.tokens_in_short"),
            &t("gdpr.r.tokens_out_short"),
            &t("gdpr.r.duration"),
            &t("gdpr.r.wait_load"),
            &t("gdpr.r.wait_queue"),
            &t("gdpr.r.aborted"),
        ],
        r.usage
            .iter()
            .map(|l| {
                vec![
                    ts(l.ts),
                    l.key.clone(),
                    l.engine.clone(),
                    l.model.clone().unwrap_or_else(dash),
                    l.path.clone(),
                    l.status.to_string(),
                    l.prompt_tokens.map(|n| n.to_string()).unwrap_or_else(dash),
                    l.completion_tokens
                        .map(|n| n.to_string())
                        .unwrap_or_else(dash),
                    format!("{} ms", l.duration_ms),
                    l.wait_load_ms
                        .map(|w| format!("{w} ms"))
                        .unwrap_or_else(dash),
                    l.wait_queue_ms
                        .map(|w| format!("{w} ms"))
                        .unwrap_or_else(dash),
                    if l.aborted {
                        t("gdpr.r.yes")
                    } else {
                        t("gdpr.r.no")
                    },
                ]
            })
            .collect(),
        "",
    );
    section(
        &mut out,
        next(),
        &t("page.usage"),
        &t("gdpr.r.usage_intro"),
        {
            let mut body = summary;
            if !r.usage_summary.is_empty() {
                body.push_str(&format!(
                    "<h3>{}</h3>{summarized}",
                    esc(&t("gdpr.r.summarized"))
                ));
            }
            if !r.usage.is_empty() {
                body.push_str(&format!(
                    "<h3>{}</h3>{detail}",
                    esc(&crate::tr!("gdpr.r.single", n = r.usage.len()))
                ));
            }
            body
        },
    );
    section(
        &mut out,
        next(),
        &t("gdpr.r.counters"),
        &t("gdpr.r.counters_intro"),
        table(
            &[
                &t("gdpr.r.what_for"),
                &t("usage.span"),
                &t("usage.requests"),
                &t("gdpr.r.tokens_in"),
                &t("gdpr.r.tokens_out"),
            ],
            r.counters
                .iter()
                .map(|c| {
                    vec![
                        c.scope.clone(),
                        c.period.clone(),
                        c.requests.to_string(),
                        c.prompt_tokens.to_string(),
                        c.completion_tokens.to_string(),
                    ]
                })
                .collect(),
            &empty,
        ),
    );
    section(
        &mut out,
        next(),
        &t("rec.title"),
        &t("gdpr.r.recordings_intro"),
        table(
            &[
                &t("col.no"),
                &t("col.key"),
                &t("gdpr.r.recorded"),
                &t("gdpr.r.started"),
                &t("gdpr.r.ended"),
                &t("pool.reason"),
                &t("gdpr.r.ready_until"),
                &t("gdpr.r.downloaded"),
                &t("gdpr.r.deleted"),
                &t("gdpr.r.stored"),
            ],
            r.recordings
                .iter()
                .map(|x| {
                    vec![
                        x.id.to_string(),
                        x.key.clone(),
                        crate::tr!("common.of", a = x.written, b = x.count),
                        ts(x.started_at),
                        opt_ts(x.ended_at),
                        x.end_reason
                            .as_deref()
                            .map(crate::recording::end_reason)
                            .unwrap_or_else(dash),
                        opt_ts(x.ready_until),
                        opt_ts(x.downloaded_at),
                        opt_ts(x.deleted_at),
                        crate::tr!("gdpr.r.entries", n = x.stored),
                    ]
                })
                .collect(),
            &empty,
        ),
    );
    section(
        &mut out,
        next(),
        &t("page.schedule"),
        &t("gdpr.r.schedule_intro"),
        table(
            &[
                &t("gdpr.r.relation"),
                &t("quota.kind"),
                &t("gdpr.r.what_when"),
                &t("cal.note"),
            ],
            r.schedule
                .iter()
                .map(|s| {
                    vec![
                        s.relation.clone(),
                        s.kind.clone(),
                        s.describe.clone(),
                        s.note.clone().unwrap_or_else(dash),
                    ]
                })
                .collect(),
            &empty,
        ),
    );
    if !r.pool.is_empty() {
        section(
            &mut out,
            next(),
            &t("gdpr.r.pool"),
            "",
            table(
                &[&t("col.node"), &t("pool.reason"), &t("gdpr.r.since")],
                r.pool
                    .iter()
                    .map(|p| vec![p.node.clone(), p.reason.clone(), ts(p.since)])
                    .collect(),
                "",
            ),
        );
    }
    section(
        &mut out,
        next(),
        &t("page.audit"),
        &t("gdpr.r.audit_intro"),
        table(
            &[
                &t("audit.time"),
                &t("audit.who"),
                &t("audit.action"),
                &t("audit.details"),
            ],
            r.audit
                .iter()
                .map(|a| {
                    vec![
                        ts(a.ts),
                        a.actor.clone(),
                        a.action.clone(),
                        a.detail.clone(),
                    ]
                })
                .collect(),
            &empty,
        ),
    );
    section(
        &mut out,
        next(),
        &t("gdpr.r.notifications"),
        &t("gdpr.r.notifications_intro"),
        table(
            &[
                &t("gdpr.r.created_col"),
                &t("gdpr.r.subject"),
                &t("gdpr.r.sent"),
            ],
            r.outbox
                .iter()
                .map(|m| vec![ts(m.ts), m.subject.clone(), opt_ts(m.sent_at)])
                .collect(),
            &empty,
        ),
    );
    out.push_str("</main></body></html>");
    out
}

/// Nimmt Personen, Keys oder Gruppen (Feld und IDs) aus exklusiven Zeitplan-Einträgen; ein
/// Eintrag, der danach niemanden mehr nennt, fällt weg. Gibt die Zahl geänderter Einträge zurück.
/// Bliebe eine gelöschte ID stehen, erbte ein neues Konto, ein neuer Key oder eine neue Gruppe
/// mit derselben ID (SQLite vergibt die höchste neu) die exklusive Nutzung.
pub(crate) fn remove_from_exclusive(
    conn: &rusqlite::Connection,
    remove: &[(&str, Vec<i64>)],
) -> Result<usize> {
    let exclusive: Vec<(i64, String)> = conn
        .prepare("SELECT id, coalesce(subjects, '{}') FROM schedule WHERE kind = 'exklusiv'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut changed_entries = 0;
    for (entry, subjects) in exclusive {
        let mut v: serde_json::Value = serde_json::from_str(&subjects)?;
        if !v.is_object() {
            v = serde_json::json!({ "keys": v, "users": [], "groups": [] });
        }
        let mut changed = false;
        for (field, ids) in remove {
            if let Some(list) = v.get_mut(*field).and_then(serde_json::Value::as_array_mut) {
                let before = list.len();
                list.retain(|x| !x.as_i64().is_some_and(|x| ids.contains(&x)));
                changed |= list.len() != before;
            }
        }
        if !changed {
            continue;
        }
        changed_entries += 1;
        let empty = ["users", "keys", "groups"].iter().all(|f| {
            v.get(*f)
                .and_then(|l| l.as_array())
                .is_none_or(|l| l.is_empty())
        });
        if empty {
            conn.execute("DELETE FROM schedule WHERE id = ?1", params![entry])?;
        } else {
            conn.execute(
                "UPDATE schedule SET subjects = ?2 WHERE id = ?1",
                params![entry, v.to_string()],
            )?;
        }
    }
    Ok(changed_entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletion_forgets_who_marked_a_model() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "chefin", None, Role::Admin)
            .unwrap();
        db.create_user("system", "zweite", None, Role::Admin)
            .unwrap();
        db.set_model_uncensored("chefin", "ollama/frei:7b", true)
            .unwrap();
        // Gelöscht werden nur frühere Administratoren
        db.set_role("system", "chefin", Role::User).unwrap();
        let chefin = db.user_by_name("chefin").unwrap().unwrap();
        delete(&db, &chefin, None).unwrap();
        let by: String = db
            .conn()
            .query_row("SELECT marked_by FROM uncensored_models", [], |r| r.get(0))
            .unwrap();
        assert_eq!(by, DELETED);
    }

    #[test]
    fn whole_words_only() {
        assert!(contains_word("Key »x« für student", "student"));
        assert!(!contains_word("student2 angelegt", "student"));
        assert!(contains_word("student.", "student"));
        assert_eq!(
            replace_word("anna, annabell und anna", "anna", "X"),
            "X, annabell und X"
        );
        let names = |list: &[(&str, bool)]| {
            let mut v: Vec<(String, bool)> =
                list.iter().map(|(n, own)| (n.to_string(), *own)).collect();
            v.sort_by_key(|(s, _)| std::cmp::Reverse(s.len()));
            v
        };
        assert_eq!(
            redact(
                "anna nahm annabell auf",
                &names(&[("annabell", false), ("anna", false)])
            ),
            format!("{OTHER} nahm {OTHER} auf")
        );
        // Ein fremder Name, der im eigenen vorkommt, wird trotzdem geschwärzt
        assert_eq!(
            redact(
                "anna-maria in Gruppe von anna",
                &names(&[("anna-maria", true), ("anna", false)])
            ),
            format!("anna-maria in Gruppe von {OTHER}")
        );
        // und eine fremde Adresse, die den eigenen Namen enthält, ganz
        assert_eq!(
            redact(
                "anna an anna.mueller@example.org",
                &names(&[("anna", true), ("anna.mueller@example.org", false)])
            ),
            format!("anna an {OTHER}")
        );
        assert_eq!(
            redact("Grüße an ü", &names(&[("ü", false)])),
            format!("Grüße an {OTHER}")
        );
    }

    fn quota(
        name: &str,
        owner: Option<i64>,
        group: Option<i64>,
        user: Option<i64>,
    ) -> crate::quota::Quota {
        crate::quota::Quota {
            id: 0,
            name: name.into(),
            time: Default::default(),
            models: None,
            tokens: Default::default(),
            requests: Default::default(),
            note: String::new(),
            owner_id: owner,
            group_id: group,
            user_id: user,
            shared: false,
            uncensored: false,
            purpose: None,
        }
    }

    fn entry(
        kind: crate::schedule::Kind,
        note: &str,
        created_by: Option<i64>,
    ) -> crate::schedule::Entry {
        crate::schedule::Entry {
            id: 0,
            kind,
            time: Default::default(),
            note: note.into(),
            created_by,
        }
    }

    fn pin(model: &str) -> crate::schedule::Kind {
        crate::schedule::Kind::Pin {
            node: "spark1".into(),
            engine: "ollama".into(),
            model: model.into(),
        }
    }

    fn exclusive(keys: Vec<i64>, users: Vec<i64>) -> crate::schedule::Kind {
        crate::schedule::Kind::Exclusive {
            keys,
            users,
            groups: Vec::new(),
        }
    }

    #[test]
    fn report_names_quotas_schedule_and_pool_by_relation() {
        let db = Db::open(":memory:").unwrap();
        let _ = db.expire_usage.set(true);
        let anna = db.create_user("system", "anna", None, Role::Admin).unwrap();
        let bert = db.create_user("system", "bert", None, Role::User).unwrap();
        db.create_user("system", "chef", None, Role::Admin).unwrap();
        // Super-Key aus der Zeit als Administratorin; er bleibt widerrufen in der Auskunft
        let (key, _) = db
            .create_key("anna", "alt", true, None, Some(anna))
            .unwrap();
        db.set_role("chef", "anna", Role::Lecturer).unwrap();
        let group = db.create_group("anna", "Praktikum", Some(anna)).unwrap();
        for (name, owner, group, user) in [
            ("direkt", None, None, Some(anna)),
            ("gruppe", Some(anna), Some(group), None),
            ("selbst", Some(anna), None, Some(anna)),
            ("fremd", Some(anna), None, Some(bert)),
            ("offen", Some(anna), None, None),
            ("nicht-ihres", None, None, Some(bert)),
        ] {
            db.create_quota("system", &quota(name, owner, group, user))
                .unwrap();
        }
        db.add_schedule(
            "anna",
            &entry(pin("qwen3:0.6b"), "meine Vorlesung", Some(anna)),
        )
        .unwrap();
        db.add_schedule(
            "anna",
            &entry(exclusive(vec![], vec![anna]), "Prüfung", Some(anna)),
        )
        .unwrap();
        db.add_schedule(
            "chef",
            &entry(exclusive(vec![key], vec![bert]), "fremd", None),
        )
        .unwrap();
        db.add_schedule("chef", &entry(pin("llama3"), "nicht ihres", None))
            .unwrap();
        db.pool_out("anna", "gpu7", "Lüfter defekt").unwrap();
        db.pool_out("chef", "gpu8", "Wartung").unwrap();
        db.record_usage(&crate::db::Usage {
            key_id: key,
            user_id: Some(anna),
            engine: "ollama",
            path: "/api/chat".into(),
            status: 499,
            aborted: true,
            ..Default::default()
        })
        .unwrap();
        let user = db.user_by_name("anna").unwrap().unwrap();
        db.set_theme(&user, true).unwrap();
        let r = report(&db, &user).unwrap();

        let lines = |l: &[QuotaLine]| -> Vec<(String, String)> {
            l.iter()
                .map(|q| (q.name.clone(), q.relation.clone()))
                .collect()
        };
        let direct = crate::tr!("gdpr.r.rel_direct");
        assert_eq!(
            lines(&r.quotas_assigned),
            [("direkt".into(), direct.clone()), ("selbst".into(), direct)]
        );
        assert_eq!(
            lines(&r.quotas_owned),
            [
                (
                    "gruppe".into(),
                    crate::tr!("gdpr.r.rel_to_group", group = "Praktikum")
                ),
                ("selbst".into(), crate::tr!("gdpr.r.rel_to_self")),
                ("fremd".into(), crate::tr!("gdpr.r.rel_to", name = other())),
                ("offen".into(), crate::tr!("gdpr.r.rel_unassigned")),
            ]
        );
        let sched: Vec<(String, Option<String>)> = r
            .schedule
            .iter()
            .map(|s| (s.relation.clone(), s.note.clone()))
            .collect();
        assert_eq!(
            sched,
            [
                (
                    crate::tr!("gdpr.r.sched_own"),
                    Some("meine Vorlesung".into())
                ),
                (crate::tr!("gdpr.r.sched_own_named"), Some("Prüfung".into())),
                (crate::tr!("gdpr.r.sched_named"), None),
            ]
        );
        // Beim eigenen Pin steht, was festgehalten wird; beim fremden Eintrag nichts davon
        assert!(
            r.schedule[0].describe.contains("qwen3:0.6b"),
            "{}",
            r.schedule[0].describe
        );
        assert!(!r.schedule[2].describe.contains("bert"));
        assert_eq!(r.pool.len(), 1);
        assert_eq!(
            (r.pool[0].node.as_str(), r.pool[0].reason.as_str()),
            ("gpu7", "Lüfter defekt")
        );
        assert_eq!(
            r.usage_retention_months,
            Some(crate::db::USAGE_RETENTION_MONTHS)
        );
        assert_eq!(r.theme, "light");

        let html = render_html(&r);
        for text in [
            esc(&crate::tr!(
                "gdpr.r.retention_months",
                months = crate::db::USAGE_RETENTION_MONTHS
            )),
            esc(&crate::tr!("account.theme_light")),
            esc(&crate::tr!("key.super")),
            esc(&crate::tr!("gdpr.r.yes")),
            esc(&crate::tr!("gdpr.r.pool")),
            "gpu7".into(),
            "Lüfter defekt".into(),
            "Praktikum".into(),
            "offen".into(),
        ] {
            assert!(html.contains(&text), "fehlt: {text}");
        }
        assert!(
            !html.contains("gpu8"),
            "fremde Rechner gehören nicht hinein"
        );
    }

    #[test]
    fn report_shows_blocked_and_disabled_accounts() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "anna", None, Role::User).unwrap();
        let state = |db: &Db| {
            let user = db.user_by_name("anna").unwrap().unwrap();
            render_html(&report(db, &user).unwrap())
        };
        let active = state(&db);
        assert!(active.contains(&esc(&crate::tr!("key.active"))));
        // Ohne Pool-Einträge fehlt der Abschnitt
        assert!(!active.contains(&esc(&crate::tr!("gdpr.r.pool"))));
        db.set_active("system", "anna", false).unwrap();
        assert!(state(&db).contains(&esc(&crate::tr!("member.disabled"))));
        db.set_blocked("system", "anna", true).unwrap();
        assert!(state(&db).contains(&esc(&crate::tr!("member.locked"))));
    }

    #[test]
    fn administrators_are_not_deleted() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "chefin", None, Role::Admin)
            .unwrap();
        let chefin = db.user_by_name("chefin").unwrap().unwrap();
        assert!(delete(&db, &chefin, None).is_err());
        assert!(db.user_by_name("chefin").unwrap().is_some());
    }

    #[test]
    fn deletion_removes_keys_from_legacy_exclusive_entries() {
        let db = Db::open(":memory:").unwrap();
        let anna = db.create_user("system", "anna", None, Role::User).unwrap();
        let (key, _) = db.create_key("anna", "k", false, None, Some(anna)).unwrap();
        // Ältere Einträge nennen nur Keys, als Liste
        for subjects in [
            format!("[{key}, 99]"),
            format!("[{key}]"),
            "[98]".to_string(),
        ] {
            db.conn()
                .execute(
                    "INSERT INTO schedule (kind, subjects, note, created_at) VALUES ('exklusiv', ?1, '', 0)",
                    params![subjects],
                )
                .unwrap();
        }
        let user = db.user_by_name("anna").unwrap().unwrap();
        let d = delete(&db, &user, None).unwrap();
        assert_eq!(d.schedule_changed, 2);
        // Der Eintrag nur für ihren Key fällt weg, der andere behält Key 99; der ohne ihren Key
        // bleibt unverändert
        let left = db.list_schedule().unwrap();
        assert_eq!(left.len(), 2);
        let raw: String = db
            .conn()
            .query_row("SELECT subjects FROM schedule WHERE id = 3", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(raw, "[98]");
        match &left[0].kind {
            crate::schedule::Kind::Exclusive {
                keys,
                users,
                groups,
            } => {
                assert_eq!(keys, &[99]);
                assert!(users.is_empty() && groups.is_empty());
            }
            other => panic!("{other:?}"),
        }
    }
}
