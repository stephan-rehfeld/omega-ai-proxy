//! Uncensored Modelle, etwa für Sicherheitsforschung und abgesprochene Penetrationstests.
//!
//! Ein Administrator markiert Modelle als uncensored. Sie erreicht nur ein uncensored Key, und
//! ein uncensored Key erreicht nur sie; Super-Keys dürfen wie immer alles. Uncensored Kontingente
//! und eigene uncensored Keys legen Administratoren an und Lecturer, denen ein Administrator das
//! erlaubt hat. Wer ein uncensored Kontingent zugeteilt bekommt, legt sich dagegen einen
//! uncensored Key an und bestätigt das mit Passkey oder Authenticator-App.
//!
//! Sehen dürfen die uncensored Modelle Administratoren, Lecturer mit Erlaubnis und wer ein
//! zeitlich gültiges uncensored Kontingent zugeteilt hat; allen anderen fehlen sie in den Listen.

use anyhow::{Result, bail};
use rusqlite::params;

use crate::{
    accounts::{Role, normalize_username},
    db::{Db, now},
};

// Den Hinweis beim Anlegen uncensored Kontingente und Keys (auch in der Mail) gibt es unter
// unc.notice in den Sprachdateien.

/// Längster Zweck, der angenommen wird
const MAX_PURPOSE: usize = 2000;

/// Prüft den angegebenen Zweck und liefert ihn ohne Leerraum an den Rändern
pub fn purpose(p: Option<&str>) -> Result<String> {
    let p = p.map(str::trim).unwrap_or_default();
    if p.chars().count() < 10 {
        bail!(crate::tr!("err.purpose_missing"));
    }
    if p.chars().count() > MAX_PURPOSE {
        bail!(crate::tr!("err.purpose_long", MAX_PURPOSE = MAX_PURPOSE));
    }
    Ok(p.to_string())
}

