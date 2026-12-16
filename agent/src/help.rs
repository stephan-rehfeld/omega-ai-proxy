//! Hilfe der Kommandozeile (`--help`) in der Sprache des Systems. Die Texte stehen auf Englisch
//! in den Doc-Kommentaren der Befehle; bei deutscher Locale ersetzt [`localize`] sie durch die
//! Fassungen aus [`GERMAN`], samt der Überschriften. Ein Test prüft, dass es zu jedem Text eine
//! deutsche Fassung gibt. Meldungen von clap selbst (etwa bei unbekannten Argumenten) bleiben
//! englisch.

use clap::Command;

/// Englischer Text der Hilfe und seine deutsche Fassung
const GERMAN: &[(&str, &str)] = &[
    ("Omega Agent", "Omega Agent"),
    ("Print help", "Hilfe anzeigen"),
    ("Print version", "Version anzeigen"),
    (
        "Print help (see more with '--help')",
        "Hilfe anzeigen (ausführlicher mit '--help')",
    ),
    (
        "Print this message or the help of the given subcommand(s)",
        "Diese Hilfe oder die der genannten Befehle anzeigen",
    ),
    (
        "Without a command the agent starts",
        "Ohne Befehl startet der Agent",
    ),
    (
        "Set up an additional machine: agent on the network, token, cards; prints the section for the proxy configuration (with sudo to /etc/omega, otherwise into the current directory)",
        "Einen weiteren Rechner einrichten: Agent im Netz, Token, Karten; gibt den Abschnitt für die Konfiguration des Proxys aus (mit sudo nach /etc/omega, sonst ins aktuelle Verzeichnis)",
    ),
    (
        "Answer to a question without asking, e.g. --set name=gpu2; repeatable",
        "Antwort auf eine Frage, ohne zu fragen, etwa --set name=gpu2; mehrfach",
    ),
    (
        "Take the suggestion for everything not given with --set",
        "Für alles, was nicht mit --set angegeben ist, den Vorschlag nehmen",
    ),
    (
        "Write the files into this directory instead of /etc/omega or the current one",
        "Dateien in dieses Verzeichnis schreiben statt nach /etc/omega bzw. ins aktuelle",
    ),
];

fn german(en: &str) -> Option<&'static str> {
    // clap entfernt den Punkt am Ende einer einzeiligen Hilfe
    let key = en.trim().trim_end_matches('.');
    GERMAN
        .iter()
        .find(|(e, _)| e.trim_end_matches('.') == key)
        .map(|(_, d)| *d)
}

/// Die Hilfe auf Deutsch, wenn `de`; sonst bleibt sie, wie sie ist
pub fn localize(mut cmd: Command, de: bool) -> Command {
    if !de {
        return cmd;
    }
    // Erst bauen, damit es die eingebauten Schalter --help und --version schon gibt
    cmd.build();
    to_german(cmd)
}

fn to_german(cmd: Command) -> Command {
    let about = cmd.get_about().map(|a| a.to_string());
    let long_about = cmd.get_long_about().map(|a| a.to_string());
    let mut cmd = cmd
        .help_template("{about-with-newline}\nAufruf: {usage}\n\n{all-args}{after-help}")
        .subcommand_help_heading("Befehle")
        .mut_args(|arg| {
            let help = arg.get_help().map(|h| h.to_string());
            let heading = if arg.is_positional() {
                "Argumente"
            } else {
                "Optionen"
            };
            let arg = arg.help_heading(heading);
            match help.as_deref().and_then(german) {
                Some(de) => arg.help(de),
                None => arg,
            }
        });
    if let Some(de) = about.as_deref().and_then(german) {
        cmd = cmd.about(de);
    }
    if let Some(de) = long_about.as_deref().and_then(german) {
        cmd = cmd.long_about(de);
    }
    cmd.mut_subcommands(to_german)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Alle Texte der Hilfe, die clap aus den Doc-Kommentaren und eingebaut erzeugt
    fn texts(cmd: &Command, out: &mut Vec<String>) {
        out.extend(cmd.get_about().map(|a| a.to_string()));
        out.extend(cmd.get_long_about().map(|a| a.to_string()));
        for arg in cmd.get_arguments() {
            out.extend(arg.get_help().map(|h| h.to_string()));
        }
        for sub in cmd.get_subcommands() {
            texts(sub, out);
        }
    }

    #[test]
    fn every_help_text_has_a_german_version() {
        let mut cmd = <crate::Args as clap::CommandFactory>::command();
        cmd.build();
        let mut all = Vec::new();
        texts(&cmd, &mut all);
        let missing: Vec<_> = all.iter().filter(|t| german(t).is_none()).collect();
        assert!(missing.is_empty(), "ohne deutsche Fassung: {missing:#?}");
    }

    #[test]
    fn german_help_renders() {
        let help = localize(<crate::Args as clap::CommandFactory>::command(), true)
            .render_help()
            .to_string();
        assert!(
            help.contains("Aufruf:") && help.contains("Befehle"),
            "{help}"
        );
    }

    #[test]
    fn german_help_covers_arguments_and_long_description() {
        let cmd = Command::new("omega-agent")
            .long_about("Without a command the agent starts.")
            .arg(clap::Arg::new("datei").help("Print version"));
        let mut de = localize(cmd, true);
        let help = de.render_long_help().to_string();
        // Positionelle Argumente unter eigener Überschrift, die lange Beschreibung übersetzt
        assert!(help.contains("Argumente:"), "{help}");
        assert!(help.contains("Ohne Befehl startet der Agent"), "{help}");
        assert!(help.contains("Version anzeigen"), "{help}");
        assert!(!help.contains("Without a command"), "{help}");
    }

    #[test]
    fn english_help_stays_as_it_is() {
        let help = localize(<crate::Args as clap::CommandFactory>::command(), false)
            .render_help()
            .to_string();
        assert!(
            help.contains("Usage:") && !help.contains("Aufruf:"),
            "{help}"
        );
    }
}
