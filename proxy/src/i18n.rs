//! Sprachen. Alle Texte, die Nutzer lesen, stehen je Sprache in `proxy/lang/<code>.json`: die
//! der Oberfläche ebenso wie Fehlermeldungen, Beschreibungen und die Datenauskunft des Servers.
//! Die Dateien sind ins Programm eingebettet; die Oberfläche lädt sie unter
//! `/omega/assets/lang-<code>.json`.
//!
//! Welche Sprache gilt: in einer Anfrage an die Verwaltungs-API die aus `Accept-Language` (die
//! Oberfläche schickt die des Kontos mit), für Mails die des Empfängers, sonst – Kommandozeile,
//! Hintergrunddienste – die der Installation (`language` in der Konfiguration).
//!
//! Eine weitere Sprache: `proxy/lang/<code>.json` mit allen Schlüsseln anlegen, hier in
//! `SOURCES` und `UNIVERSITY` eintragen und die Mail-Vorlagen unter `proxy/mail/<code>/`
//! (und `proxy/mail/university/<code>/`) ergänzen.
//!
//! Log, Audit-Log und interne Fehlermeldungen erreichen die Oberfläche nie; ihre Texte stehen
//! mit [`l!`] auf Deutsch und Englisch direkt im Code und entstehen immer in der Sprache der
//! Installation, auch während einer Anfrage in einer anderen Sprache.
//!
//! Die Texte sind neutral. Im Hochschulmodus (`profile = "university"`) gelten darüber die aus
//! `proxy/lang/<code>.university.json`: Die Rolle heißt Lecturer, die Gruppenverwaltung Lehre,
//! das Verzeichnis ist das der Hochschule.

use std::{
    cell::Cell,
    collections::HashMap,
    fmt::Display,
    future::Future,
    sync::{LazyLock, OnceLock},
};

/// Code und Inhalt der Sprachdateien; die erste ist die Rückfallsprache für fehlende Schlüssel
const SOURCES: &[(&str, &str)] = &[
    ("de", include_str!("../lang/de.json")),
    ("en", include_str!("../lang/en.json")),
];

/// Texte des Hochschulmodus, je Sprache in derselben Reihenfolge; nur Schlüssel, die es auch
/// in `SOURCES` gibt
const UNIVERSITY: &[(&str, &str)] = &[
    ("de", include_str!("../lang/de.university.json")),
    ("en", include_str!("../lang/en.university.json")),
];

fn catalogs(sources: &[(&str, &str)]) -> Vec<HashMap<String, String>> {
    sources
        .iter()
        .map(|(code, json)| {
            serde_json::from_str(json)
                .unwrap_or_else(|e| panic!("Sprachdatei {code} ist kein gültiges JSON: {e}"))
        })
        .collect()
}

static CATALOGS: LazyLock<Vec<HashMap<String, String>>> = LazyLock::new(|| catalogs(SOURCES));
static UNIVERSITY_CATALOGS: LazyLock<Vec<HashMap<String, String>>> =
    LazyLock::new(|| catalogs(UNIVERSITY));

/// Hochschulmodus, beim Start aus der Konfiguration gesetzt
static UNIVERSITY_MODE: OnceLock<bool> = OnceLock::new();

/// Sprachdateien für die Oberfläche im Hochschulmodus: Grundtexte mit den Texten darüber
static UNIVERSITY_JSON: LazyLock<Vec<String>> = LazyLock::new(|| {
    CATALOGS
        .iter()
        .zip(UNIVERSITY_CATALOGS.iter())
        .map(|(base, over)| {
            let mut merged: std::collections::BTreeMap<&String, &String> = base.iter().collect();
            merged.extend(over.iter());
            serde_json::to_string(&merged).expect("Texte als JSON")
        })
        .collect()
});

/// Schaltet den Hochschulmodus ein (beim Start, aus der Konfiguration)
pub fn set_university(on: bool) {
    let _ = UNIVERSITY_MODE.set(on);
}

/// Ob die Texte des Hochschulmodus gelten
pub fn university() -> bool {
    UNIVERSITY_MODE.get().copied().unwrap_or(false)
}

static INSTALL: OnceLock<Lang> = OnceLock::new();

tokio::task_local! {
    /// Sprache der laufenden Anfrage
    static REQUEST: Lang;
}

thread_local! {
    /// Sprache für synchrone Arbeit außerhalb der Anfrage-Task (spawn_blocking)
    static THREAD: Cell<Option<Lang>> = const { Cell::new(None) };
}

/// Eine der eingebauten Sprachen
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lang(usize);

