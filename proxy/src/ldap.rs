//! Anmeldung über ein Verzeichnis (LDAP): den Eintrag der Person suchen (anonym oder mit einem
//! Dienstkonto) und sich mit dessen DN und dem Passwort der Person beim Server anmelden. Dazu die
//! Suche nach Personen, etwa beim Aufnehmen in eine Gruppe.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use ldap3::{
    Ldap, LdapConnAsync, LdapConnSettings, Scope, SearchEntry, SearchOptions, ldap_escape,
};

use crate::{
    accounts::Role,
    config::{LdapConfig, LdapEncryption},
    db::Db,
};

/// Ergebniscode des Servers bei falschem Passwort
const INVALID_CREDENTIALS: u32 = 49;
/// Ergebniscode, wenn eine Suche mehr Treffer hätte als erlaubt; die erlaubten kommen trotzdem
const SIZE_LIMIT_EXCEEDED: u32 = 4;

/// Eintrag einer Person im Verzeichnis
#[derive(Debug, Clone, serde::Serialize)]
pub struct Person {
    #[serde(skip)]
    pub dn: String,
    pub username: String,
    pub name: Option<String>,
    pub email: Option<String>,
}

pub struct Directory {
    cfg: LdapConfig,
}

impl Directory {
    pub fn new(cfg: LdapConfig) -> Self {
        if cfg.encryption == LdapEncryption::None {
            tracing::warn!(
                "{}",
                crate::l!(
                    "LDAP ohne Verschlüsselung: Passwörter gehen im Klartext an {}",
                    "LDAP without encryption: passwords go to {} in plain text",
                    cfg.url()
                )
            );
        }
        Self { cfg }
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.cfg.timeout_secs.max(1))
    }

    /// Verbindung, bei Bedarf schon mit dem Dienstkonto angemeldet
    async fn connect(&self) -> Result<Ldap> {
        let settings = LdapConnSettings::new()
            .set_conn_timeout(self.timeout())
            .set_starttls(self.cfg.encryption == LdapEncryption::Starttls)
            .set_no_tls_verify(!self.cfg.tls_verify);
        let url = self.cfg.url();
        let (conn, mut ldap) = LdapConnAsync::with_settings(settings, &url)
            .await
            .with_context(|| crate::l!("Verbindung zu {url}", "connection to {url}"))?;
        ldap3::drive!(conn);
        if let (Some(dn), Some(pw)) = (&self.cfg.bind_dn, &self.cfg.bind_password) {
            ldap.with_timeout(self.timeout())
                .simple_bind(dn, pw)
                .await?
                .success()
                .with_context(|| {
                    crate::l!("Anmeldung des Dienstkontos", "bind of the service account")
                })?;
        }
        Ok(ldap)
    }

    async fn search(&self, ldap: &mut Ldap, filter: &str, limit: i32) -> Result<Vec<Person>> {
        let attrs = [
            &self.cfg.username_attribute,
            &self.cfg.name_attribute,
            &self.cfg.mail_attribute,
        ];
        let result = ldap
            .with_timeout(self.timeout())
            .with_search_options(SearchOptions::new().sizelimit(limit))
            .search(&self.cfg.base_dn, Scope::Subtree, filter, attrs.to_vec())
            .await?;
        // Mehr Treffer als erlaubt ist für die Suche kein Fehler, ohne einen Treffer aber eine
        // gestörte Antwort: der Abgleich hielte sonst jedes Konto für nicht im Verzeichnis
        if result.1.rc != SIZE_LIMIT_EXCEEDED || result.0.is_empty() {
            result.1.clone().success().with_context(|| {
                crate::l!(
                    "Suche nach {filter} unter {}",
                    "search for {filter} under {}",
                    self.cfg.base_dn
                )
            })?;
        }
        Ok(result
            .0
            .into_iter()
            .filter_map(|e| self.person(SearchEntry::construct(e)))
            .collect())
    }

    fn person(&self, entry: SearchEntry) -> Option<Person> {
        // Die Namen der Attribute kommen je nach Server in anderer Schreibweise zurück.
        let attr = |name: &str| {
            entry
                .attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .and_then(|(_, v)| v.first())
                .cloned()
        };
        Some(Person {
            username: attr(&self.cfg.username_attribute)?.to_lowercase(),
            name: attr(&self.cfg.name_attribute),
            email: attr(&self.cfg.mail_attribute),
            dn: entry.dn,
        })
    }

    /// Genau ein Eintrag zum Benutzernamen; keiner oder mehrere gelten als nicht gefunden
    async fn lookup(&self, ldap: &mut Ldap, username: &str) -> Result<Option<Person>> {
        let mut found = self.matches(ldap, username).await?.into_iter();
        Ok(match (found.next(), found.next()) {
            (Some(person), None) => Some(person),
            _ => None,
        })
    }

    async fn matches(&self, ldap: &mut Ldap, username: &str) -> Result<Vec<Person>> {
        let filter = self
            .cfg
            .user_filter
            .replace("{username}", &ldap_escape(username.trim()));
        self.search(ldap, &filter, 2).await
    }

    /// Gibt es den Namen im Verzeichnis — mindestens einmal? Anders als beim Anmelden zählt hier
    /// „mehrere" als gefunden; welchen Eintrag man nähme, ist keine Frage des Abgleichs.
    async fn present(&self, ldap: &mut Ldap, username: &str) -> Result<bool> {
        let filter = self
            .cfg
            .user_filter
            .replace("{username}", &ldap_escape(username.trim()));
        Ok(!self.search(ldap, &filter, 1).await?.is_empty())
    }

    /// Eintrag zu einem Benutzernamen, ohne Passwort
    pub async fn find(&self, username: &str) -> Result<Option<Person>> {
        Ok(self.find_many(&[username]).await?.pop().flatten())
    }

    /// Einträge zu mehreren Benutzernamen über eine Verbindung, in derselben Reihenfolge
    pub async fn find_many(&self, usernames: &[&str]) -> Result<Vec<Option<Person>>> {
        let mut ldap = self.connect().await?;
        let mut found = Vec::with_capacity(usernames.len());
        let mut result = Ok(());
        for name in usernames {
            match self.lookup(&mut ldap, name).await {
                Ok(person) => found.push(person),
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        let _ = ldap.unbind().await;
        result.map(|_| found)
    }

    /// Personen, bei denen jedes Wort der Anfrage am Anfang eines der Suchattribute steht
    pub async fn search_people(&self, query: &str) -> Result<Vec<Person>> {
        let words: Vec<_> = query.split_whitespace().take(4).collect();
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let mut filter = format!("(&{}", self.cfg.person_filter);
        for word in words {
            let word = ldap_escape(word);
            filter.push_str("(|");
            for attr in &self.cfg.search_attributes {
                filter.push_str(&format!("({attr}={word}*)"));
            }
            filter.push(')');
        }
        filter.push(')');
        let mut ldap = self.connect().await?;
        let people = self
            .search(&mut ldap, &filter, self.cfg.search_limit.max(1))
            .await;
        let _ = ldap.unbind().await;
        let mut people = people?;
        people.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.username.cmp(&b.username))
        });
        Ok(people)
    }

    /// Prüft Benutzername und Passwort. `None` heißt: unbekannt oder Passwort falsch; ein Fehler
    /// heißt, der Server war nicht erreichbar oder hat die Anfrage nicht beantwortet.
    pub async fn authenticate(&self, username: &str, password: &str) -> Result<Option<Person>> {
        // Ein leeres Passwort wäre eine anonyme Anmeldung, die der Server als Erfolg meldet.
        if password.is_empty() {
            return Ok(None);
        }
        let mut ldap = self.connect().await?;
        let result = async {
            let Some(person) = self.lookup(&mut ldap, username).await? else {
                return Ok(None);
            };
            let bind = ldap
                .with_timeout(self.timeout())
                .simple_bind(&person.dn, password)
                .await?;
            match bind.rc {
                0 => Ok(Some(person)),
                INVALID_CREDENTIALS => Ok(None),
                _ => Err(
                    anyhow::Error::new(bind.success().unwrap_err()).context(crate::l!(
                        "Anmeldung am LDAP-Server",
                        "bind at the LDAP server"
                    )),
                ),
            }
        }
        .await;
        let _ = ldap.unbind().await;
        result
    }

    /// Der tägliche Abgleich aus dem Konzept: Wer im Verzeichnis nicht mehr
    /// geführt wird (etwa nach dem Verlassen der Organisation), verliert den Zugang — sein Konto
    /// wird deaktiviert, womit Anmeldung, Sitzungen und Keys an den Flags in der Datenbank
    /// scheitern. Administratoren und das Konto aus der Konfiguration bleiben unangetastet,
    /// damit niemand sich selbst aussperrt; ein von Hand deaktiviertes Konto aktiviert der
    /// Abgleich nicht zurück, eines, das er selbst deaktiviert hat, schon, sobald es wieder im
    /// Verzeichnis steht. Bringt das Verzeichnis keine Antwort, bleibt alles wie es ist.
    pub async fn reconcile(&self, db: &Db) -> Result<Reconciled> {
        let candidates = reconcile_candidates(db)?;
        let returning = db.deactivated_by_directory()?;
        if candidates.is_empty() && returning.is_empty() {
            return Ok(Reconciled::default());
        }
        // Erst alle prüfen, dann ändern: Eine Antwort, die viele Konten auf einmal vermisst,
        // ist eher ein Fehler im Verzeichnis (Leserecht weg, base_dn oder user_filter passen
        // nach einem Umbau nicht mehr) als ein Massenabgang
        let mut ldap = self.connect().await?;
        let checked = async {
            let mut missing = Vec::new();
            for user in &candidates {
                // person() führt Verzeichnisnamen kleingeschrieben; ein von Hand mit anderer
                // Schreibweise angelegtes Konto wäre sonst „nicht gefunden“
                if !self
                    .present(&mut ldap, &user.username.to_lowercase())
                    .await?
                {
                    missing.push(user.username.clone());
                }
            }
            let mut back = Vec::new();
            for name in &returning {
                if self.present(&mut ldap, name).await? {
                    back.push(name.clone());
                }
            }
            anyhow::Ok((missing, back))
        }
        .await;
        let _ = ldap.unbind().await;
        // Antwortet das Verzeichnis nicht, bleibt alles, wie es ist
        let (missing, back) = checked?;
        if implausible(missing.len(), candidates.len()) {
            bail!(crate::l!(
                "{} von {} Konten nicht im Verzeichnis gefunden; das sieht nach einem Fehler in [ldap] oder im Verzeichnis aus, nichts deaktiviert",
                "{} of {} accounts not found in the directory; this looks like an error in [ldap] or in the directory, nothing deactivated",
                missing.len(),
                candidates.len()
            ));
        }
        for name in &back {
            db.set_active_by_directory(name, true)?;
        }
        for name in &missing {
            db.set_active_by_directory(name, false)?;
        }
        Ok(Reconciled {
            deactivated: missing.len(),
            reactivated: back.len(),
        })
    }
}

