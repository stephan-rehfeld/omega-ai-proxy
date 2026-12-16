//! Sprache von Log, Fehlermeldungen und Einrichtung des Agenten. Er hat keine Sprachdateien wie
//! der Proxy; die Texte stehen mit [`l!`](crate::l) auf Deutsch und Englisch direkt im Code.
//! Es gilt `language` aus der Konfiguration, sonst die Sprache des Systems: Deutsch, wenn
//! `LC_ALL`, `LC_MESSAGES` oder `LANG` (in dieser Reihenfolge, die erste gesetzte) mit `de`
//! beginnt, sonst Englisch.

use std::sync::OnceLock;

static ENGLISH: OnceLock<bool> = OnceLock::new();

/// Sprachcode aus den Umgebungsvariablen der Locale: "de" oder "en"
pub fn from_env(get: impl Fn(&str) -> Option<String>) -> &'static str {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|var| get(var).filter(|v| !v.is_empty()))
        .map(|v| {
            if v.to_ascii_lowercase().starts_with("de") {
                "de"
            } else {
                "en"
            }
        })
        .unwrap_or("en")
}

/// Sprache des Systems, "de" oder "en"
pub fn system() -> &'static str {
    from_env(|var| std::env::var(var).ok())
}

/// Legt die Sprache fest, etwa aus der Konfiguration; danach nicht mehr änderbar
pub fn set(code: &str) {
    let _ = ENGLISH.set(!code.trim().to_ascii_lowercase().starts_with("de"));
}

/// Ob Texte auf Englisch entstehen
pub fn english() -> bool {
    *ENGLISH.get_or_init(|| system() == "en")
}

/// Text in der Sprache des Agenten: `l!("{name}: gestoppt", "{name}: stopped")`
#[macro_export]
macro_rules! l {
    ($de:literal, $en:literal $(, $($arg:tt)*)?) => {
        if $crate::lang::english() {
            format!($en $(, $($arg)*)?)
        } else {
            format!($de $(, $($arg)*)?)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(from_env(env(&[("LANG", "de_DE.UTF-8")])), "de");
        assert_eq!(from_env(env(&[("LANG", "en_US.UTF-8")])), "en");
        assert_eq!(from_env(env(&[("LANG", "C.UTF-8")])), "en");
        assert_eq!(from_env(env(&[])), "en");
        // LC_ALL vor LC_MESSAGES vor LANG; leere Werte zählen nicht
        assert_eq!(
            from_env(env(&[
                ("LC_ALL", ""),
                ("LC_MESSAGES", "de_AT"),
                ("LANG", "en_GB")
            ])),
            "de"
        );
        assert_eq!(
            from_env(env(&[("LC_ALL", "en_US"), ("LANG", "de_DE")])),
            "en"
        );
    }

    #[test]
    fn language_cannot_change_once_chosen() {
        // Die Sprache gilt für den ganzen Prozess; nach der ersten Verwendung ändert set nichts
        // mehr. Der Test stellt sie deshalb nicht um, sondern versucht es nur.
        let before = english();
        set(if before { " DE " } else { "en" });
        assert_eq!(english(), before);
        assert_eq!(
            crate::l!("{} gestoppt", "{} stopped", "qwen"),
            if before {
                "qwen stopped"
            } else {
                "qwen gestoppt"
            }
        );
    }
}
