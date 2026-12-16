//! Hilfe der Kommandozeile (`--help`) in der Sprache des Systems. Die Texte stehen auf Englisch
//! in den Doc-Kommentaren der Befehle; bei deutscher Locale ersetzt [`localize`] sie durch die
//! Fassungen aus [`GERMAN`], samt der Überschriften. Ein Test prüft, dass es zu jedem Text eine
//! deutsche Fassung gibt. Meldungen von clap selbst (etwa bei unbekannten Argumenten) bleiben
//! englisch.

use clap::Command;

/// Englischer Text der Hilfe und seine deutsche Fassung
const GERMAN: &[(&str, &str)] = &[
    ("Omega AI Proxy", "Omega AI Proxy"),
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
        "Act as this user, with the permissions of their role. Without it, the operator acts on the server with all permissions.",
        "Als dieser Benutzer handeln, mit den Rechten seiner Rolle. Ohne handelt der Betreiber auf dem Server mit allen Rechten.",
    ),
    (
        "Set up: asks for deployment, address, sign-in and engines and writes the configuration (with sudo to /etc/omega, otherwise into the current directory)",
        "Einrichten: fragt nach Einsatz, Adresse, Anmeldung und Engines und schreibt die Konfiguration (mit sudo nach /etc/omega, sonst ins aktuelle Verzeichnis)",
    ),
    ("Start the proxy", "Proxy starten"),
    (
        "Manage users (administrators)",
        "Benutzer verwalten (Administratoren)",
    ),
    (
        "Manage groups (group managers)",
        "Gruppen verwalten (Gruppenleiter)",
    ),
    ("Manage API keys", "API-Keys verwalten"),
    (
        "Schedule: pins, exclusive use and model windows (administrators)",
        "Zeitplan: Pins, exklusive Nutzung und Modellzeitfenster (Administratoren)",
    ),
    (
        "GDPR data access report and erasure (administrators)",
        "Datenauskunft und Löschung nach DSGVO (Administratoren)",
    ),
    (
        "Take machines out of the pool and back in (administrators)",
        "Rechner aus dem Pool nehmen und wieder aufnehmen (Administratoren)",
    ),
    (
        "Quotas: how much keys may use (group managers)",
        "Kontingente: wie viel Keys nutzen dürfen (Gruppenleiter)",
    ),
    (
        "Stored usage (administrators)",
        "Gespeicherte Nutzung (Administratoren)",
    ),
    ("Audit log (administrators)", "Audit-Log (Administratoren)"),
    (
        "Recording for debugging, only for your own keys",
        "Aufzeichnung für Debugging, nur für eigene Keys",
    ),
    (
        "Mails not sent yet, including those with errors (administrators)",
        "Mails, die noch nicht versandt sind, auch solche mit Fehler (Administratoren)",
    ),
    (
        "Check mail sending and create templates (administrators)",
        "Mailversand prüfen und Vorlagen anlegen (Administratoren)",
    ),
    (
        "Sessions for the management API, for scripts",
        "Sitzungen für die Verwaltungs-API, etwa für Skripte",
    ),
    (
        "Recommended engine settings and detected problems (administrators)",
        "Empfohlene Einstellungen der Engines und erkannte Probleme (Administratoren)",
    ),
    (
        "Check the LDAP server settings (administrators)",
        "Einstellungen des LDAP-Servers prüfen (Administratoren)",
    ),
    ("Entry for a user name", "Eintrag zu einem Benutzernamen"),
    (
        "Search people as in the interface",
        "Personen suchen wie in der Oberfläche",
    ),
    (
        "Check sign-in; the password is read from standard input",
        "Anmeldung prüfen; das Passwort wird von der Standardeingabe gelesen",
    ),
    (
        "Compare the accounts with the directory now, as the proxy does daily",
        "Konten jetzt mit dem Verzeichnis abgleichen, wie es der Proxy täglich tut",
    ),
    (
        "Create a session; the token is shown only once",
        "Sitzung anlegen; das Token wird nur einmal angezeigt",
    ),
    (
        "Record the next N requests of one of your own keys, including responses",
        "Die nächsten N Anfragen eines eigenen Keys samt Antworten aufzeichnen",
    ),
    (
        "Stop the running recording of one of your own keys; it is then ready for download",
        "Laufende Aufzeichnung eines eigenen Keys beenden; sie liegt dann zum Herunterladen bereit",
    ),
    ("Your own recordings", "Eigene Aufzeichnungen"),
    (
        "Save a finished recording as JSONL; it is deleted afterwards",
        "Fertige Aufzeichnung als JSONL speichern; danach wird sie gelöscht",
    ),
    (
        "Send a test mail directly through the SMTP server, without the outbox",
        "Testmail direkt über den SMTP-Server schicken, ohne Postausgang",
    ),
    (
        "Create missing templates with the default text and show the directory",
        "Fehlende Vorlagen mit dem Standardtext anlegen und das Verzeichnis zeigen",
    ),
    (
        "Create an account; with auth.registration = \"ldap\" or \"local\" this happens at registration",
        "Konto anlegen; mit auth.registration = \"ldap\" oder \"local\" geschieht das bei der Registrierung",
    ),
    ("user, lecturer or admin", "user, lecturer oder admin"),
    (
        "Make group manager (lecturer) or administrator, or demote",
        "Zum Gruppenleiter (lecturer) oder Administrator ernennen oder zurückstufen",
    ),
    (
        "Set a password: for sign-in with password (auth.methods) or as an initial password to set up a passkey or authenticator app on the first sign-in",
        "Passwort setzen: für die Anmeldung mit Passwort (auth.methods) oder als Startpasswort, mit dem man bei der ersten Anmeldung Passkey oder Authenticator-App einrichtet",
    ),
    (
        "Read from standard input if omitted; on the command line everyone would see it in `ps`",
        "Ohne Angabe von der Standardeingabe; in der Kommandozeile sähe es jeder in `ps`",
    ),
    (
        "Block: no sign-in, keys are rejected",
        "Sperren: keine Anmeldung, Keys werden abgewiesen",
    ),
    (
        "Deactivate, because the account is missing from the directory (LDAP comparison)",
        "Deaktivieren, weil das Konto im Verzeichnis fehlt (LDAP-Abgleich)",
    ),
    (
        "Members and quotas of the group",
        "Mitglieder und Kontingente der Gruppe",
    ),
    (
        "Add people, even those without an account",
        "Personen hinzufügen, auch solche ohne Konto",
    ),
    (
        "Delete a group; no quotas may be assigned to it anymore",
        "Gruppe löschen; ihr dürfen keine Kontingente mehr zugeteilt sein",
    ),
    (
        "Create a new key; it is shown only once",
        "Neuen Key anlegen; er wird nur einmal angezeigt",
    ),
    (
        "Super key: may always do everything, regardless of all restrictions (administrators)",
        "Super-Key: darf unabhängig von allen Einschränkungen immer alles (Administratoren)",
    ),
    (
        "Quota the key is charged against; without it the key is unlimited (group managers and above)",
        "Kontingent, gegen das der Key abgerechnet wird; ohne ist er unbegrenzt (ab Gruppenleiter)",
    ),
    (
        "Owner, if not the acting user (administrators)",
        "Inhaber, falls nicht der Handelnde (Administratoren)",
    ),
    (
        "Visible keys with usage today and in total",
        "Sichtbare Keys mit Verbrauch heute und insgesamt",
    ),
    (
        "Change the quota of a key: ID or \"none\" for unlimited (only owner or operator)",
        "Kontingent eines Keys ändern: ID oder \"none\" für unbegrenzt (nur Inhaber oder Betreiber)",
    ),
    (
        "When an entry applies; permanently without any",
        "Wann ein Eintrag gilt; ohne Angaben dauerhaft",
    ),
    (
        "Start, e.g. \"2026-11-24 08:00\", \"2026-11-24\" or \"+10m\"",
        "Beginn, z. B. \"2026-11-24 08:00\", \"2026-11-24\" oder \"+10m\"",
    ),
    ("End, format as for --from", "Ende, Format wie --from"),
    (
        "Weekdays, e.g. \"mon,wed\" or \"mon-fri\"",
        "Wochentage, z. B. \"mo,mi\" oder \"mo-fr\"",
    ),
    (
        "Time for --weekly, e.g. \"08:00-11:15\" or across midnight \"22:00-02:00\"; without: all day",
        "Uhrzeit für --weekly, z. B. \"08:00-11:15\" oder über Mitternacht \"22:00-02:00\"; ohne: ganztags",
    ),
    (
        "Only every n-th week, counted from the week of --from (e.g. 2 for fortnightly)",
        "Nur jede n-te Woche, gezählt ab der Woche von --from (z. B. 2 für alle 14 Tage)",
    ),
    (
        "Note, e.g. the course",
        "Anmerkung, z. B. die Lehrveranstaltung",
    ),
    (
        "Data access report as a printable HTML page on standard output",
        "Datenauskunft als druckbare HTML-Seite auf die Standardausgabe",
    ),
    (
        "Delete all data of the person; cannot be undone, not for administrators",
        "Alle Daten der Person löschen; nicht rückgängig zu machen, nicht für Administratoren",
    ),
    (
        "The word DELETE (or LÖSCHEN) as confirmation",
        "Zur Bestätigung das Wort LÖSCHEN (oder DELETE)",
    ),
    (
        "Take out of the pool: no new requests, running ones finish, then the models are unloaded",
        "Aus dem Pool nehmen: keine neuen Anfragen, laufende enden, danach werden die Modelle entladen",
    ),
    (
        "Reason, e.g. \"driver update\"",
        "Grund, z. B. \"Treiber-Update\"",
    ),
    ("Take back into the pool", "Wieder in den Pool aufnehmen"),
    (
        "Machines taken out by hand",
        "Von Hand herausgenommene Rechner",
    ),
    (
        "Pin a model: guaranteed in memory, never evicted",
        "Modell pinnen: garantiert im Speicher, wird nie verdrängt",
    ),
    (
        "Engine and model, e.g. ollama/qwen3:0.6b, llamacpp/qwen3-0.6b, vllm/qwen2.5-0.5b",
        "Engine und Modell, z. B. ollama/qwen3:0.6b, llamacpp/qwen3-0.6b, vllm/qwen2.5-0.5b",
    ),
    (
        "Machine; only needed if several offer the model",
        "Rechner; nur nötig, wenn mehrere das Modell anbieten",
    ),
    (
        "Maintenance: the machine is not in the pool during this time",
        "Wartung: der Rechner ist in dieser Zeit nicht im Pool",
    ),
    (
        "Exclusive use: only these groups, people and keys may use the system",
        "Exklusive Nutzung: nur diese Gruppen, Personen und Keys dürfen das System nutzen",
    ),
    (
        "Group names, e.g. \"ai-2026\"",
        "Gruppennamen, z. B. \"ki-2026\"",
    ),
    ("User names", "Benutzernamen"),
    ("Key IDs", "Key-IDs"),
    (
        "Model window: only these models are available",
        "Modellzeitfenster: nur diese Modelle sind verfügbar",
    ),
    (
        "Models as engine/model, e.g. \"ollama/qwen3:0.6b,vllm/qwen2.5-0.5b\"",
        "Modelle als engine/modell, z. B. \"ollama/qwen3:0.6b,vllm/qwen2.5-0.5b\"",
    ),
    (
        "Maximum per period (calendar periods in local time); unlimited if omitted",
        "Höchstwerte je Zeitraum (Kalenderzeiträume in Ortszeit); ohne Angabe unbegrenzt",
    ),
    (
        "Create a quota and assign it to a group (limits per member) or a person; --from/--until limit the validity (with a retention period at most twelve months from today, exactly that long without --until), --weekly/--time the usage times",
        "Kontingent anlegen und einer Gruppe (Grenzen je Mitglied) oder einer Person zuteilen; --from/--until begrenzen die Gültigkeit (mit Löschfrist höchstens zwölf Monate ab heute, ohne --until genau so lange), --weekly/--time die Nutzungszeiten",
    ),
    (
        "Group whose members use the quota",
        "Gruppe, deren Mitglieder das Kontingent nutzen",
    ),
    (
        "Person who uses the quota",
        "Person, die das Kontingent nutzt",
    ),
    (
        "For a group: limits for all members together instead of per member",
        "Bei einer Gruppe: Grenzen für alle Mitglieder zusammen statt je Mitglied",
    ),
    (
        "Only these models, as engine/model, e.g. \"ollama/qwen3:0.6b,vllm/qwen2.5-0.5b\"",
        "Nur diese Modelle, als engine/modell, z. B. \"ollama/qwen3:0.6b,vllm/qwen2.5-0.5b\"",
    ),
    (
        "Visible quotas: your own, assigned ones, all as administrator",
        "Sichtbare Kontingente: eigene, zugeteilte, als Administrator alle",
    ),
    (
        "Usage per period, for managers also per person",
        "Verbrauch je Zeitraum, für Verwaltende auch je Person",
    ),
    (
        "Remove a quota; no keys may be attached to it anymore",
        "Kontingent entfernen; es dürfen keine Keys mehr daran hängen",
    ),
    (
        "Delete individual entries older than N days; the quota counters are kept",
        "Einzeleinträge löschen, die älter als N Tage sind; die Zähler der Kontingente bleiben",
    ),
    (
        "Answer to a question without asking, e.g. --set public_url=https://ai.example.org; repeatable. The keys are listed in the handbook (section Setting up).",
        "Antwort auf eine Frage, ohne zu fragen, etwa --set public_url=https://ai.example.org; mehrfach. Die Schlüssel stehen im Handbuch (Abschnitt Einrichten).",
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
        let mut cmd = <crate::Cli as clap::CommandFactory>::command();
        cmd.build();
        let mut all = Vec::new();
        texts(&cmd, &mut all);
        let missing: Vec<_> = all.iter().filter(|t| german(t).is_none()).collect();
        assert!(missing.is_empty(), "ohne deutsche Fassung: {missing:#?}");
    }

    #[test]
    fn german_help_renders() {
        let help = localize(<crate::Cli as clap::CommandFactory>::command(), true)
            .render_help()
            .to_string();
        assert!(
            help.contains("Aufruf:") && help.contains("Befehle"),
            "{help}"
        );
    }

    #[test]
    fn long_help_is_translated_too() {
        let (en, de) = GERMAN[0];
        let cmd = Command::new("x").about(en).long_about(en);
        // Ohne Deutsch bleibt alles, wie es ist
        let same = localize(cmd.clone(), false);
        assert_eq!(
            same.get_long_about().map(|a| a.to_string()),
            Some(en.to_string())
        );
        let german = localize(cmd, true);
        assert_eq!(
            german.get_about().map(|a| a.to_string()),
            Some(de.to_string())
        );
        assert_eq!(
            german.get_long_about().map(|a| a.to_string()),
            Some(de.to_string())
        );
    }
}