impl Db {
    /// Alle als uncensored markierten Modelle als engine/modell, sortiert
    pub fn uncensored_models(&self) -> Result<Vec<String>> {
        let conn = self.read();
        let mut stmt = conn.prepare("SELECT model FROM uncensored_models ORDER BY model")?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Ob das Modell (engine/modell, normalisiert) uncensored ist
    pub fn is_uncensored_model(&self, model: &str) -> Result<bool> {
        Ok(self.read().query_row(
            "SELECT EXISTS (SELECT 1 FROM uncensored_models WHERE model = ?1)",
            params![model],
            |r| r.get(0),
        )?)
    }

    /// Markiert ein Modell (engine/modell, normalisiert) oder hebt die Markierung auf; liefert,
    /// ob sich etwas geändert hat
    pub fn set_model_uncensored(&self, actor: &str, model: &str, uncensored: bool) -> Result<bool> {
        let changed = if uncensored {
            self.conn().execute(
                "INSERT OR IGNORE INTO uncensored_models (model, marked_at, marked_by) VALUES (?1, ?2, ?3)",
                params![model, now(), actor],
            )?
        } else {
            self.conn().execute(
                "DELETE FROM uncensored_models WHERE model = ?1",
                params![model],
            )?
        } > 0;
        if changed {
            let (action, detail) = if uncensored {
                (
                    "uncensored.mark",
                    crate::l!(
                        "{model} als uncensored markiert",
                        "{model} marked as uncensored"
                    ),
                )
            } else {
                (
                    "uncensored.unmark",
                    crate::l!(
                        "{model} nicht mehr uncensored",
                        "{model} no longer uncensored"
                    ),
                )
            };
            self.audit(actor, action, &detail)?;
        }
        Ok(changed)
    }

    /// Erlaubnis eines Lecturers, uncensored Kontingente und eigene uncensored Keys anzulegen.
    /// Wird sie entzogen, bleiben seine Kontingente gültig; seine eigenen uncensored Keys gelten
    /// nicht mehr (siehe [`crate::db::uncensored_key_valid`]).
    pub fn set_uncensored_permission(
        &self,
        actor: &str,
        username: &str,
        allowed: bool,
    ) -> Result<()> {
        let Some(user) = self.user_by_name(username)? else {
            bail!(crate::tr!("err.no_user_name", username = username));
        };
        if user.role != Role::Lecturer {
            bail!(
                "{}",
                crate::tr!(
                    "err.unc_lecturers_only",
                    name = user.username,
                    role = user.role.label()
                )
            );
        }
        if user.uncensored == allowed {
            return Ok(());
        }
        self.conn().execute(
            "UPDATE users SET uncensored = ?1 WHERE id = ?2",
            params![allowed, user.id],
        )?;
        let detail = if allowed {
            crate::l!(
                "{}: Erlaubnis für uncensored Modelle erteilt",
                "{}: permission for uncensored models granted",
                user.username
            )
        } else {
            // Eigene uncensored Keys ohne fremdes Kontingent gelten ab jetzt nicht mehr
            let keys: i64 = self.conn().query_row(
                "SELECT count(*) FROM api_keys k LEFT JOIN quotas q ON q.id = k.quota_id
                 WHERE k.user_id = ?1 AND k.uncensored = 1 AND k.revoked_at IS NULL
                   AND (k.quota_id IS NULL OR q.owner_id = ?1)",
                params![user.id],
                |r| r.get(0),
            )?;
            crate::l!(
                "{}: Erlaubnis für uncensored Modelle entzogen; {keys} eigene uncensored Keys gelten nicht mehr",
                "{}: permission for uncensored models withdrawn; {keys} own uncensored keys no longer valid",
                user.username
            )
        };
        self.audit(
            actor,
            if allowed {
                "uncensored.grant"
            } else {
                "uncensored.revoke"
            },
            &detail,
        )
    }

    /// Lecturer mit ihrer Erlaubnis, für die Verwaltung
    pub fn lecturers(&self) -> Result<Vec<(String, bool)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT username, uncensored FROM users WHERE role = 'lecturer' ORDER BY username",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Ob der Benutzer ein zeitlich gültiges uncensored Kontingent zugeteilt hat, direkt oder
    /// über eine seiner Gruppen
    pub fn has_uncensored_quota(&self, username: &str, user_id: i64, at: i64) -> Result<bool> {
        let groups: Vec<i64> = self
            .groups_of(&normalize_username(username))?
            .into_iter()
            .map(|g| g.id)
            .collect();
        Ok(self.list_quotas()?.into_iter().any(|q| {
            q.uncensored
                && q.valid_at(at)
                && (q.user_id == Some(user_id) || q.group_id.is_some_and(|g| groups.contains(&g)))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marking_models_is_audited_once() {
        let db = Db::open(":memory:").unwrap();
        assert!(!db.is_uncensored_model("ollama/x:latest").unwrap());
        assert!(
            db.set_model_uncensored("admin", "ollama/x:latest", true)
                .unwrap()
        );
        assert!(
            !db.set_model_uncensored("admin", "ollama/x:latest", true)
                .unwrap()
        );
        assert!(db.is_uncensored_model("ollama/x:latest").unwrap());
        assert_eq!(db.uncensored_models().unwrap(), ["ollama/x:latest"]);
        assert!(
            db.set_model_uncensored("admin", "ollama/x:latest", false)
                .unwrap()
        );
        assert!(db.uncensored_models().unwrap().is_empty());
        let actions: Vec<String> = db.audit_log(10).unwrap().into_iter().map(|e| e.2).collect();
        assert_eq!(actions, ["uncensored.unmark", "uncensored.mark"]);
    }

    #[test]
    fn permission_only_for_lecturers() {
        let db = Db::open(":memory:").unwrap();
        db.create_user("system", "dozent", None, Role::Lecturer)
            .unwrap();
        db.create_user("system", "student", None, Role::User)
            .unwrap();
        db.set_uncensored_permission("admin", "dozent", true)
            .unwrap();
        assert!(
            db.user_by_name("dozent")
                .unwrap()
                .unwrap()
                .may_grant_uncensored()
        );
        assert!(
            db.set_uncensored_permission("admin", "student", true)
                .is_err()
        );
        db.set_uncensored_permission("admin", "dozent", false)
            .unwrap();
        assert!(
            !db.user_by_name("dozent")
                .unwrap()
                .unwrap()
                .may_grant_uncensored()
        );
        assert_eq!(db.lecturers().unwrap(), [("dozent".to_string(), false)]);
    }

    #[test]
    fn purposes_must_say_something() {
        assert!(purpose(None).is_err());
        assert!(purpose(Some("  kurz  ")).is_err());
        assert_eq!(
            purpose(Some(" Red Team im Pentest-Praktikum ")).unwrap(),
            "Red Team im Pentest-Praktikum"
        );
        assert!(purpose(Some(&"x".repeat(MAX_PURPOSE + 1))).is_err());
    }

    #[test]
    fn unchanged_permission_and_unknown_users() {
        let db = Db::open(":memory:").unwrap();
        let err = db
            .set_uncensored_permission("admin", "niemand", true)
            .unwrap_err();
        assert!(err.to_string().contains("niemand"), "{err}");
        db.create_user("system", "dozent", None, Role::Lecturer)
            .unwrap();
        let audited = |db: &Db| db.audit_log(100).unwrap().len();
        let before = audited(&db);
        // Ohne Erlaubnis bleibt das Entziehen ohne Wirkung und ohne Eintrag im Audit-Log
        db.set_uncensored_permission("admin", "dozent", false)
            .unwrap();
        assert_eq!(audited(&db), before);
        db.set_uncensored_permission("admin", "dozent", true)
            .unwrap();
        db.set_uncensored_permission("admin", "dozent", true)
            .unwrap();
        assert_eq!(audited(&db), before + 1, "nur die erste Erteilung");
        assert_eq!(db.lecturers().unwrap(), [("dozent".to_string(), true)]);
    }
}