impl Lang {
    pub const DE: Lang = Lang(0);
    pub const EN: Lang = Lang(1);

    /// Sprache zu einem Code wie "en" oder "en-GB"; nur der erste Teil zählt
    pub fn parse(code: &str) -> Option<Lang> {
        let primary = code.trim().split(['-', '_']).next()?.to_ascii_lowercase();
        SOURCES.iter().position(|(c, _)| *c == primary).map(Lang)
    }

    pub fn all() -> impl Iterator<Item = Lang> {
        (0..SOURCES.len()).map(Lang)
    }

    /// Stelle in der Liste der Sprachen, etwa für eingebaute Mail-Vorlagen
    pub fn index(self) -> usize {
        self.0
    }

    pub fn code(self) -> &'static str {
        SOURCES[self.0].0
    }

    /// Name der Sprache in ihr selbst, etwa „English“
    pub fn name(self) -> &'static str {
        self.get("_name").unwrap_or(self.code())
    }

    /// Die Sprachdatei, wie sie die Oberfläche lädt
    pub fn json(self) -> &'static str {
        if university() {
            UNIVERSITY_JSON[self.0].as_str()
        } else {
            SOURCES[self.0].1
        }
    }

    /// Sprache der Installation (`language` in der Konfiguration), ohne Angabe Deutsch
    pub fn install() -> Lang {
        *INSTALL.get().unwrap_or(&Lang::DE)
    }

    /// Sprache, in der gerade Texte entstehen: die der Anfrage, sonst die der Installation
    /// Sprache, in der gerade Texte entstehen: eine mit [`Lang::with`] gesetzte (etwa die des
    /// Empfängers einer Mail), sonst die der Anfrage, sonst die der Installation
    pub fn current() -> Lang {
        THREAD
            .with(Cell::get)
            .or_else(|| REQUEST.try_with(|l| *l).ok())
            .unwrap_or_else(Lang::install)
    }

    /// Führt `f` mit dieser Sprache aus, auch innerhalb einer Anfrage in anderer Sprache
    pub fn with<T>(self, f: impl FnOnce() -> T) -> T {
        scope_sync(self, f)
    }

    /// Zeitpunkt als Datum und Uhrzeit in der Schreibweise der Sprache
    pub fn datetime(self, ts: i64) -> String {
        use chrono::TimeZone;
        chrono::Local
            .timestamp_opt(ts, 0)
            .single()
            .map(|t| t.format(self.text("fmt.datetime")).to_string())
            .unwrap_or_default()
    }

    /// Erste unterstützte Sprache aus einer Kopfzeile `Accept-Language`
    pub fn from_accept_language(header: &str) -> Option<Lang> {
        header
            .split(',')
            .map(|part| part.split(';').next().unwrap_or(""))
            .find_map(Lang::parse)
    }

    fn get(self, key: &str) -> Option<&'static str> {
        university()
            .then(|| UNIVERSITY_CATALOGS[self.0].get(key))
            .flatten()
            .or_else(|| CATALOGS[self.0].get(key))
            .map(String::as_str)
    }

    /// Text zum Schlüssel; fehlt er, der deutsche, sonst der Schlüssel selbst
    pub fn text(self, key: &str) -> &'static str {
        self.get(key)
            .or_else(|| Lang::DE.get(key))
            .unwrap_or_else(|| {
                tracing::warn!(
                    "{}",
                    crate::l!(
                        "Text {key} fehlt in den Sprachdateien",
                        "text {key} is missing from the language files"
                    )
                );
                // Einmal leaken je fehlendem Schlüssel ist verschmerzbar; kommt in Tests nicht vor
                Box::leak(key.to_string().into_boxed_str())
            })
    }

    /// Text zum Schlüssel mit eingesetzten Platzhaltern {name}
    pub fn tr(self, key: &str, args: &[(&str, &dyn Display)]) -> String {
        fill(self.text(key), args)
    }
}

impl serde::Serialize for Lang {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.code())
    }
}

/// Sprache aus den Umgebungsvariablen der Locale: Deutsch, wenn die erste gesetzte von
/// `LC_ALL`, `LC_MESSAGES` und `LANG` mit `de` beginnt, sonst Englisch
pub fn language_from_env(get: impl Fn(&str) -> Option<String>) -> Lang {
    let de = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|var| get(var).filter(|v| !v.is_empty()))
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("de"));
    if de { Lang::DE } else { Lang::EN }
}

/// Sprache des Systems, etwa für die Einrichtung mit `omega-proxy init`
pub fn system_language() -> Lang {
    language_from_env(|var| std::env::var(var).ok())
}