/// Ergebnis einer Runde des LDAP-Abgleichs
#[derive(Debug, Default, PartialEq)]
pub struct Reconciled {
    pub deactivated: usize,
    pub reactivated: usize,
}

/// Fehlt mehr als die Hälfte der geprüften Konten, ändert der Abgleich nichts. Selbst am
/// Semesterende verlässt nicht die Mehrheit auf einmal die Hochschule.
fn implausible(missing: usize, checked: usize) -> bool {
    checked >= 2 && missing * 2 > checked
}

/// Konten, die der Abgleich prüft: aus dem Verzeichnis, aktiv, keine Administratoren, nicht
/// das Konto aus der Konfiguration. Deaktivierte sind erledigt und müssen nicht erneut gesucht
/// werden; lokal registrierte stehen nie im Verzeichnis.
fn reconcile_candidates(db: &Db) -> Result<Vec<crate::accounts::User>> {
    Ok(db
        .list_users()?
        .into_iter()
        .filter(|u| {
            u.source == "ldap"
                && u.active
                && u.role != Role::Admin
                && !db.is_config_admin(&u.username)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_checks_active_non_admins() {
        let db = Db::open(":memory:").unwrap();
        db.ensure_admin("chefin").unwrap(); // Konto aus der Konfiguration und Administrator
        db.create_user("system", "zweite", None, Role::Admin)
            .unwrap();
        db.create_user("system", "dozent", None, Role::Lecturer)
            .unwrap();
        db.create_user("system", "student", None, Role::User)
            .unwrap();
        db.set_active("system", "student", false).unwrap();
        db.create_user("system", "nachbar", None, Role::User)
            .unwrap();
        for name in ["dozent", "student"] {
            db.set_source(name, "ldap").unwrap();
        }
        // Nur der aktive Nicht-Administrator wird gesucht: Administratoren und das Konto aus
        // der Konfiguration bleiben unangetastet, deaktivierte sind erledigt, lokale Konten
        // stehen nie im Verzeichnis.
        let names: Vec<String> = reconcile_candidates(&db)
            .unwrap()
            .into_iter()
            .map(|u| u.username)
            .collect();
        assert_eq!(names, ["dozent"]);
    }

    #[test]
    fn mass_disappearance_is_implausible() {
        assert!(!implausible(0, 0));
        assert!(!implausible(1, 1));
        assert!(!implausible(5, 10));
        assert!(implausible(6, 10));
        assert!(implausible(2, 2));
    }

    #[test]
    fn only_directory_deactivations_are_undone() {
        let db = Db::open(":memory:").unwrap();
        for name in ["anna", "bert"] {
            db.create_user("system", name, None, Role::User).unwrap();
            db.set_source(name, "ldap").unwrap();
        }
        db.set_active_by_directory("anna", false).unwrap();
        db.set_active("system", "bert", false).unwrap();
        assert_eq!(db.deactivated_by_directory().unwrap(), ["anna"]);
        // Die Anmeldung am Verzeichnis aktiviert anna wieder, bert bleibt deaktiviert
        assert!(db.directory_login("anna", None).unwrap().is_some());
        assert!(db.directory_login("bert", None).unwrap().is_none());
        assert!(db.deactivated_by_directory().unwrap().is_empty());
        // Von Hand reaktiviert und wieder vom Abgleich deaktiviert: wieder seins
        db.set_active_by_directory("anna", false).unwrap();
        db.set_active("system", "anna", false).unwrap();
        assert!(db.deactivated_by_directory().unwrap().is_empty());
    }
}