/// Legt die Sprache der Installation fest (beim Start, aus der Konfiguration)
pub fn set_install(lang: Lang) {
    let _ = INSTALL.set(lang);
}

/// Führt `f` mit `lang` als Sprache der Anfrage aus
pub async fn scope<F: Future>(lang: Lang, f: F) -> F::Output {
    REQUEST.scope(lang, f).await
}

/// Für synchrone Arbeit: auf einem anderen Thread (spawn_blocking) oder um innerhalb einer
/// Anfrage Texte in einer anderen Sprache zu erzeugen. `f` darf nichts awaiten, sonst gälte die
/// Sprache für andere Tasks auf demselben Thread.
pub fn scope_sync<T>(lang: Lang, f: impl FnOnce() -> T) -> T {
    let before = THREAD.with(|t| t.replace(Some(lang)));
    let result = f();
    THREAD.with(|t| t.set(before));
    result
}

/// Text in der aktuellen Sprache; siehe [`tr!`]
pub fn tr(key: &str, args: &[(&str, &dyn Display)]) -> String {
    Lang::current().tr(key, args)
}

/// Ersetzt {name} durch den Wert; unbekannte Platzhalter bleiben stehen
fn fill(text: &str, args: &[(&str, &dyn Display)]) -> String {
    if args.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('}') {
            Some(end) if args.iter().any(|(k, _)| *k == &after[..end]) => {
                let (_, v) = args.iter().find(|(k, _)| *k == &after[..end]).unwrap();
                out.push_str(&v.to_string());
                rest = &after[end + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Text für Log, Audit-Log und interne Fehler, in der Sprache der Installation:
/// `l!("Gruppe {name} angelegt", "Group {name} created")`. Platzhalter wie bei `format!`; auch
/// `tr!` in den Argumenten liefert die Sprache der Installation, nicht die der Anfrage.
#[macro_export]
macro_rules! l {
    ($de:literal, $en:literal $(, $($arg:tt)*)?) => {
        $crate::i18n::Lang::install().with(|| {
            if $crate::i18n::Lang::install() == $crate::i18n::Lang::EN {
                format!($en $(, $($arg)*)?)
            } else {
                format!($de $(, $($arg)*)?)
            }
        })
    };
}

/// Text in der aktuellen Sprache: `tr!("err.no_user", name = username)`
#[macro_export]
macro_rules! tr {
    ($key:expr) => {
        $crate::i18n::tr($key, &[])
    };
    ($key:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::tr($key, &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(start) = rest.find('{') {
            let after = &rest[start + 1..];
            match after.find('}') {
                Some(end)
                    if after[..end]
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_') =>
                {
                    out.insert(after[..end].to_string());
                    rest = &after[end + 1..];
                }
                _ => rest = after,
            }
        }
        out
    }

    #[test]
    fn system_language_from_locale() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |var: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == var)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(language_from_env(env(&[("LANG", "de_DE.UTF-8")])), Lang::DE);
        assert_eq!(language_from_env(env(&[("LANG", "en_US.UTF-8")])), Lang::EN);
        assert_eq!(language_from_env(env(&[("LANG", "C.UTF-8")])), Lang::EN);
        assert_eq!(language_from_env(env(&[])), Lang::EN);
        assert_eq!(
            language_from_env(env(&[
                ("LC_ALL", ""),
                ("LC_MESSAGES", "de_AT"),
                ("LANG", "en_GB")
            ])),
            Lang::DE
        );
    }

    #[test]
    fn log_texts_follow_the_installation_not_the_request() {
        assert_eq!(Lang::EN.code(), "en");
        // In den Tests ist die Installation deutsch; eine Anfrage auf Englisch ändert daran nichts
        let n = 3;
        let text = Lang::EN.with(|| crate::l!("{n} Sitzungen beendet", "{n} sessions ended"));
        assert_eq!(text, "3 Sitzungen beendet");
        let role = Lang::EN.with(|| crate::l!("Rolle {}", "role {}", crate::tr!("role.user")));
        assert_eq!(role, format!("Rolle {}", Lang::DE.text("role.user")));
    }

    #[test]
    fn all_languages_have_the_same_keys_and_placeholders() {
        let de = &CATALOGS[0];
        for lang in Lang::all().skip(1) {
            let other = &CATALOGS[lang.0];
            for (key, text) in de {
                let Some(t) = other.get(key) else {
                    panic!("{}: Schlüssel {key} fehlt", lang.code());
                };
                assert_eq!(
                    placeholders(text),
                    placeholders(t),
                    "{}: Platzhalter in {key}",
                    lang.code()
                );
            }
            for key in other.keys() {
                assert!(
                    de.contains_key(key),
                    "{}: Schlüssel {key} gibt es auf Deutsch nicht",
                    lang.code()
                );
            }
        }
    }

    #[test]
    fn university_texts_replace_existing_keys() {
        assert_eq!(
            UNIVERSITY.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            SOURCES.iter().map(|(c, _)| *c).collect::<Vec<_>>()
        );
        let de = &UNIVERSITY_CATALOGS[0];
        assert_eq!(
            de.get("role.lecturer").map(String::as_str),
            Some("Lecturer")
        );
        for (lang, over) in Lang::all().zip(UNIVERSITY_CATALOGS.iter()) {
            let base = &CATALOGS[lang.0];
            for (key, text) in over {
                let Some(b) = base.get(key) else {
                    panic!(
                        "{}.university: Schlüssel {key} gibt es sonst nicht",
                        lang.code()
                    );
                };
                assert_eq!(
                    placeholders(b),
                    placeholders(text),
                    "{}: {key}",
                    lang.code()
                );
                assert!(
                    de.contains_key(key),
                    "{}.university: {key} fehlt auf Deutsch",
                    lang.code()
                );
            }
            assert_eq!(
                over.len(),
                de.len(),
                "{}.university: andere Schlüssel",
                lang.code()
            );
            // Neutral heißen die Rollen anders; und die Fakultät kommt in keinem Modus vor
            for texts in [base, over] {
                assert!(
                    texts.values().all(|t| !t.contains("EFI")),
                    "{}",
                    lang.code()
                );
            }
        }
        assert_eq!(
            CATALOGS[0].get("role.lecturer").map(String::as_str),
            Some("Gruppenleiter")
        );
    }

    #[test]
    fn plural_keys_come_with_other() {
        for (lang, cat) in Lang::all().zip(CATALOGS.iter()) {
            for key in cat.keys() {
                if let Some(base) = key.strip_suffix(".one") {
                    assert!(
                        cat.contains_key(&format!("{base}.other")),
                        "{}: {base}.other fehlt",
                        lang.code()
                    );
                }
            }
        }
    }

    #[test]
    fn parse_and_accept_language() {
        assert_eq!(Lang::parse("en-GB").map(Lang::code), Some("en"));
        assert_eq!(Lang::parse("DE").map(Lang::code), Some("de"));
        assert_eq!(Lang::parse("fr"), None);
        assert_eq!(
            Lang::from_accept_language("fr-FR, en;q=0.8, de;q=0.5").map(Lang::code),
            Some("en")
        );
        assert_eq!(Lang::from_accept_language("fr"), None);
    }

    #[test]
    fn placeholders_are_filled() {
        let en = Lang::parse("en").unwrap();
        assert_eq!(
            en.tr("keys.created", &[("name", &"laptop")]),
            "Key “laptop” created."
        );
        assert_eq!(
            fill("{a} und {b} {unbekannt} {", &[("a", &1), ("b", &"zwei")]),
            "1 und zwei {unbekannt} {"
        );
    }

    #[tokio::test]
    async fn request_language_wins_over_installation() {
        let en = Lang::parse("en").unwrap();
        assert_eq!(Lang::current(), Lang::install());
        let inside = scope(en, async { Lang::current() }).await;
        assert_eq!(inside, en);
        assert_eq!(scope_sync(en, Lang::current), en);
        assert_eq!(Lang::current(), Lang::install());
        // Die ausdrücklich gesetzte Sprache gilt auch in einer Anfrage
        let mail = scope(Lang::DE, async { en.with(Lang::current) }).await;
        assert_eq!(mail, en);
    }

    #[test]
    fn missing_key_falls_back_to_the_key_itself() {
        assert_eq!(Lang::EN.text("gibt.es.nicht"), "gibt.es.nicht");
        assert_eq!(
            Lang::DE.tr("gibt.es.nicht.{x}", &[("x", &1)]),
            "gibt.es.nicht.1"
        );
    }

    #[test]
    fn ui_gets_the_plain_language_file_outside_university_mode() {
        assert!(!university());
        for lang in Lang::all() {
            let texts: HashMap<String, String> = serde_json::from_str(lang.json()).unwrap();
            assert_eq!(texts.get("_name").map(String::as_str), Some(lang.name()));
            assert_eq!(texts.len(), CATALOGS[lang.0].len());
        }
    }
}
