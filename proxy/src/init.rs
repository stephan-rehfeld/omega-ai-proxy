//! Einrichtung mit `omega-proxy init`: fragt im Terminal nach Einsatz, Adresse, Anmeldung, Mail,
//! Verzeichnis und Engines, findet laufende Engines und den Agenten selbst und schreibt die
//! Konfiguration.
//!
//! Mit Root-Rechten (sudo) und installiertem Paket schreibt es nach /etc/omega, mit den richtigen
//! Besitzern und Rechten, und sichert eine vorhandene Konfiguration vorher. Ohne Root-Rechte
//! schreibt es ins aktuelle Verzeichnis (Geheimnisse nur für den eigenen Benutzer lesbar) und gibt
//! am Ende die Befehle aus, die die Dateien an ihren Platz bringen. Die Pfade in der Datei sind in
//! beiden Fällen die endgültigen.
//!
//! Ohne Terminal (Docker, Ansible, Pipe) fragt es nicht: Jede Frage hat einen Schlüssel, die
//! Antwort kommt mit `--set schlüssel=wert`; mit `--yes` gelten für den Rest die Vorschläge.
//!
//! Es spricht die Sprache des Systems (Deutsch, wenn die Locale mit `de` beginnt, sonst
//! Englisch) und schlägt sie für `language` vor. Schlüssel und Auswahlen gibt es auf Deutsch und
//! Englisch, etwa `einsatz=heimnetz` oder `deployment=homelab`.

use std::{
    collections::HashMap,
    ffi::CString,
    io::{BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use rand::RngCore;
use serde_json::Value;

use crate::{config::Config, l};

/// Englische Namen der Schlüssel von `--set`, neben den deutschen
const KEY_NAMES: &[(&str, &str)] = &[
    ("einsatz", "deployment"),
    ("fortfahren", "continue"),
    ("pfade", "paths"),
    ("weitere_rechner", "more_machines"),
    ("schreiben", "write"),
    ("ersetzen", "replace"),
    ("smtp_verschluesselung", "smtp_encryption"),
    ("smtp_benutzer", "smtp_user"),
    ("smtp_passwort", "smtp_password"),
    ("absender", "sender"),
    ("testmail", "test_mail"),
    ("testmail_an", "test_mail_to"),
    ("ldap_verschluesselung", "ldap_encryption"),
    ("bind_passwort", "bind_password"),
    ("rechner", "machine"),
    ("speicher_mb", "memory_mb"),
    ("karten", "cards"),
];

/// Englische Namen der Auswahlen, neben den deutschen
const CHOICE_NAMES: &[(&str, &str)] = &[
    ("heimnetz", "homelab"),
    ("paket", "package"),
    ("lokal", "local"),
];

fn english() -> bool {
    crate::i18n::Lang::install() == crate::i18n::Lang::EN
}

/// Der deutsche Name zu einem Schlüssel oder einer Auswahl in einer der beiden Sprachen
fn canonical<'a>(names: &[(&'a str, &'a str)], name: &'a str) -> &'a str {
    names
        .iter()
        .find(|(_, en)| *en == name)
        .map_or(name, |(de, _)| de)
}

/// Name eines Schlüssels oder einer Auswahl in der Sprache der Einrichtung
fn shown<'a>(names: &[(&'a str, &'a str)], name: &'a str) -> &'a str {
    if english() {
        names
            .iter()
            .find(|(de, _)| *de == name)
            .map_or(name, |(_, en)| en)
    } else {
        name
    }
}

/// Schalter von `omega-proxy init`
#[derive(clap::Args, Debug)]
pub struct InitArgs {
    /// Answer to a question without asking, e.g. --set public_url=https://ai.example.org;
    /// repeatable. The keys are listed in the handbook (section Setting up).
    #[arg(long = "set", value_name = "SCHLÜSSEL=WERT")]
    set: Vec<String>,
    /// Take the suggestion for everything not given with --set
    #[arg(long)]
    yes: bool,
    /// Write the files into this directory instead of /etc/omega or the current one
    #[arg(long, value_name = "VERZEICHNIS")]
    output: Option<PathBuf>,
}

const ETC: &str = "/etc/omega";
const VAR: &str = "/var/lib/omega";
const AGENT_ENV: &str = "/etc/omega/agent.env";
const AGENT_TOML: &str = "/etc/omega/agent.toml";
/// Platzhalter, wenn das Token des Agenten ohne Root-Rechte nicht lesbar ist (wie im Paket)
const TOKEN_PLACEHOLDER: &str = "TOKEN-FROM-AGENT-ENV";

/// Wo die Einrichtung nach Engines, Agent und dessen Dateien sucht. Die Umgebungsvariablen
/// gibt es für die Systemtests (tests/multispark/init_test.py), die eigene Attrappen auf anderen
/// Ports starten; im Betrieb gelten immer die Vorgaben. Die Unit-Tests geben [`Env`] direkt vor.
fn local(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn ollama_url() -> String {
    local("OMEGA_TEST_OLLAMA_URL", "http://127.0.0.1:11434")
}

fn llamacpp_url() -> String {
    local("OMEGA_TEST_LLAMACPP_URL", "http://127.0.0.1:8081")
}

fn agent_url() -> String {
    local("OMEGA_TEST_AGENT_URL", "http://127.0.0.1:9100")
}

fn agent_env() -> String {
    local("OMEGA_TEST_AGENT_ENV", AGENT_ENV)
}

fn agent_toml() -> String {
    local("OMEGA_TEST_AGENT_TOML", AGENT_TOML)
}

/// Was die Einrichtung vom System nimmt: Rechte, Paket, Adressen und Dateien des Agenten, Name
/// des Rechners und Vorschläge. Im Betrieb aus [`Env::system`]; die Tests geben es vor, statt
/// die Umgebung des Prozesses zu ändern.
struct Env {
    root: bool,
    package: bool,
    ollama_url: String,
    llamacpp_url: String,
    agent_url: String,
    agent_env: String,
    agent_toml: String,
    host: String,
    /// Vorschlag für den ersten Administrator
    user: String,
    /// Vorschlag für `language`
    language: &'static str,
}

impl Env {
    fn system() -> Self {
        Self {
            root: is_root(),
            package: package_installed(),
            ollama_url: ollama_url(),
            llamacpp_url: llamacpp_url(),
            agent_url: agent_url(),
            agent_env: agent_env(),
            agent_toml: agent_toml(),
            host: hostname(),
            user: std::env::var("SUDO_USER")
                .or_else(|_| std::env::var("USER"))
                .ok()
                .filter(|u| !u.is_empty() && u != "root")
                .unwrap_or_else(|| "admin".into()),
            language: crate::i18n::system_language().code(),
        }
    }
}

/// Adresse ohne Schema für Meldungen, etwa 127.0.0.1:11434
fn bare(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, rest)| rest)
}

// ---------- Fragen ----------

/// Stellt die Fragen: zuerst gilt eine Antwort aus --set, dann im Terminal die Eingabe, ohne
/// Terminal oder mit --yes der Vorschlag; fehlt beides, ist das ein Fehler mit dem Schlüssel.
struct Ask {
    preset: HashMap<String, String>,
    interactive: bool,
    yes: bool,
    /// Woher die Antworten kommen: ohne Angabe von stdin (verdeckte über das Terminal), in
    /// Tests Zeile für Zeile aus einem vorgegebenen Text
    input: Option<Box<dyn BufRead + Send>>,
}

impl Ask {
    fn new(args: &InitArgs) -> Result<Self> {
        let mut preset = HashMap::new();
        for item in &args.set {
            let (k, v) = item.split_once('=').with_context(|| {
                l!(
                    "--set {item}: erwartet schlüssel=wert",
                    "--set {item}: expected key=value"
                )
            })?;
            preset.insert(canonical(KEY_NAMES, k.trim()).to_string(), v.to_string());
        }
        Ok(Self {
            preset,
            interactive: std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
            yes: args.yes,
            input: None,
        })
    }

    fn line(&mut self) -> Result<String> {
        match &mut self.input {
            Some(input) => read_line(input),
            None => read_line(&mut std::io::stdin().lock()),
        }
    }

    /// Eine Zeile ohne Anzeige: am Terminal mit ausgeschaltetem Echo, sonst aus der Vorgabe
    fn hidden(&mut self, prompt: &str) -> Result<String> {
        if self.input.is_none() {
            return read_hidden(prompt);
        }
        eprint!("{prompt}");
        self.line()
    }

    /// Frage mit Prüfung; `check` liefert den Wert oder die Meldung, warum er nicht geht
    fn text(
        &mut self,
        key: &str,
        question: &str,
        default: Option<&str>,
        check: impl Fn(&str) -> Result<String, String>,
    ) -> Result<String> {
        let name = shown(KEY_NAMES, key);
        if let Some(v) = self.preset.remove(key) {
            return check(v.trim()).map_err(|e| anyhow::anyhow!("--set {name}: {e}"));
        }
        if self.interactive && !self.yes {
            loop {
                match default {
                    Some(d) if !d.is_empty() => print!("{question} [{d}]: "),
                    _ => print!("{question}: "),
                }
                std::io::stdout().flush()?;
                let input = self.line()?;
                let input = input.trim();
                let value = if input.is_empty() {
                    default.unwrap_or("")
                } else {
                    input
                };
                match check(value) {
                    Ok(v) => return Ok(v),
                    Err(e) => println!("  {e}"),
                }
            }
        }
        match default {
            // Ohne Terminal gelten Vorschläge nur mit --yes; sonst nähme es still Werte an
            Some(d) if self.yes => check(d).map_err(|e| anyhow::anyhow!("{name}: {e}")),
            Some(_) => bail!(l!(
                "ohne Terminal: Antwort mit --set {name}=… angeben, oder --yes für die Vorschläge ({question})",
                "without a terminal: give the answer with --set {name}=…, or --yes for the suggestions ({question})"
            )),
            None => bail!(l!(
                "Angabe fehlt: --set {name}=… ({question})",
                "answer missing: --set {name}=… ({question})"
            )),
        }
    }

    /// Auswahl aus nummerierten Möglichkeiten; liefert die Kennung
    fn choice(
        &mut self,
        key: &str,
        question: &str,
        options: &[(&str, String)],
        default: &str,
    ) -> Result<String> {
        let ids: Vec<&str> = options.iter().map(|(id, _)| *id).collect();
        if self.interactive && !self.yes && !self.preset.contains_key(key) {
            println!("{question}");
            for (i, (_, label)) in options.iter().enumerate() {
                println!("  {}) {label}", i + 1);
            }
        }
        let n = options.len();
        let default_no = (ids.iter().position(|i| *i == default).unwrap_or(0) + 1).to_string();
        let names: Vec<&str> = ids.iter().map(|i| shown(CHOICE_NAMES, i)).collect();
        let picked = self.text(key, &l!("Auswahl", "Choice"), Some(&default_no), |v| {
            if let Ok(i) = v.parse::<usize>()
                && (1..=n).contains(&i)
            {
                return Ok(ids[i - 1].to_string());
            }
            let v = canonical(CHOICE_NAMES, v);
            if ids.contains(&v) {
                return Ok(v.to_string());
            }
            Err(l!("1 bis {n} oder {}", "1 to {n} or {}", names.join(", ")))
        })?;
        Ok(picked)
    }

    /// Wie [`Self::yes_no`], aber eine Antwort aus --set gilt für jede Frage mit diesem
    /// Schlüssel, etwa `ersetzen` für jede vorhandene Datei
    fn yes_no_each(&mut self, key: &str, question: &str, default: bool) -> Result<bool> {
        let preset = self.preset.get(key).cloned();
        let answer = self.yes_no(key, question, default);
        if let Some(v) = preset {
            self.preset.insert(key.to_string(), v);
        }
        answer
    }

    fn yes_no(&mut self, key: &str, question: &str, default: bool) -> Result<bool> {
        let hint = match (english(), default) {
            (false, true) => "J/n",
            (false, false) => "j/N",
            (true, true) => "Y/n",
            (true, false) => "y/N",
        };
        let answer = self.text(key, &format!("{question} [{hint}]"), Some(""), |v| match v
            .to_lowercase()
            .as_str()
        {
            "" => Ok(if default { "j" } else { "n" }.to_string()),
            "j" | "ja" | "y" | "yes" | "true" | "1" => Ok("j".into()),
            "n" | "nein" | "no" | "false" | "0" => Ok("n".into()),
            _ => Err(l!("j oder n", "y or n")),
        })?;
        Ok(answer == "j")
    }

    /// Passwort ohne Anzeige; leer, wenn `optional`
    fn secret(&mut self, key: &str, question: &str, optional: bool) -> Result<String> {
        if let Some(v) = self.preset.remove(key) {
            return Ok(v);
        }
        if self.interactive && !self.yes {
            loop {
                let v = self.hidden(&l!(
                    "{question} (wird nicht angezeigt): ",
                    "{question} (not shown): "
                ))?;
                if !v.is_empty() || optional {
                    return Ok(v);
                }
                println!("  {}", l!("darf nicht leer sein", "must not be empty"));
            }
        }
        if optional {
            return Ok(String::new());
        }
        let name = shown(KEY_NAMES, key);
        bail!(l!(
            "Angabe fehlt: --set {name}=… ({question})",
            "answer missing: --set {name}=… ({question})"
        ))
    }

    /// Schlüssel aus --set, die keine Frage gebraucht hat: meist Tippfehler
    fn unused(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .preset
            .keys()
            // ersetzen gilt erst beim Schreiben, nach dieser Prüfung
            .filter(|k| *k != "ersetzen")
            .map(|k| shown(KEY_NAMES, k).to_string())
            .collect();
        keys.sort();
        keys
    }
}

/// Eine Zeile ohne Zeilenende; Fehler, wenn die Eingabe zu Ende ist
fn read_line(input: &mut impl BufRead) -> Result<String> {
    let mut s = String::new();
    if input.read_line(&mut s)? == 0 {
        bail!(l!("Eingabe beendet", "input ended"));
    }
    Ok(s.trim_end_matches(['\r', '\n']).to_string())
}

/// Eine Zeile lesen, ohne sie anzuzeigen. Die Anzeige geht aus, bevor die Frage erscheint: Wer
/// schnell tippt oder aus einem Passwort-Manager einfügt, wäre sonst schneller. Die Frage geht auf
/// stderr, damit eine umgeleitete Ausgabe sauber bleibt; ohne Terminal (Pipe) wird einfach gelesen.
pub(crate) fn read_hidden(prompt: &str) -> Result<String> {
    // SAFETY: termios wird von tcgetattr vollständig gefüllt; nur die Eingabe des eigenen
    // Prozesses wird verändert und danach wiederhergestellt
    unsafe {
        let mut term: libc::termios = std::mem::zeroed();
        let hidden = libc::tcgetattr(0, &mut term) == 0;
        let old = term;
        if hidden {
            term.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &term);
        }
        eprint!("{prompt}");
        std::io::stderr().flush()?;
        let result = read_line(&mut std::io::stdin().lock());
        if hidden {
            libc::tcsetattr(0, libc::TCSANOW, &old);
            eprintln!();
        }
        result
    }
}

// ---------- Prüfungen ----------

fn non_empty(v: &str) -> Result<String, String> {
    if v.is_empty() {
        Err(l!("darf nicht leer sein", "must not be empty"))
    } else {
        Ok(v.to_string())
    }
}

fn check_url(v: &str) -> Result<String, String> {
    let v = v.trim_end_matches('/');
    match reqwest::Url::parse(v) {
        Ok(u) if matches!(u.scheme(), "http" | "https") && u.host_str().is_some() => {
            Ok(v.to_string())
        }
        _ => Err(l!(
            "eine Adresse mit http:// oder https://, etwa https://ai.example.org",
            "an address with http:// or https://, such as https://ai.example.org"
        )),
    }
}

fn check_port(v: &str) -> Result<String, String> {
    if v.is_empty() || v.parse::<u16>().is_ok_and(|p| p > 0) {
        Ok(v.to_string())
    } else {
        Err(l!("eine Portnummer oder leer", "a port number or empty"))
    }
}

fn check_number(v: &str) -> Result<String, String> {
    v.parse::<u64>()
        .map(|n| n.to_string())
        .map_err(|_| l!("eine Zahl (MB)", "a number (MB)"))
}

fn check_node_name(v: &str) -> Result<String, String> {
    if !v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        Ok(v.to_string())
    } else {
        Err(l!(
            "Buchstaben, Ziffern, Binde- und Unterstrich, Punkt",
            "letters, digits, hyphen, underscore, dot"
        ))
    }
}

// ---------- Umgebung ----------

fn is_root() -> bool {
    // SAFETY: geteuid hat keine Vorbedingungen
    unsafe { libc::geteuid() == 0 }
}

/// Kennung der Gruppe, falls es sie gibt
fn group_id(name: &str) -> Option<u32> {
    let name = CString::new(name).ok()?;
    // SAFETY: getgrnam liefert einen Zeiger in statischen Speicher oder null; gelesen wird sofort
    unsafe {
        let g = libc::getgrnam(name.as_ptr());
        (!g.is_null()).then(|| (*g).gr_gid)
    }
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: der Puffer ist groß genug und wird nullterminiert gelesen
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let name = if ok {
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).to_string()
    } else {
        String::new()
    };
    // Für den Namen des Rechners nur der erste Teil, ohne Domain
    let short: String = name
        .split('.')
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    if short.is_empty() {
        "gpu1".into()
    } else {
        short.to_lowercase()
    }
}

/// Das Debian-Paket ist installiert: /etc/omega und die Gruppe omega gibt es
fn package_installed() -> bool {
    Path::new(ETC).is_dir() && group_id("omega").is_some()
}

/// Token des Agenten aus /etc/omega/agent.env; Fehler, wenn es die Datei gibt, sie aber nicht
/// lesbar ist (ohne Root-Rechte)
fn agent_token(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(parse_agent_env(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| l!("{} lesen", "reading {}", path.display())),
    }
}

fn parse_agent_env(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("OMEGA_AGENT_TOKEN="))
        .map(|t| t.trim().trim_matches('"').to_string())
        .filter(|t| !t.is_empty())
}

/// Gesamtspeicher laut Agent und seine Karten: Nummer, Name, Speicher
type AgentMemory = (u64, Vec<(u32, String, u64)>);

/// Was auf diesem Rechner läuft
#[derive(Default, Debug)]
struct Found {
    ollama: Option<usize>,
    llamacpp: Option<usize>,
    /// Agent antwortet; mit Token auch sein Speicher
    agent: bool,
    agent_memory: Option<AgentMemory>,
}

async fn detect(http: &reqwest::Client, env: &Env, token: Option<&str>) -> Found {
    let get = |url: &str| http.get(url).timeout(Duration::from_secs(2)).send();
    let count = |v: Value, field: &str| v.get(field).and_then(Value::as_array).map_or(0, Vec::len);
    let mut found = Found::default();
    let agent = format!("{}/v1/memory", env.agent_url);
    if let Ok(r) = get(&format!("{}/api/tags", env.ollama_url)).await
        && let Ok(v) = r.json::<Value>().await
    {
        found.ollama = Some(count(v, "models"));
    }
    if let Ok(r) = get(&format!("{}/models", env.llamacpp_url)).await
        && let Ok(v) = r.json::<Value>().await
    {
        found.llamacpp = Some(count(v, "data"));
    }
    if let Ok(r) = get(&agent).await {
        found.agent = true;
        if let Some(token) = token
            && let Ok(r) = http
                .get(&agent)
                .bearer_auth(token)
                .timeout(Duration::from_secs(5))
                .send()
                .await
            && r.status().is_success()
            && let Ok(v) = r.json::<Value>().await
        {
            found.agent_memory = Some(memory_of(&v));
        }
        drop(r);
    }
    found
}

/// Gesamtspeicher und Karten aus /v1/memory des Agenten
fn memory_of(v: &Value) -> AgentMemory {
    let total = v["total_mb"].as_u64().unwrap_or(0);
    let gpus = v["gpus"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|g| {
                    Some((
                        u32::try_from(g["index"].as_u64()?).ok()?,
                        g["name"].as_str().unwrap_or("").to_string(),
                        g["total_mb"].as_u64().unwrap_or(0),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    (total, gpus)
}

// ---------- Plan ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Homelab,
    HttpsMail,
    Ldap,
    Team,
}

/// Wohin die Pfade in der Konfiguration zeigen
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Layout {
    /// /etc/omega und /var/lib/omega wie im Debian-Paket
    Package,
    /// Neben der Konfiguration, für den Betrieb aus einem Verzeichnis
    Local,
}

#[derive(Debug, Clone)]
struct Mail {
    server: String,
    encryption: String,
    port: Option<u16>,
    username: Option<String>,
    password: Option<String>,
    from: String,
}

#[derive(Debug, Clone)]
struct Ldap {
    server: String,
    encryption: String,
    port: Option<u16>,
    base_dn: String,
    user_filter: String,
    bind_dn: Option<String>,
    bind_password: Option<String>,
}

#[derive(Debug, Clone)]
struct Node {
    name: String,
    memory_total_mb: Option<u64>,
    reserve_mb: u64,
    agent: Option<(String, String)>,
    ollama: Option<String>,
    llamacpp: Option<String>,
}

#[derive(Debug, Clone)]
struct Plan {
    kind: Kind,
    layout: Layout,
    listen: String,
    public_url: String,
    first_admin: String,
    language: String,
    methods: Vec<&'static str>,
    registration: &'static str,
    verify_email: bool,
    min_password_length: u32,
    mail: Option<Mail>,
    ldap: Option<Ldap>,
    metrics_token: Option<String>,
    nodes: Vec<Node>,
}

/// Ein Wert als TOML-String
fn q(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

fn list(items: &[&str]) -> String {
    format!(
        "[{}]",
        items.iter().map(|i| q(i)).collect::<Vec<_>>().join(", ")
    )
}

impl Plan {
    fn https(&self) -> bool {
        self.public_url.starts_with("https://")
    }

    /// Pfad einer Datei: beim Paket unter /etc/omega bzw. /var/lib/omega, sonst relativ
    fn data(&self, name: &str) -> String {
        match self.layout {
            Layout::Package => format!("{VAR}/{name}"),
            Layout::Local => name.to_string(),
        }
    }

    fn secret_path(&self, name: &str) -> String {
        match self.layout {
            Layout::Package => format!("{ETC}/{name}"),
            Layout::Local => name.to_string(),
        }
    }

    /// Geheimnisse, die als eigene Datei neben die Konfiguration kommen: (Dateiname, Inhalt)
    fn secret_files(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if let Some(p) = self.mail.as_ref().and_then(|m| m.password.clone()) {
            out.push(("smtp-password", p));
        }
        if let Some(t) = &self.metrics_token {
            out.push(("metrics-token", t.clone()));
        }
        out
    }

    /// Die Konfiguration als Text. Mit `inline` stehen Geheimnisse direkt darin statt als Datei,
    /// damit sie sich prüfen lässt, bevor die Dateien an ihrem Platz liegen.
    fn render(&self, inline: bool) -> String {
        let mut s = String::new();
        let mut line = |l: &str| {
            s.push_str(l);
            s.push('\n');
        };
        if english() {
            line(
                "# Created by \"omega-proxy init\". All settings with explanations: config.example.toml",
            );
        } else {
            line(
                "# Erzeugt mit „omega-proxy init“. Alle Einstellungen mit Erklärung: config.example.de.toml",
            );
        }
        line(&l!(
            "# (im Debian-Paket unter /usr/share/doc/omega-proxy).",
            "# (in the Debian package under /usr/share/doc/omega-proxy)."
        ));
        line("");
        line(&format!("listen = {}", q(&self.listen)));
        line(&format!("database = {}", q(&self.data("omega.db"))));
        line(&format!("first_admin = {}", q(&self.first_admin)));
        line(&format!("language = {}", q(&self.language)));
        line("");
        line("[ui]");
        line(&format!("public_url = {}", q(&self.public_url)));
        line(&format!("secure_cookie = {}", self.https()));
        line("");
        line("[auth]");
        line(&format!("methods = {}", list(&self.methods)));
        line(&format!("registration = {}", q(self.registration)));
        if self.verify_email {
            line("verify_email = true");
        }
        line(&format!(
            "min_password_length = {}",
            self.min_password_length
        ));
        if let Some(l) = &self.ldap {
            line("");
            line("[ldap]");
            line(&format!("server = {}", q(&l.server)));
            if let Some(p) = l.port {
                line(&format!("port = {p}"));
            }
            line(&format!("encryption = {}", q(&l.encryption)));
            line(&format!("base_dn = {}", q(&l.base_dn)));
            line(&format!("user_filter = {}", q(&l.user_filter)));
            if let (Some(dn), Some(pw)) = (&l.bind_dn, &l.bind_password) {
                line(&format!("bind_dn = {}", q(dn)));
                line(&format!("bind_password = {}", q(pw)));
            }
        }
        if let Some(m) = &self.mail {
            line("");
            line("[mail]");
            line(&format!("smtp_server = {}", q(&m.server)));
            if let Some(p) = m.port {
                line(&format!("smtp_port = {p}"));
            }
            line(&format!("encryption = {}", q(&m.encryption)));
            if let (Some(user), Some(pw)) = (&m.username, &m.password) {
                line(&format!("username = {}", q(user)));
                if inline {
                    line(&format!("password = {}", q(pw)));
                } else {
                    line(&format!(
                        "password_file = {}",
                        q(&self.secret_path("smtp-password"))
                    ));
                }
            }
            line(&format!("from = {}", q(&m.from)));
            line(&format!("templates = {}", q(&self.data("mail"))));
        }
        if let Some(t) = &self.metrics_token {
            line("");
            line("[metrics]");
            if inline {
                line(&format!("token = {}", q(t)));
            } else {
                line(&format!(
                    "token_file = {}",
                    q(&self.secret_path("metrics-token"))
                ));
            }
        }
        line("");
        line("[recording]");
        line(&format!("key_file = {}", q(&self.data("recording.key"))));
        for n in &self.nodes {
            line("");
            line("[[nodes]]");
            line(&format!("name = {}", q(&n.name)));
            if let Some(mb) = n.memory_total_mb {
                line(&format!("memory_total_mb = {mb}"));
            }
            line(&format!("memory_reserve_mb = {}", n.reserve_mb));
            if let Some((url, token)) = &n.agent {
                line(&format!(
                    "agent = {{ url = {}, token = {} }}",
                    q(url),
                    q(token)
                ));
            }
            if let Some(url) = &n.ollama {
                line(&format!("ollama = {{ url = {} }}", q(url)));
            }
            if let Some(url) = &n.llamacpp {
                line(&format!("llamacpp = {{ url = {} }}", q(url)));
            }
        }
        s
    }
}

/// `[memory] gpus` in agent.toml setzen; ein vorhandener Abschnitt [memory] bleibt, wie er ist
fn agent_toml_with_gpus(text: &str, gpus: &[u32]) -> Option<String> {
    if text.lines().any(|l| l.trim() == "[memory]") {
        return None;
    }
    let list: Vec<String> = gpus.iter().map(u32::to_string).collect();
    let mut out = text.trim_end().to_string();
    out.push_str(&format!(
        "\n\n{}\n[memory]\ngpus = [{}]\n",
        l!(
            "# Von „omega-proxy init“: nur diese Karten zählen",
            "# From \"omega-proxy init\": only these cards count"
        ),
        list.join(", ")
    ));
    Some(out)
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

// ---------- Ablauf ----------

pub async fn run(args: InitArgs) -> Result<()> {
    // Die Einrichtung spricht die Sprache des Systems; sie ist auch der Vorschlag für language
    crate::i18n::set_install(crate::i18n::system_language());
    let mut ask = Ask::new(&args)?;
    setup(&args, &mut ask, &Env::system()).await
}

/// Der Ablauf nach dem Einlesen der Schalter: Fragen, Prüfung, Schreiben
async fn setup(args: &InitArgs, ask: &mut Ask, env: &Env) -> Result<()> {
    let (root, package) = (env.root, env.package);
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    println!(
        "{}\n",
        l!("Omega AI Proxy – Einrichtung", "Omega AI Proxy – setup")
    );

    // Wohin geschrieben wird und wie die Pfade lauten
    let (out_dir, layout) = match (&args.output, root, package) {
        (Some(dir), _, _) => (dir.clone(), choose_layout(ask, package)?),
        (None, true, true) => (PathBuf::from(ETC), Layout::Package),
        (None, true, false) => {
            println!(
                "{}\n",
                l!(
                    "Das Debian-Paket ist nicht installiert (es fehlen {ETC} oder die Gruppe omega). \
                     Die Dateien kommen deshalb ins aktuelle Verzeichnis.",
                    "The Debian package is not installed ({ETC} or the group omega is missing). \
                     The files therefore go into the current directory."
                )
            );
            (std::env::current_dir()?, choose_layout(ask, false)?)
        }
        (None, false, _) => {
            println!(
                "{}",
                l!(
                    "Hinweis: omega-proxy init läuft ohne Root-Rechte. Mit „sudo omega-proxy init“ \
                     schreibt es die Konfiguration gleich nach {ETC}. Ohne landen die Dateien in \
                     diesem Verzeichnis, und am Ende stehen die Befehle, um sie an die richtige \
                     Stelle zu bringen.",
                    "Note: omega-proxy init is running without root privileges. With \"sudo omega-proxy \
                     init\" it writes the configuration directly to {ETC}. Without, the files end up \
                     in this directory, and at the end you get the commands to move them to the \
                     right place."
                )
            );
            if !ask.yes_no(
                "fortfahren",
                &l!("Trotzdem fortfahren?", "Continue anyway?"),
                true,
            )? {
                return Ok(());
            }
            println!();
            (std::env::current_dir()?, choose_layout(ask, package)?)
        }
    };
    let write_in_place = out_dir == Path::new(ETC);

    // Was läuft hier schon?
    let agent_env = &env.agent_env;
    let token = match agent_token(Path::new(&agent_env)) {
        Ok(t) => t,
        Err(_) => {
            println!(
                "{}",
                l!(
                    "{agent_env} ist ohne Root-Rechte nicht lesbar; das Token des Agenten kommt \
                     nachher als Platzhalter in die Konfiguration.",
                    "{agent_env} is not readable without root privileges; the agent's token goes \
                     into the configuration as a placeholder."
                )
            );
            Some(TOKEN_PLACEHOLDER.to_string())
        }
    };
    let found = detect(
        &http,
        env,
        token.as_deref().filter(|t| *t != TOKEN_PLACEHOLDER),
    )
    .await;
    print_found(&found, env, token.as_deref());

    let kind = match ask
        .choice(
            "einsatz",
            &l!(
                "Wofür richtest du den Proxy ein?",
                "What are you setting up the proxy for?"
            ),
            &[
                (
                    "heimnetz",
                    l!(
                        "Heimnetz, Anmeldung mit Passwort, ohne HTTPS",
                        "home network, sign-in with password, without HTTPS"
                    ),
                ),
                (
                    "https",
                    l!(
                        "Mit HTTPS und Mailversand, jeder registriert sich selbst",
                        "with HTTPS and mail, everyone registers themselves"
                    ),
                ),
                (
                    "ldap",
                    l!(
                        "Organisation mit Verzeichnis (LDAP)",
                        "organisation with a directory (LDAP)"
                    ),
                ),
                (
                    "team",
                    l!(
                        "Team, Konten legen nur Administratoren an",
                        "team, only administrators create accounts"
                    ),
                ),
            ],
            "heimnetz",
        )?
        .as_str()
    {
        "https" => Kind::HttpsMail,
        "ldap" => Kind::Ldap,
        "team" => Kind::Team,
        _ => Kind::Homelab,
    };

    let host = &env.host;
    let default_url = match kind {
        Kind::Homelab => format!("http://{host}:8000"),
        _ => String::new(),
    };
    let public_url = ask.text(
        "public_url",
        &l!(
            "Adresse der Oberfläche im Browser",
            "address of the interface in the browser"
        ),
        (!default_url.is_empty()).then_some(default_url.as_str()),
        check_url,
    )?;
    let https = public_url.starts_with("https://");
    let localhost = reqwest::Url::parse(&public_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h == "localhost"))
        .unwrap_or(false);
    if !https && !localhost {
        println!(
            "  {}",
            l!(
                "Ohne HTTPS bieten Browser keine Passkeys an; die Anmeldung läuft über Passwort und Authenticator-App.",
                "Without HTTPS browsers offer no passkeys; sign-in works with password and authenticator app."
            )
        );
    }
    let listen_default = if https {
        "127.0.0.1:8000"
    } else {
        "0.0.0.0:8000"
    };
    let listen = ask.text(
        "listen",
        &l!(
            "Adresse, auf der der Proxy lauscht",
            "address the proxy listens on"
        ),
        Some(listen_default),
        non_empty,
    )?;

    let user_default = &env.user;
    let first_admin = ask.text(
        "first_admin",
        &l!(
            "Benutzername des ersten Administrators",
            "user name of the first administrator"
        ),
        Some(user_default),
        |v| {
            let v = v.trim().to_lowercase();
            if kind == Kind::Ldap {
                non_empty(&v)
            } else if crate::accounts::valid_local_username(&v) {
                Ok(v)
            } else {
                Err(l!(
                    "Kleinbuchstaben, Ziffern, Punkt, Binde- und Unterstrich",
                    "lower-case letters, digits, dot, hyphen and underscore"
                ))
            }
        },
    )?;
    let lang_default = env.language;
    let language = ask.text(
        "language",
        &l!(
            "Sprache von Oberfläche, Log und Audit-Log (de, en)",
            "language of interface, log and audit log (de, en)"
        ),
        Some(lang_default),
        |v| match v {
            "de" | "en" => Ok(v.to_string()),
            _ => Err(l!("de oder en", "de or en")),
        },
    )?;

    let passkey = https || localhost;
    let with = |m: &[&'static str]| -> Vec<&'static str> {
        m.iter()
            .copied()
            .filter(|x| passkey || *x != "passkey")
            .collect()
    };
    let (mut methods, registration, verify_email, min_password_length) = match kind {
        Kind::Homelab => (with(&["password", "passkey", "totp"]), "local", false, 10),
        Kind::HttpsMail => (with(&["passkey", "totp", "magic_link"]), "local", true, 10),
        Kind::Ldap => (with(&["passkey", "totp", "magic_link"]), "ldap", false, 10),
        Kind::Team => (with(&["passkey", "totp"]), "none", false, 12),
    };

    let ldap = if kind == Kind::Ldap {
        Some(ask_ldap(ask, &first_admin).await?)
    } else {
        None
    };
    let mail = match kind {
        Kind::HttpsMail => Some(ask_mail(ask, &first_admin).await?),
        Kind::Ldap
            if ask.yes_no(
                "mail",
                &l!(
                    "Mailversand einrichten (Link per Mail, Hinweise)?",
                    "Set up mail (sign-in link, notices)?"
                ),
                true,
            )? =>
        {
            Some(ask_mail(ask, &first_admin).await?)
        }
        _ => None,
    };
    if mail.is_none() {
        methods.retain(|m| *m != "magic_link");
    }

    let metrics_token = ask
        .yes_no(
            "metrics",
            &l!(
                "Metriken für Prometheus unter /metrics einschalten?",
                "Turn on Prometheus metrics under /metrics?"
            ),
            false,
        )?
        .then(random_token);

    println!();
    let (local, agent_gpus) = ask_local_node(ask, env, &found, token.as_deref()).await?;
    if local.ollama.is_none() && local.llamacpp.is_none() && local.agent.is_none() {
        println!(
            "  {}",
            l!(
                "Auf diesem Rechner läuft dann keine Engine; er bekommt keine Anfragen.",
                "No engine runs on this machine then; it gets no requests."
            )
        );
    }
    let mut nodes = vec![local];
    while ask.yes_no(
        "weitere_rechner",
        &l!(
            "Weitere Rechner mit eigenem Agenten hinzufügen?",
            "Add more machines with their own agent?"
        ),
        false,
    )? {
        nodes.push(ask_remote_node(ask, &http, nodes.len() + 1).await?);
        if !ask.interactive {
            break;
        }
    }

    if nodes
        .iter()
        .all(|n| n.ollama.is_none() && n.llamacpp.is_none() && n.agent.is_none())
    {
        bail!(l!(
            "kein Rechner mit Engine (Ollama, llama-server) oder Agent; der Proxy hätte nichts zu tun",
            "no machine with an engine (Ollama, llama-server) or agent; the proxy would have nothing to do"
        ));
    }
    let plan = Plan {
        kind,
        layout,
        listen,
        public_url,
        first_admin,
        language,
        methods,
        registration,
        verify_email,
        min_password_length,
        mail,
        ldap,
        metrics_token,
        nodes,
    };

    // Prüfen wie beim Start, bevor irgendetwas geschrieben wird
    let parsed = Config::parse(&plan.render(true)).with_context(|| {
        l!(
            "die erzeugte Konfiguration ist ungültig",
            "the generated configuration is invalid"
        )
    })?;
    crate::auth::Auth::new(
        &parsed.ui,
        parsed.auth.allows(crate::config::Method::Passkey),
    )
    .with_context(|| {
        l!(
            "die erzeugte Konfiguration ist ungültig",
            "the generated configuration is invalid"
        )
    })?;

    print_summary(&plan, &out_dir, write_in_place, agent_gpus.as_deref());
    if !ask.yes_no(
        "schreiben",
        &l!("Konfiguration schreiben?", "Write the configuration?"),
        true,
    )? {
        println!("{}", l!("Nichts geschrieben.", "Nothing written."));
        return Ok(());
    }
    let unused = ask.unused();
    if !unused.is_empty() {
        println!(
            "{}",
            l!(
                "Hinweis: --set {} wurde nicht gebraucht (Tippfehler?)",
                "Note: --set {} was not needed (typo?)",
                unused.join(", ")
            )
        );
    }
    write_files(
        &plan,
        &out_dir,
        write_in_place,
        agent_gpus.as_deref(),
        &env.agent_toml,
        ask,
    )?;
    print_next_steps(&plan, &out_dir, write_in_place, agent_gpus.is_some());
    Ok(())
}

fn choose_layout(ask: &mut Ask, package: bool) -> Result<Layout> {
    let picked = ask.choice(
        "pfade",
        &l!(
            "Für welchen Betrieb sind die Pfade in der Konfiguration?",
            "What should the paths in the configuration be for?"
        ),
        &[
            (
                "paket",
                l!(
                    "Debian-Paket (/etc/omega, /var/lib/omega)",
                    "Debian package (/etc/omega, /var/lib/omega)"
                ),
            ),
            (
                "lokal",
                l!(
                    "Betrieb aus diesem Verzeichnis",
                    "running from this directory"
                ),
            ),
        ],
        if package { "paket" } else { "lokal" },
    )?;
    Ok(if picked == "paket" {
        Layout::Package
    } else {
        Layout::Local
    })
}

fn print_found(found: &Found, env: &Env, token: Option<&str>) {
    let (ollama, llamacpp, agent) = (
        bare(&env.ollama_url),
        bare(&env.llamacpp_url),
        bare(&env.agent_url),
    );
    let mut lines = Vec::new();
    if let Some(n) = found.ollama {
        lines.push(l!(
            "Ollama auf {ollama} ({n} Modelle)",
            "Ollama on {ollama} ({n} models)"
        ));
    }
    if let Some(n) = found.llamacpp {
        lines.push(l!(
            "llama-server auf {llamacpp} ({n} Modelle)",
            "llama-server on {llamacpp} ({n} models)"
        ));
    }
    match (&found.agent_memory, found.agent) {
        (Some((total, gpus)), _) => {
            let cards = if gpus.is_empty() {
                format!("{total} MB")
            } else {
                gpus.iter()
                    .map(|(i, n, mb)| l!("Karte {i}: {n}, {mb} MB", "card {i}: {n}, {mb} MB"))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            lines.push(l!(
                "omega-agent auf {agent} ({cards})",
                "omega-agent on {agent} ({cards})"
            ));
        }
        (None, true) => lines.push(if token == Some(TOKEN_PLACEHOLDER) {
            l!(
                "omega-agent auf {agent} (Token nicht lesbar)",
                "omega-agent on {agent} (token not readable)"
            )
        } else {
            l!(
                "omega-agent auf {agent} (Speicher nicht abrufbar)",
                "omega-agent on {agent} (memory not available)"
            )
        }),
        _ => {}
    }
    if lines.is_empty() {
        println!(
            "{}\n",
            l!(
                "Auf diesem Rechner läuft noch keine Engine (Ollama, llama-server) und kein Agent.",
                "No engine (Ollama, llama-server) and no agent is running on this machine yet."
            )
        );
    } else {
        let label = l!("Gefunden:", "Found:");
        let indent = " ".repeat(label.chars().count() + 1);
        println!("{label} {}\n", lines.join(&format!("\n{indent}")));
    }
}

async fn ask_mail(ask: &mut Ask, first_admin: &str) -> Result<Mail> {
    println!("\n{}", l!("Mailversand", "Mail"));
    let server = ask.text(
        "smtp_server",
        &l!("SMTP-Server", "SMTP server"),
        None,
        non_empty,
    )?;
    let encryption = ask.choice(
        "smtp_verschluesselung",
        &l!("Verschlüsselung", "Encryption"),
        &[
            (
                "starttls",
                l!(
                    "STARTTLS, Pflicht (meist Port 587)",
                    "STARTTLS, required (usually port 587)"
                ),
            ),
            (
                "tls",
                l!(
                    "TLS von Anfang an (meist Port 465)",
                    "TLS from the start (usually port 465)"
                ),
            ),
            (
                "opportunistic",
                l!(
                    "STARTTLS, wenn angeboten (Relay im eigenen Netz)",
                    "STARTTLS if offered (relay on your own network)"
                ),
            ),
            (
                "none",
                l!(
                    "keine (nur für Relays, die nichts anderes können)",
                    "none (only for relays that cannot do anything else)"
                ),
            ),
        ],
        "starttls",
    )?;
    let port = ask
        .text(
            "smtp_port",
            &l!(
                "Port (leer: Standard der Verschlüsselung)",
                "port (empty: default of the encryption)"
            ),
            Some(""),
            check_port,
        )?
        .parse::<u16>()
        .ok();
    let secured = matches!(encryption.as_str(), "starttls" | "tls");
    let username = if secured {
        Some(ask.text(
            "smtp_benutzer",
            &l!(
                "Benutzername am SMTP-Server (leer: ohne Anmeldung)",
                "user name at the SMTP server (empty: no authentication)"
            ),
            Some(""),
            |v| Ok(v.to_string()),
        )?)
        .filter(|u| !u.is_empty())
    } else {
        None
    };
    let password = match &username {
        Some(_) => Some(ask.secret(
            "smtp_passwort",
            &l!("Passwort am SMTP-Server", "password at the SMTP server"),
            false,
        )?),
        None => None,
    };
    let from_default = match &username {
        Some(u) if u.contains('@') => format!("Omega AI Proxy <{u}>"),
        _ => String::new(),
    };
    let from = ask.text(
        "absender",
        &l!(
            "Absender, etwa Omega AI Proxy <ai@example.org>",
            "sender, such as Omega AI Proxy <ai@example.org>"
        ),
        (!from_default.is_empty()).then_some(from_default.as_str()),
        |v| {
            if v.contains('@') {
                Ok(v.to_string())
            } else {
                Err(l!(
                    "eine Adresse, etwa Omega AI Proxy <ai@example.org>",
                    "an address, such as Omega AI Proxy <ai@example.org>"
                ))
            }
        },
    )?;
    let mail = Mail {
        server,
        encryption,
        port,
        username,
        password,
        from,
    };
    if ask.interactive
        && ask.yes_no(
            "testmail",
            &l!("Testmail senden?", "Send a test mail?"),
            true,
        )?
    {
        let to_default = mail
            .username
            .clone()
            .filter(|u| u.contains('@'))
            .unwrap_or_default();
        let to = ask.text(
            "testmail_an",
            &l!("an", "to"),
            (!to_default.is_empty()).then_some(to_default.as_str()),
            non_empty,
        )?;
        match send_test_mail(&mail, &to).await {
            Ok(()) => println!("  ✓ {}", l!("Testmail verschickt", "test mail sent")),
            Err(e) => println!(
                "  ✗ {}",
                l!(
                    "Testmail nicht verschickt: {e:#}\n    (Die Angaben bleiben; später prüfen mit „omega-proxy mail test ADRESSE“.)",
                    "test mail not sent: {e:#}\n    (The settings stay; check later with \"omega-proxy mail test ADDRESS\".)"
                )
            ),
        }
    }
    let _ = first_admin;
    Ok(mail)
}

async fn send_test_mail(mail: &Mail, to: &str) -> Result<()> {
    let mut text = format!(
        "smtp_server = {}\nencryption = {}\nfrom = {}\n",
        q(&mail.server),
        q(&mail.encryption),
        q(&mail.from)
    );
    if let Some(p) = mail.port {
        text.push_str(&format!("smtp_port = {p}\n"));
    }
    if let (Some(u), Some(p)) = (&mail.username, &mail.password) {
        text.push_str(&format!("username = {}\npassword = {}\n", q(u), q(p)));
    }
    let cfg: crate::config::MailConfig = toml::from_str(&text)?;
    crate::mail::Sender::new(&cfg)?
        .send(
            to,
            &l!(
                "Testmail vom Omega AI Proxy",
                "Test mail from the Omega AI Proxy"
            ),
            &l!(
                "Diese Mail hat „omega-proxy init“ beim Einrichten verschickt.\n",
                "This mail was sent by \"omega-proxy init\" during setup.\n"
            ),
        )
        .await
}

async fn ask_ldap(ask: &mut Ask, first_admin: &str) -> Result<Ldap> {
    println!("\n{}", l!("Verzeichnis (LDAP)", "Directory (LDAP)"));
    let server = ask.text(
        "ldap_server",
        &l!(
            "Server, etwa ldap.example.org",
            "server, such as ldap.example.org"
        ),
        None,
        non_empty,
    )?;
    let encryption = ask.choice(
        "ldap_verschluesselung",
        &l!("Verschlüsselung", "Encryption"),
        &[
            (
                "ldaps",
                l!(
                    "LDAPS, TLS von Anfang an (Port 636)",
                    "LDAPS, TLS from the start (port 636)"
                ),
            ),
            ("starttls", l!("StartTLS (Port 389)", "StartTLS (port 389)")),
            (
                "none",
                l!(
                    "keine: Passwörter im Klartext",
                    "none: passwords in plain text"
                ),
            ),
        ],
        "ldaps",
    )?;
    let port = ask
        .text(
            "ldap_port",
            &l!(
                "Port (leer: Standard der Verschlüsselung)",
                "port (empty: default of the encryption)"
            ),
            Some(""),
            check_port,
        )?
        .parse::<u16>()
        .ok();
    let base_dn = ask.text(
        "base_dn",
        &l!(
            "Basis-DN, etwa ou=people,dc=example,dc=org",
            "base DN, such as ou=people,dc=example,dc=org"
        ),
        None,
        non_empty,
    )?;
    let user_filter = ask.text(
        "user_filter",
        &l!(
            "Suchfilter für Benutzer ({{username}} wird ersetzt; Active Directory: (sAMAccountName={{username}}))",
            "search filter for users ({{username}} is replaced; Active Directory: (sAMAccountName={{username}}))"
        ),
        Some("(uid={username})"),
        |v| {
            if v.contains("{username}") {
                Ok(v.to_string())
            } else {
                Err(l!(
                    "muss {{username}} enthalten",
                    "must contain {{username}}"
                ))
            }
        },
    )?;
    let bind_dn = Some(ask.text(
        "bind_dn",
        &l!(
            "Dienstkonto für die Suche (leer: anonym)",
            "service account for searching (empty: anonymous)"
        ),
        Some(""),
        |v| Ok(v.to_string()),
    )?)
    .filter(|d| !d.is_empty());
    let bind_password = match &bind_dn {
        Some(_) => Some(ask.secret(
            "bind_passwort",
            &l!(
                "Passwort des Dienstkontos",
                "password of the service account"
            ),
            false,
        )?),
        None => None,
    };
    let ldap = Ldap {
        server,
        encryption,
        port,
        base_dn,
        user_filter,
        bind_dn,
        bind_password,
    };
    if ask.interactive
        && ask.yes_no(
            "ldap_test",
            &l!(
                "Verbindung testen und {first_admin} suchen?",
                "Test the connection and search for {first_admin}?"
            ),
            true,
        )?
    {
        match find_in_directory(&ldap, first_admin).await {
            Ok(true) => println!(
                "  ✓ {}",
                l!(
                    "{first_admin} im Verzeichnis gefunden",
                    "{first_admin} found in the directory"
                )
            ),
            Ok(false) => println!(
                "  ✗ {}",
                l!(
                    "Verbindung steht, aber {first_admin} wurde nicht gefunden (Basis-DN und Filter prüfen)",
                    "connected, but {first_admin} was not found (check base DN and filter)"
                )
            ),
            Err(e) => println!(
                "  ✗ {}",
                l!(
                    "Verzeichnis nicht erreichbar: {e:#}",
                    "directory not reachable: {e:#}"
                )
            ),
        }
    }
    Ok(ldap)
}

async fn find_in_directory(ldap: &Ldap, username: &str) -> Result<bool> {
    let mut text = format!(
        "server = {}\nencryption = {}\nbase_dn = {}\nuser_filter = {}\n",
        q(&ldap.server),
        q(&ldap.encryption),
        q(&ldap.base_dn),
        q(&ldap.user_filter)
    );
    if let Some(p) = ldap.port {
        text.push_str(&format!("port = {p}\n"));
    }
    if let (Some(dn), Some(pw)) = (&ldap.bind_dn, &ldap.bind_password) {
        text.push_str(&format!("bind_dn = {}\nbind_password = {}\n", q(dn), q(pw)));
    }
    let cfg: crate::config::LdapConfig = toml::from_str(&text)?;
    Ok(crate::ldap::Directory::new(cfg)
        .find(username)
        .await?
        .is_some())
}

/// Dieser Rechner: Name, Engines, Agent und, bei mehreren Karten, welche zählen
async fn ask_local_node(
    ask: &mut Ask,
    env: &Env,
    found: &Found,
    token: Option<&str>,
) -> Result<(Node, Option<Vec<u32>>)> {
    println!("{}", l!("Dieser Rechner", "This machine"));
    let name = ask.text(
        "rechner",
        &l!("Name des Rechners", "name of the machine"),
        Some(&env.host),
        check_node_name,
    )?;
    let ollama = engine(ask, "ollama", "Ollama", found.ollama, &env.ollama_url)?;
    let llamacpp = engine(
        ask,
        "llamacpp",
        "llama-server",
        found.llamacpp,
        &env.llamacpp_url,
    )?;
    let agent_url = &env.agent_url;
    let agent_env = &env.agent_env;
    let use_agent = match (found.agent, token) {
        (true, Some(_)) => ask.yes_no(
            "agent",
            &l!(
                "Den Agenten auf {} nutzen (Speicher, vLLM)?",
                "Use the agent on {} (memory, vLLM)?",
                bare(agent_url)
            ),
            true,
        )?,
        (true, None) => {
            println!(
                "  {}",
                l!(
                    "Ein Agent läuft, aber {agent_env} fehlt; ohne Token geht es nicht.",
                    "An agent is running, but {agent_env} is missing; it does not work without a token."
                )
            );
            false
        }
        (false, _) => false,
    };
    let agent = use_agent.then(|| {
        (
            agent_url.clone(),
            token.unwrap_or(TOKEN_PLACEHOLDER).to_string(),
        )
    });
    let memory_total_mb = if agent.is_some() {
        None
    } else {
        Some(
            ask.text(
                "speicher_mb",
                &l!(
                    "Speicher für Modelle in MB (ohne Agent muss er hier stehen, etwa 24576 für 24 GB)",
                    "memory for models in MB (without an agent it must be given here, such as 24576 for 24 GB)"
                ),
                None,
                check_number,
            )?
            .parse()?,
        )
    };
    let reserve_mb = ask
        .text(
            "reserve_mb",
            &l!(
                "Davon frei halten in MB (Betriebssystem, Desktop)",
                "keep free of it in MB (operating system, desktop)"
            ),
            Some("2000"),
            check_number,
        )?
        .parse()?;
    let mut gpus = None;
    if let Some((_, cards)) = &found.agent_memory
        && agent.is_some()
        && cards.len() > 1
    {
        let all: Vec<String> = cards.iter().map(|(i, _, _)| i.to_string()).collect();
        let answer = ask.text(
            "karten",
            &l!(
                "Welche Karten zählen? (Nummern, durch Komma getrennt; vorhanden: {})",
                "Which cards count? (numbers, separated by commas; present: {})",
                all.join(", ")
            ),
            Some(&all.join(",")),
            |v| {
                let picked: Result<Vec<u32>, _> =
                    v.split(',').map(|s| s.trim().parse::<u32>()).collect();
                match picked {
                    Ok(p) if !p.is_empty() && p.iter().all(|i| all.contains(&i.to_string())) => {
                        Ok(p.iter().map(u32::to_string).collect::<Vec<_>>().join(","))
                    }
                    _ => Err(l!("Nummern aus {}", "numbers from {}", all.join(", "))),
                }
            },
        )?;
        let picked: Vec<u32> = answer.split(',').filter_map(|s| s.parse().ok()).collect();
        if picked.len() < cards.len() {
            gpus = Some(picked);
        }
    }
    Ok((
        Node {
            name,
            memory_total_mb,
            reserve_mb,
            agent,
            ollama,
            llamacpp,
        },
        gpus,
    ))
}

/// Eine Engine aufnehmen: gefunden mit Rückfrage, sonst nur auf Wunsch
fn engine(
    ask: &mut Ask,
    key: &str,
    name: &str,
    found: Option<usize>,
    url: &str,
) -> Result<Option<String>> {
    let wanted = match found {
        Some(_) => ask.yes_no(
            key,
            &l!("{name} auf {url} aufnehmen?", "Include {name} on {url}?"),
            true,
        )?,
        None => ask.yes_no(
            key,
            &l!(
                "{name} aufnehmen (läuft gerade nicht auf {url})?",
                "Include {name} (not running on {url} right now)?"
            ),
            false,
        )?,
    };
    if !wanted {
        return Ok(None);
    }
    Ok(Some(ask.text(
        &format!("{key}_url"),
        &l!("Adresse von {name}", "address of {name}"),
        Some(url),
        check_url,
    )?))
}

async fn ask_remote_node(ask: &mut Ask, http: &reqwest::Client, n: usize) -> Result<Node> {
    let name = ask.text(
        "rechner",
        &l!("Name des Rechners", "name of the machine"),
        Some(&format!("gpu{n}")),
        check_node_name,
    )?;
    let agent_url = ask.text(
        "agent_url",
        &l!(
            "Adresse des Agenten, etwa http://gpu2.lan:9100",
            "address of the agent, such as http://gpu2.lan:9100"
        ),
        None,
        check_url,
    )?;
    let token = ask.secret(
        "agent_token",
        &l!(
            "Token des Agenten (OMEGA_AGENT_TOKEN in /etc/omega/agent.env dort)",
            "token of the agent (OMEGA_AGENT_TOKEN in /etc/omega/agent.env there)"
        ),
        false,
    )?;
    match http
        .get(format!("{agent_url}/v1/memory"))
        .bearer_auth(&token)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => {
            let (total, gpus) = memory_of(&r.json().await.unwrap_or_default());
            println!(
                "  ✓ {}",
                l!(
                    "Agent antwortet: {total} MB, {} Karten",
                    "agent answers: {total} MB, {} cards",
                    gpus.len()
                )
            );
        }
        Ok(r) => println!(
            "  ✗ {}",
            l!(
                "Agent antwortet mit {} (Token?)",
                "agent answers with {} (token?)",
                r.status()
            )
        ),
        Err(e) => println!(
            "  ✗ {}",
            l!("Agent nicht erreichbar: {e}", "agent not reachable: {e}")
        ),
    }
    let host = reqwest::Url::parse(&agent_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    let ollama = ask
        .yes_no(
            "ollama",
            &l!(
                "Ollama auf diesem Rechner aufnehmen?",
                "Include Ollama on this machine?"
            ),
            true,
        )?
        .then(|| format!("http://{host}:11434"));
    let ollama = match ollama {
        Some(u) => Some(ask.text(
            "ollama_url",
            &l!("Adresse von Ollama", "address of Ollama"),
            Some(&u),
            check_url,
        )?),
        None => None,
    };
    Ok(Node {
        name,
        memory_total_mb: None,
        reserve_mb: 2000,
        agent: Some((agent_url, token)),
        ollama,
        llamacpp: None,
    })
}

fn print_summary(plan: &Plan, out_dir: &Path, in_place: bool, gpus: Option<&[u32]>) {
    let kind = match plan.kind {
        Kind::Homelab => l!("Heimnetz", "home network"),
        Kind::HttpsMail => l!("HTTPS mit Mail", "HTTPS with mail"),
        Kind::Ldap => l!("Verzeichnis (LDAP)", "directory (LDAP)"),
        Kind::Team => "Team".to_string(),
    };
    // Zeile der Zusammenfassung: Bezeichnung auf eine Breite gebracht
    let row = |label: String, value: String| println!("  {:<16}{value}", format!("{label}:"));
    println!("\n{}", l!("Zusammenfassung", "Summary"));
    row(l!("Einsatz", "Deployment"), kind);
    row(
        l!("Adresse", "Address"),
        l!(
            "{} (lauscht auf {})",
            "{} (listening on {})",
            plan.public_url,
            plan.listen
        ),
    );
    row("Administrator".into(), plan.first_admin.clone());
    row(
        l!("Anmeldung", "Sign-in"),
        l!(
            "{} · Registrierung: {}",
            "{} · registration: {}",
            plan.methods.join(", "),
            plan.registration
        ),
    );
    row(l!("Sprache", "Language"), plan.language.clone());
    if let Some(m) = &plan.mail {
        row("Mail".into(), format!("{} ({})", m.server, m.encryption));
    }
    if let Some(d) = &plan.ldap {
        row(
            l!("Verzeichnis", "Directory"),
            format!("{} ({})", d.server, d.encryption),
        );
    }
    row(
        l!("Metriken", "Metrics"),
        if plan.metrics_token.is_some() {
            l!("ja", "yes")
        } else {
            l!("nein", "no")
        },
    );
    for n in &plan.nodes {
        let engines: Vec<&str> = [
            n.ollama.as_ref().map(|_| "Ollama"),
            n.llamacpp.as_ref().map(|_| "llama-server"),
            n.agent.as_ref().map(|_| "Agent"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let engines = if engines.is_empty() {
            l!("keine Engine", "no engine")
        } else {
            engines.join(", ")
        };
        row(l!("Rechner", "Machine"), format!("{} ({engines})", n.name));
    }
    if let Some(g) = gpus {
        row(
            l!("Karten", "Cards"),
            l!("nur {:?} (in agent.toml)", "only {:?} (in agent.toml)", g),
        );
    }
    row(
        l!("Dateien nach", "Files to"),
        format!(
            "{}{}",
            out_dir.display(),
            if in_place {
                String::new()
            } else {
                l!(" (danach verschieben)", " (move them afterwards)")
            }
        ),
    );
    println!();
}

/// Schreibt eine Datei; an Ort und Stelle mit Besitzer root:omega, sonst nur für den eigenen
/// Benutzer lesbar. Vorhandene an Ort und Stelle werden gesichert, im Arbeitsverzeichnis nur
/// nach Rückfrage ersetzt.
fn write_file(path: &Path, text: &str, in_place: bool, mode: u32, ask: &mut Ask) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() {
        if in_place {
            let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
            let backup = PathBuf::from(format!("{}.bak-{stamp}", path.display()));
            std::fs::copy(path, &backup)
                .with_context(|| l!("{} sichern", "backing up {}", path.display()))?;
            println!(
                "  {}",
                l!("gesichert: {}", "backed up: {}", backup.display())
            );
        } else if !ask.yes_no_each(
            "ersetzen",
            &l!(
                "{} gibt es schon. Ersetzen?",
                "{} already exists. Replace it?",
                path.display()
            ),
            false,
        )? {
            bail!(l!(
                "{} nicht ersetzt; abgebrochen",
                "{} not replaced; aborted",
                path.display()
            ));
        }
    }
    let tmp = path.with_extension("init-tmp");
    // Gleich nur für den Besitzer anlegen, nicht erst nach dem Schreiben: dazwischen läsen
    // sonst lokale Benutzer Token und Passwörter. create_new folgt keinem untergeschobenen
    // Symlink; eine Leiche aus einem abgebrochenen Lauf geht vorher weg.
    let _ = std::fs::remove_file(&tmp);
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| l!("{} anlegen", "creating {}", tmp.display()))?;
        file.write_all(text.as_bytes())
            .with_context(|| l!("{} schreiben", "writing {}", tmp.display()))?;
    }
    if in_place && mode == 0o640 {
        let gid = group_id("omega")
            .with_context(|| l!("Gruppe omega fehlt", "group omega is missing"))?;
        let c = CString::new(tmp.as_os_str().as_encoded_bytes())?;
        // SAFETY: Pfad ist nullterminiert; 0 ist root
        if unsafe { libc::chown(c.as_ptr(), 0, gid) } != 0 {
            bail!(l!(
                "{}: Besitzer nicht setzbar",
                "{}: cannot set the owner",
                tmp.display()
            ));
        }
    }
    // Erst nach dem Besitzer die endgültigen Rechte, sonst läse kurz die Gruppe von root mit
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, path)
        .with_context(|| l!("{} schreiben", "writing {}", path.display()))?;
    println!("  ✓ {}", path.display());
    Ok(())
}

fn write_files(
    plan: &Plan,
    out_dir: &Path,
    in_place: bool,
    gpus: Option<&[u32]>,
    agent_toml: &str,
    ask: &mut Ask,
) -> Result<()> {
    std::fs::create_dir_all(out_dir)?;
    // Geheimnisse: an Ort und Stelle root:omega 0640, sonst nur für den eigenen Benutzer
    let secret_mode = if in_place { 0o640 } else { 0o600 };
    write_file(
        &out_dir.join("config.toml"),
        &plan.render(false),
        in_place,
        secret_mode,
        ask,
    )?;
    for (name, content) in plan.secret_files() {
        write_file(
            &out_dir.join(name),
            &format!("{content}\n"),
            in_place,
            secret_mode,
            ask,
        )?;
    }
    if let Some(gpus) = gpus {
        match std::fs::read_to_string(agent_toml) {
            Ok(text) => match agent_toml_with_gpus(&text, gpus) {
                Some(new) => write_file(&out_dir.join("agent.toml"), &new, in_place, 0o644, ask)?,
                None => println!(
                    "  {}",
                    l!(
                        "{agent_toml} hat schon einen Abschnitt [memory]; dort gpus = {gpus:?} selbst setzen",
                        "{agent_toml} already has a section [memory]; set gpus = {gpus:?} there yourself"
                    )
                ),
            },
            Err(e) => println!(
                "  {}",
                l!(
                    "{agent_toml} nicht lesbar ({e}); dort [memory] gpus = {gpus:?} selbst setzen",
                    "{agent_toml} not readable ({e}); set [memory] gpus = {gpus:?} there yourself"
                )
            ),
        }
    }
    Ok(())
}

fn print_next_steps(plan: &Plan, out_dir: &Path, in_place: bool, agent_toml: bool) {
    let mut steps: Vec<String> = Vec::new();
    if !in_place && plan.layout == Layout::Package {
        // Im aktuellen Verzeichnis genügen die Dateinamen
        let here = std::env::current_dir().is_ok_and(|d| d == out_dir);
        let dir = if here {
            String::new()
        } else {
            format!("{}/", out_dir.display())
        };
        let mut cmds = vec![format!(
            "sudo install -o root -g omega -m 0640 {dir}config.toml {ETC}/config.toml"
        )];
        let mut files = vec![format!("{dir}config.toml")];
        for (name, _) in plan.secret_files() {
            cmds.push(format!(
                "sudo install -o root -g omega -m 0640 {dir}{name} {ETC}/{name}"
            ));
            files.push(format!("{dir}{name}"));
        }
        if agent_toml {
            cmds.push(format!(
                "sudo install -o root -g root -m 0644 {dir}agent.toml {AGENT_TOML}"
            ));
            files.push(format!("{dir}agent.toml"));
        }
        if plan.nodes.iter().any(|n| {
            n.agent
                .as_ref()
                .is_some_and(|(_, t)| t == TOKEN_PLACEHOLDER)
        }) {
            cmds.push(format!(
                "sudo sed -i \"s/{TOKEN_PLACEHOLDER}/$(sudo sed -n 's/^OMEGA_AGENT_TOKEN=//p' {AGENT_ENV})/\" {ETC}/config.toml"
            ));
        }
        cmds.push(format!("rm {}", files.join(" ")));
        steps.push(l!(
            "Dateien an ihren Platz bringen (sie enthalten Geheimnisse; danach löschen):\n     {}",
            "Move the files into place (they contain secrets; delete them afterwards):\n     {}",
            cmds.join("\n     ")
        ));
    }
    if plan.https() {
        let host = reqwest::Url::parse(&plan.public_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();
        steps.push(l!(
            "HTTPS-Reverse-Proxy für {host} auf {} einrichten (Beispiel für Caddy: \
             /usr/share/doc/omega-proxy/examples/de/README.md)",
            "Set up an HTTPS reverse proxy for {host} to {} (example for Caddy: \
             /usr/share/doc/omega-proxy/examples/README.md)",
            plan.listen
        ));
    }
    let config_arg = if plan.layout == Layout::Package {
        format!("-c {ETC}/config.toml")
    } else {
        format!("-c {}/config.toml", out_dir.display())
    };
    if plan.layout == Layout::Package {
        let units = if plan.nodes.iter().any(|n| {
            n.agent
                .as_ref()
                .is_some_and(|(u, _)| u.contains("127.0.0.1"))
        }) {
            "omega-agent omega-proxy"
        } else {
            "omega-proxy"
        };
        steps.push(l!(
            "Dienste starten (läuft der Proxy schon: restart statt enable --now):\n     sudo systemctl enable --now {units}",
            "Start the services (if the proxy is already running: restart instead of enable --now):\n     sudo systemctl enable --now {units}"
        ));
    } else {
        steps.push(l!(
            "Proxy starten: omega-proxy {config_arg} serve",
            "Start the proxy: omega-proxy {config_arg} serve"
        ));
    }
    if let Some(t) = &plan.metrics_token {
        steps.push(l!(
            "In Prometheus als Bearer-Token für /metrics eintragen (steht auch in metrics-token): {t}",
            "Enter in Prometheus as the bearer token for /metrics (also in metrics-token): {t}"
        ));
    }
    steps.push(match plan.registration {
        "local" => l!(
            "{} öffnen und als „{}“ registrieren; vorher kann sich niemand sonst registrieren",
            "Open {} and register as \"{}\"; nobody else can register before that",
            plan.public_url,
            plan.first_admin
        ),
        "ldap" => l!(
            "{} öffnen und als „{}“ mit dem Passwort aus dem Verzeichnis anmelden",
            "Open {} and sign in as \"{}\" with the password from the directory",
            plan.public_url,
            plan.first_admin
        ),
        _ => {
            let sudo = if plan.layout == Layout::Package { "sudo -u omega " } else { "" };
            l!(
                "Startpasswort setzen: {sudo}omega-proxy {config_arg} user password {}\n     dann {} öffnen und anmelden",
                "Set the initial password: {sudo}omega-proxy {config_arg} user password {}\n     then open {} and sign in",
                plan.first_admin,
                plan.public_url
            )
        }
    });
    println!("\n{}", l!("Nächste Schritte:", "Next steps:"));
    for (i, s) in steps.iter().enumerate() {
        println!("  {}. {s}", i + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(kind: Kind) -> Plan {
        Plan {
            kind,
            layout: Layout::Package,
            listen: "127.0.0.1:8000".into(),
            public_url: "https://ai.example.org".into(),
            first_admin: "admin".into(),
            language: "de".into(),
            methods: vec!["passkey", "totp", "magic_link"],
            registration: "local",
            verify_email: true,
            min_password_length: 10,
            mail: Some(Mail {
                server: "smtp.example.org".into(),
                encryption: "starttls".into(),
                port: None,
                username: Some("ai@example.org".into()),
                password: Some("ge\"heim".into()),
                from: "Omega AI Proxy <ai@example.org>".into(),
            }),
            ldap: None,
            metrics_token: Some(random_token()),
            nodes: vec![Node {
                name: "gpu1".into(),
                memory_total_mb: None,
                reserve_mb: 2000,
                agent: Some(("http://127.0.0.1:9100".into(), "t0ken".into())),
                ollama: Some("http://127.0.0.1:11434".into()),
                llamacpp: None,
            }],
        }
    }

    #[test]
    fn rendered_configuration_loads() {
        let p = plan(Kind::HttpsMail);
        let c = Config::parse(&p.render(true)).unwrap();
        assert_eq!(c.ui.public_url, "https://ai.example.org");
        assert_eq!(
            c.mail.unwrap().credentials(),
            Some(("ai@example.org", "ge\"heim"))
        );
        assert!(c.metrics.is_some());
        // Ohne inline verweist die Datei auf die Geheimnisse an ihrem endgültigen Platz
        let text = p.render(false);
        assert!(text.contains("password_file = \"/etc/omega/smtp-password\""));
        assert!(text.contains("token_file = \"/etc/omega/metrics-token\""));
        assert!(text.contains("database = \"/var/lib/omega/omega.db\""));
        assert!(!text.contains("ge\\\"heim"));
        assert_eq!(p.secret_files().len(), 2);
    }

    #[test]
    fn every_kind_and_layout_loads() {
        for kind in [Kind::Homelab, Kind::HttpsMail, Kind::Ldap, Kind::Team] {
            let mut p = plan(kind);
            p.layout = Layout::Local;
            if kind == Kind::Ldap {
                p.registration = "ldap";
                p.verify_email = false;
                p.ldap = Some(Ldap {
                    server: "ldap.example.org".into(),
                    encryption: "ldaps".into(),
                    port: Some(1636),
                    base_dn: "dc=example,dc=org".into(),
                    user_filter: "(uid={username})".into(),
                    bind_dn: Some("cn=omega,dc=example,dc=org".into()),
                    bind_password: Some("x".into()),
                });
            }
            if kind == Kind::Team {
                p.registration = "none";
                p.verify_email = false;
                p.mail = None;
                p.methods = vec!["passkey", "totp"];
            }
            if kind == Kind::Homelab {
                p.public_url = "http://pc:8000".into();
                p.methods = vec!["password", "totp"];
                p.verify_email = false;
                p.mail = None;
                p.nodes[0].agent = None;
                p.nodes[0].memory_total_mb = Some(24576);
            }
            let c = Config::parse(&p.render(true)).unwrap_or_else(|e| panic!("{kind:?}: {e:#}"));
            assert_eq!(c.database, "omega.db");
            crate::auth::Auth::new(&c.ui, c.auth.allows(crate::config::Method::Passkey))
                .unwrap_or_else(|e| panic!("{kind:?}: {e:#}"));
        }
    }

    #[test]
    fn agent_toml_gets_a_memory_section_once() {
        let text = "listen = \"127.0.0.1:9100\"\n\n[[vllm]]\nname = \"x\"\n";
        let new = agent_toml_with_gpus(text, &[0, 2]).unwrap();
        assert!(new.ends_with("[memory]\ngpus = [0, 2]\n"));
        // Der neue Abschnitt steht nach [[vllm]] und ist trotzdem gültiges TOML
        let v: toml::Value = toml::from_str(&new).unwrap();
        assert_eq!(v["memory"]["gpus"].as_array().unwrap().len(), 2);
        assert!(agent_toml_with_gpus(&new, &[1]).is_none());
    }

    #[test]
    fn agent_env_token() {
        assert_eq!(
            parse_agent_env("OMEGA_AGENT_TOKEN=abc\n").as_deref(),
            Some("abc")
        );
        assert_eq!(
            parse_agent_env("# x\nOMEGA_AGENT_TOKEN=\"abc\"").as_deref(),
            Some("abc")
        );
        assert_eq!(parse_agent_env("OMEGA_AGENT_TOKEN=\n"), None);
    }

    #[test]
    fn secret_files_are_never_readable_by_others() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("omega-init-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("smtp-password");
        // Ein untergeschobener Symlink am Namen der Zwischendatei wird ersetzt, nicht befolgt
        let target = dir.join("fremd");
        std::fs::write(&target, "unberührt").unwrap();
        let _ = std::fs::remove_file(path.with_extension("init-tmp"));
        std::os::unix::fs::symlink(&target, path.with_extension("init-tmp")).unwrap();
        let args = InitArgs {
            set: Vec::new(),
            yes: true,
            output: None,
        };
        let mut ask = Ask::new(&args).unwrap();
        write_file(&path, "geheim\n", false, 0o600, &mut ask).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "geheim\n");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "unberührt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answers_from_set_and_missing_ones() {
        let args = InitArgs {
            set: vec![
                "public_url=https://ai.example.org/".into(),
                "einsatz=2".into(),
            ],
            yes: false,
            output: None,
        };
        let mut ask = Ask::new(&args).unwrap();
        ask.interactive = false;
        assert_eq!(
            ask.text("public_url", "Adresse", None, check_url).unwrap(),
            "https://ai.example.org"
        );
        let kinds = [("heimnetz", "a".to_string()), ("https", "b".to_string())];
        assert_eq!(
            ask.choice("einsatz", "Einsatz", &kinds, "heimnetz")
                .unwrap(),
            "https"
        );
        // Ohne Vorschlag und ohne Terminal: Fehler mit dem Schlüssel
        let err = format!(
            "{:#}",
            ask.text("smtp_server", "SMTP-Server", None, non_empty)
                .unwrap_err()
        );
        assert!(err.contains("--set smtp_server="), "{err}");
        // Ohne Terminal gilt ein Vorschlag nur mit --yes
        let err = format!(
            "{:#}",
            ask.yes_no("metrics", "Metriken?", false).unwrap_err()
        );
        assert!(err.contains("--yes"), "{err}");
        ask.yes = true;
        assert!(ask.yes_no("metrics", "Metriken?", false).is_ok_and(|b| !b));
        assert!(ask.unused().is_empty());
        // Ungültiges aus --set wird abgewiesen
        let args = InitArgs {
            set: vec!["public_url=ftp://x".into()],
            yes: false,
            output: None,
        };
        let mut ask = Ask::new(&args).unwrap();
        ask.interactive = false;
        assert!(ask.text("public_url", "Adresse", None, check_url).is_err());
    }

    // ---------- Fragen mit vorgegebener Eingabe ----------

    fn args(set: &[&str], yes: bool, output: Option<&Path>) -> InitArgs {
        InitArgs {
            set: set.iter().map(|s| s.to_string()).collect(),
            yes,
            output: output.map(Path::to_path_buf),
        }
    }

    /// Wie im Terminal: die Antworten kommen Zeile für Zeile aus `lines`
    fn scripted(args: &InitArgs, lines: &[&str]) -> Ask {
        let mut ask = Ask::new(args).unwrap();
        ask.interactive = true;
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        ask.input = Some(Box::new(std::io::Cursor::new(text.into_bytes())));
        ask
    }

    /// Ohne Terminal (Pipe, Docker); stdin wird nie gelesen
    fn piped(args: &InitArgs) -> Ask {
        let mut ask = scripted(args, &[]);
        ask.interactive = false;
        ask
    }

    fn options(ids: &[&str]) -> Vec<(&'static str, String)> {
        ids.iter()
            .map(|id| (&*id.to_string().leak(), format!("Möglichkeit {id}")))
            .collect()
    }

    #[test]
    fn set_accepts_german_and_english_keys_and_reports_unused_ones() {
        let a = args(
            &[
                "deployment=team",
                "paths=package",
                "smtp_password= mit Leerzeichen ",
                "tippfehler=1",
                "more_machines=j",
            ],
            false,
            None,
        );
        let mut ask = piped(&a);
        let kinds = options(&["heimnetz", "https", "ldap", "team"]);
        assert_eq!(
            ask.choice("einsatz", "Einsatz", &kinds, "heimnetz")
                .unwrap(),
            "team"
        );
        // Auch die Auswahl gibt es auf Englisch
        let layouts = options(&["paket", "lokal"]);
        assert_eq!(
            ask.choice("pfade", "Pfade", &layouts, "lokal").unwrap(),
            "paket"
        );
        // Passwörter kommen unverändert, ohne Kürzen
        assert_eq!(
            ask.secret("smtp_passwort", "Passwort", false).unwrap(),
            " mit Leerzeichen "
        );
        // Unbenutzte Schlüssel erscheinen in der Sprache der Einrichtung, sortiert
        assert_eq!(ask.unused(), vec!["tippfehler", "weitere_rechner"]);
        // Eine Antwort gilt nur für eine Frage
        assert!(ask.yes_no("weitere_rechner", "Weitere?", false).unwrap());
        assert!(
            ask.yes_no("weitere_rechner", "Weitere?", false)
                .unwrap_err()
                .to_string()
                .contains("--set weitere_rechner=")
        );
        // Ohne Gleichheitszeichen ist --set ein Fehler
        let err = Ask::new(&args(&["ohne-gleich"], false, None))
            .err()
            .unwrap();
        assert!(err.to_string().contains("erwartet schlüssel=wert"), "{err}");
    }

    #[test]
    fn invalid_preset_names_the_key() {
        let mut ask = piped(&args(&["einsatz=7", "smtp_port=abc"], false, None));
        let kinds = options(&["heimnetz", "https"]);
        let err = ask
            .choice("einsatz", "Einsatz", &kinds, "heimnetz")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("--set einsatz: 1 bis 2 oder heimnetz, https"),
            "{err}"
        );
        let err = ask
            .text("smtp_port", "Port", Some(""), check_port)
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("--set smtp_port:"), "{err}");
    }

    #[test]
    fn yes_takes_the_suggestions_even_at_a_terminal() {
        // Mit --yes wird auch am Terminal nichts gelesen
        let mut ask = scripted(&args(&[], true, None), &[]);
        assert_eq!(
            ask.text("listen", "Adresse", Some("0.0.0.0:8000"), non_empty)
                .unwrap(),
            "0.0.0.0:8000"
        );
        assert!(ask.yes_no("schreiben", "Schreiben?", true).unwrap());
        assert!(!ask.yes_no("metrics", "Metriken?", false).unwrap());
        let kinds = options(&["heimnetz", "https"]);
        assert_eq!(
            ask.choice("einsatz", "Einsatz", &kinds, "https").unwrap(),
            "https"
        );
        // Leerer Vorschlag bleibt leer
        assert_eq!(
            ask.text("smtp_port", "Port", Some(""), check_port).unwrap(),
            ""
        );
        // Optionale Passwörter bleiben leer, Pflichtangaben fehlen weiterhin
        assert_eq!(ask.secret("bind_passwort", "Passwort", true).unwrap(), "");
        let err = ask
            .secret("agent_token", "Token", false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Angabe fehlt: --set agent_token="), "{err}");
        let err = ask
            .text("smtp_server", "SMTP-Server", None, non_empty)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Angabe fehlt: --set smtp_server="), "{err}");
        // Ein Vorschlag, der die Prüfung nicht besteht, ist ein Fehler mit dem Schlüssel
        let err = ask
            .text("reserve_mb", "Reserve", Some("viel"), check_number)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "reserve_mb: eine Zahl (MB)");
    }

    #[test]
    fn without_terminal_and_without_yes_every_question_needs_an_answer() {
        let mut ask = piped(&args(&[], false, None));
        let err = ask
            .text("listen", "Adresse", Some("0.0.0.0:8000"), non_empty)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("ohne Terminal: Antwort mit --set listen=… angeben, oder --yes"),
            "{err}"
        );
        let err = ask
            .choice("pfade", "Pfade", &options(&["paket", "lokal"]), "lokal")
            .unwrap_err()
            .to_string();
        assert!(err.contains("--set pfade="), "{err}");
        let err = ask
            .secret("smtp_passwort", "Passwort", false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--set smtp_passwort="), "{err}");
    }

    #[test]
    fn terminal_asks_again_until_the_answer_is_valid() {
        let mut ask = scripted(
            &args(&[], false, None),
            &[
                "ftp://x",
                "http://",
                "",
                "https://ai.example.org/",
                "  ",
                "abc",
            ],
        );
        // Ungültiges wird erneut gefragt, ohne Vorschlag auch eine leere Antwort
        assert_eq!(
            ask.text("public_url", "Adresse", None, check_url).unwrap(),
            "https://ai.example.org"
        );
        // Leer (auch nur Leerzeichen) nimmt den Vorschlag
        assert_eq!(
            ask.text("listen", "Adresse", Some("0.0.0.0:8000"), non_empty)
                .unwrap(),
            "0.0.0.0:8000"
        );
        // Danach ist die Eingabe zu Ende
        assert_eq!(
            ask.text("bind_dn", "Dienstkonto", Some(""), |v| Ok(v.to_string()))
                .unwrap(),
            "abc"
        );
        let err = ask
            .text("listen", "Adresse", Some("x"), non_empty)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "Eingabe beendet");
    }

    #[test]
    fn terminal_choice_by_number_or_name_in_both_languages() {
        let mut ask = scripted(
            &args(&[], false, None),
            &["0", "5", "x", "3", "homelab", "", "lokal", "package"],
        );
        let kinds = options(&["heimnetz", "https", "ldap", "team"]);
        // 0, 5 und x sind ungültig, 3 ist ldap
        assert_eq!(
            ask.choice("einsatz", "Einsatz", &kinds, "heimnetz")
                .unwrap(),
            "ldap"
        );
        assert_eq!(
            ask.choice("einsatz", "Einsatz", &kinds, "https").unwrap(),
            "heimnetz"
        );
        // Leer nimmt den Vorschlag, als Nummer angezeigt
        assert_eq!(
            ask.choice("einsatz", "Einsatz", &kinds, "team").unwrap(),
            "team"
        );
        let layouts = options(&["paket", "lokal"]);
        assert_eq!(
            ask.choice("pfade", "Pfade", &layouts, "paket").unwrap(),
            "lokal"
        );
        assert_eq!(
            ask.choice("pfade", "Pfade", &layouts, "lokal").unwrap(),
            "paket"
        );
    }

    #[test]
    fn terminal_yes_no_accepts_both_languages() {
        let mut ask = scripted(
            &args(&[], false, None),
            &[
                "vielleicht",
                "JA",
                "",
                "",
                "no",
                "Yes",
                "0",
                "1",
                "true",
                "N",
            ],
        );
        assert!(ask.yes_no("metrics", "Metriken?", false).unwrap());
        assert!(!ask.yes_no("metrics", "Metriken?", false).unwrap());
        assert!(ask.yes_no("schreiben", "Schreiben?", true).unwrap());
        assert!(!ask.yes_no("schreiben", "Schreiben?", true).unwrap());
        assert!(ask.yes_no("x", "x?", false).unwrap());
        assert!(!ask.yes_no("x", "x?", true).unwrap());
        assert!(ask.yes_no("x", "x?", false).unwrap());
        assert!(ask.yes_no("x", "x?", false).unwrap());
        assert!(!ask.yes_no("x", "x?", true).unwrap());
    }

    #[test]
    fn terminal_secret_must_not_be_empty_unless_optional() {
        let mut ask = scripted(&args(&[], false, None), &["", "", " geheim ", ""]);
        // Die erste leere Antwort wird erneut gefragt; Leerzeichen gehören zum Passwort
        assert_eq!(
            ask.secret("agent_token", "Token", false).unwrap(),
            " geheim "
        );
        assert_eq!(ask.secret("bind_passwort", "Passwort", true).unwrap(), "");
        assert_eq!(
            ask.secret("smtp_passwort", "Passwort", false)
                .unwrap_err()
                .to_string(),
            "Eingabe beendet"
        );
    }

    #[test]
    fn preset_wins_over_the_terminal() {
        // Mit Antwort aus --set wird nichts gelesen, auch keine Auswahl angezeigt
        let mut ask = scripted(
            &args(
                &["einsatz=https", "agent_token=t", "listen=1.2.3.4:5"],
                false,
                None,
            ),
            &[],
        );
        let kinds = options(&["heimnetz", "https"]);
        assert_eq!(
            ask.choice("einsatz", "Einsatz", &kinds, "heimnetz")
                .unwrap(),
            "https"
        );
        assert_eq!(ask.secret("agent_token", "Token", false).unwrap(), "t");
        assert_eq!(
            ask.text("listen", "Adresse", Some("x"), non_empty).unwrap(),
            "1.2.3.4:5"
        );
        assert!(ask.unused().is_empty());
    }

    // ---------- Prüfungen ----------

    #[test]
    fn checks_accept_valid_and_explain_invalid_answers() {
        assert_eq!(non_empty("x").unwrap(), "x");
        assert_eq!(non_empty("").unwrap_err(), "darf nicht leer sein");

        assert_eq!(
            check_url("https://ai.example.org//").unwrap(),
            "https://ai.example.org"
        );
        assert_eq!(
            check_url("http://127.0.0.1:11434").unwrap(),
            "http://127.0.0.1:11434"
        );
        for bad in ["ftp://x", "ai.example.org", "http://", ""] {
            assert!(check_url(bad).is_err(), "{bad}");
        }

        assert_eq!(check_port("").unwrap(), "");
        assert_eq!(check_port("587").unwrap(), "587");
        assert_eq!(check_port("65535").unwrap(), "65535");
        for bad in ["0", "65536", "-1", "abc"] {
            assert_eq!(
                check_port(bad).unwrap_err(),
                "eine Portnummer oder leer",
                "{bad}"
            );
        }

        assert_eq!(check_number("0").unwrap(), "0");
        assert_eq!(check_number("024576").unwrap(), "24576");
        for bad in ["", "-1", "1.5", "24 GB"] {
            assert!(check_number(bad).is_err(), "{bad}");
        }

        assert_eq!(check_node_name("gpu-1_a.lan").unwrap(), "gpu-1_a.lan");
        for bad in ["", "mein rechner", "gpü", "a/b"] {
            assert!(check_node_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn helpers_for_names_addresses_and_agent_answers() {
        assert_eq!(canonical(KEY_NAMES, "deployment"), "einsatz");
        assert_eq!(canonical(KEY_NAMES, "einsatz"), "einsatz");
        assert_eq!(canonical(KEY_NAMES, "public_url"), "public_url");
        assert_eq!(canonical(CHOICE_NAMES, "homelab"), "heimnetz");
        // Die Tests laufen auf Deutsch
        assert_eq!(shown(KEY_NAMES, "einsatz"), "einsatz");
        assert_eq!(bare("http://127.0.0.1:11434"), "127.0.0.1:11434");
        assert_eq!(bare("gpu1:9100"), "gpu1:9100");
        assert_eq!(list(&["a", "b\"c"]), "[\"a\", 'b\"c']");
        let t = random_token();
        assert_eq!(t.len(), 64);
        assert!(t.bytes().all(|b| b.is_ascii_hexdigit()));
        let (total, gpus) = memory_of(&serde_json::json!({
            "total_mb": 49152,
            "gpus": [
                { "index": 0, "name": "A", "total_mb": 24576 },
                { "index": 1, "total_mb": 24576 },
                { "name": "ohne Nummer" }
            ]
        }));
        assert_eq!(total, 49152);
        assert_eq!(
            gpus,
            vec![(0, "A".to_string(), 24576), (1, String::new(), 24576)]
        );
        assert_eq!(memory_of(&serde_json::json!({})), (0, Vec::new()));
        assert!(!hostname().is_empty());
    }

    // ---------- Ganze Einrichtung ----------

    /// Ollama, llama-server und ein Agent mit zwei Karten unter einer Adresse, wie die
    /// Attrappen in tests/multispark/init_test.py
    async fn fake_machine() -> String {
        use axum::{
            Json, Router,
            http::{HeaderMap, StatusCode},
            routing::get,
        };
        use serde_json::json;
        let app = Router::new()
            .route(
                "/api/tags",
                get(|| async { Json(json!({ "models": [{ "name": "a" }, { "name": "b" }] })) }),
            )
            .route(
                "/models",
                get(|| async { Json(json!({ "data": [{ "id": "x" }] })) }),
            )
            .route(
                "/v1/memory",
                get(|headers: HeaderMap| async move {
                    if headers.get("authorization").and_then(|v| v.to_str().ok())
                        != Some("Bearer geheim-token")
                    {
                        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "token" })));
                    }
                    (
                        StatusCode::OK,
                        Json(json!({ "total_mb": 49152, "gpus": [
                            { "index": 0, "name": "Karte A", "total_mb": 24576 },
                            { "index": 1, "name": "Karte B", "total_mb": 24576 }
                        ] })),
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    /// Hier läuft nichts: Verbindungen werden sofort abgewiesen
    const NOTHING: &str = "http://127.0.0.1:1";

    /// Eigenes Verzeichnis mit agent.env (Token geheim-token) und agent.toml des Agenten
    fn workdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("omega-init-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("agent.env"),
            "OMEGA_AGENT_TOKEN=\"geheim-token\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("agent.toml"),
            "listen = \"0.0.0.0:9100\"\nlog_dir = \"/var/log/omega-agent\"\n",
        )
        .unwrap();
        dir
    }

    /// Ohne Root-Rechte und ohne Paket, Engines und Agent unter `url`
    fn test_env(dir: &Path, url: &str) -> Env {
        Env {
            root: false,
            package: false,
            ollama_url: url.into(),
            llamacpp_url: url.into(),
            agent_url: url.into(),
            agent_env: dir.join("agent.env").display().to_string(),
            agent_toml: dir.join("agent.toml").display().to_string(),
            host: "pc".into(),
            user: "admin".into(),
            language: "de",
        }
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn toml_of(path: &Path) -> toml::Table {
        toml::from_str(&read(path)).unwrap()
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn homelab_without_terminal_writes_configuration_and_chosen_card() {
        let url = fake_machine().await;
        let dir = workdir();
        let env = test_env(&dir, &url);
        let out = dir.join("heim");
        let a = args(
            &[
                "pfade=lokal",
                "first_admin=anna",
                "karten=1",
                "metrics=j",
                "llamacpp=n",
            ],
            true,
            Some(&out),
        );
        let mut ask = piped(&a);
        setup(&a, &mut ask, &env).await.unwrap();
        assert_eq!(
            files(&out),
            vec!["agent.toml", "config.toml", "metrics-token"]
        );
        let cfg = toml_of(&out.join("config.toml"));
        assert_eq!(cfg["listen"].as_str(), Some("0.0.0.0:8000"));
        assert_eq!(cfg["database"].as_str(), Some("omega.db"));
        assert_eq!(cfg["first_admin"].as_str(), Some("anna"));
        assert_eq!(cfg["language"].as_str(), Some("de"));
        assert_eq!(cfg["ui"]["public_url"].as_str(), Some("http://pc:8000"));
        assert_eq!(cfg["ui"]["secure_cookie"].as_bool(), Some(false));
        // Ohne HTTPS keine Passkeys
        assert_eq!(
            cfg["auth"]["methods"],
            toml::Value::Array(vec!["password".into(), "totp".into()])
        );
        assert_eq!(cfg["auth"]["registration"].as_str(), Some("local"));
        assert_eq!(cfg["metrics"]["token_file"].as_str(), Some("metrics-token"));
        assert_eq!(cfg["recording"]["key_file"].as_str(), Some("recording.key"));
        let node = &cfg["nodes"].as_array().unwrap()[0];
        assert_eq!(node["name"].as_str(), Some("pc"));
        assert_eq!(node["memory_reserve_mb"].as_integer(), Some(2000));
        assert!(node.get("memory_total_mb").is_none());
        assert_eq!(node["agent"]["url"].as_str(), Some(url.as_str()));
        assert_eq!(node["agent"]["token"].as_str(), Some("geheim-token"));
        assert_eq!(node["ollama"]["url"].as_str(), Some(url.as_str()));
        assert!(node.get("llamacpp").is_none());
        // Geheimnisse nur für den eigenen Benutzer, das Token in eigener Datei
        assert_eq!(mode(&out.join("config.toml")), 0o600);
        assert_eq!(mode(&out.join("metrics-token")), 0o600);
        let token = read(&out.join("metrics-token"));
        assert!(token.ends_with('\n') && token.trim().len() == 64, "{token}");
        // agent.toml: die des Agenten mit der gewählten Karte
        let agent = read(&out.join("agent.toml"));
        assert!(agent.starts_with("listen = \"0.0.0.0:9100\"\n"), "{agent}");
        assert!(agent.ends_with("[memory]\ngpus = [1]\n"), "{agent}");
        assert_eq!(mode(&out.join("agent.toml")), 0o644);
        assert!(ask.unused().is_empty());

        // Noch einmal: vorhandene Dateien werden nur mit Zustimmung ersetzt
        let a = args(&["pfade=lokal", "llamacpp=n"], true, Some(&out));
        let err = setup(&a, &mut piped(&a), &env).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("config.toml nicht ersetzt; abgebrochen"),
            "{err:#}"
        );
        assert!(read(&out.join("config.toml")).contains("anna"));
        // ersetzen=j gilt für jede vorhandene Datei, hier config.toml, metrics-token und
        // agent.toml; ein halb geschriebenes Verzeichnis wäre schlimmer als keins
        let a = args(
            &[
                "pfade=lokal",
                "llamacpp=n",
                "ersetzen=j",
                "tippfehler=1",
                "metrics=j",
                "karten=0",
            ],
            true,
            Some(&out),
        );
        let mut ask = piped(&a);
        setup(&a, &mut ask, &env).await.unwrap();
        assert_eq!(ask.unused(), vec!["tippfehler"]);
        assert!(read(&out.join("config.toml")).contains("first_admin = \"admin\""));
        assert!(read(&out.join("agent.toml")).contains("gpus = [0]"));

        // Mit schreiben=n entsteht nichts
        let fresh = dir.join("nichts");
        let a = args(&["pfade=lokal", "schreiben=n"], true, Some(&fresh));
        setup(&a, &mut piped(&a), &env).await.unwrap();
        assert!(!fresh.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn agent_toml_with_memory_section_or_missing_is_left_to_the_admin() {
        let url = fake_machine().await;
        let dir = workdir();
        let env = test_env(&dir, &url);
        std::fs::write(
            dir.join("agent.toml"),
            "listen = \"0.0.0.0:9100\"\n\n[memory]\ngpus = [0]\n",
        )
        .unwrap();
        let out = dir.join("mit-memory");
        let a = args(&["pfade=lokal", "karten=0"], true, Some(&out));
        setup(&a, &mut piped(&a), &env).await.unwrap();
        assert_eq!(files(&out), vec!["config.toml"]);
        std::fs::remove_file(dir.join("agent.toml")).unwrap();
        let out = dir.join("ohne-agent-toml");
        let a = args(&["pfade=lokal", "karten=0"], true, Some(&out));
        setup(&a, &mut piped(&a), &env).await.unwrap();
        assert_eq!(files(&out), vec!["config.toml"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn https_for_the_package_with_unreadable_token_and_english_keys() {
        let url = fake_machine().await;
        let dir = workdir();
        let mut env = test_env(&dir, &url);
        // Ein Verzeichnis statt agent.env: nicht lesbar, auch für root
        env.agent_env = dir.display().to_string();
        let out = dir.join("https");
        let a = args(
            &[
                "deployment=https",
                "public_url=https://ai.example.org",
                "paths=package",
                "smtp_server=mail.example.org",
                "smtp_encryption=starttls",
                "smtp_user=ai@example.org",
                "smtp_password=pw",
                "first_admin=root-ersatz",
                "metrics=n",
                "memory_mb=8000",
            ],
            true,
            Some(&out),
        );
        let mut ask = piped(&a);
        setup(&a, &mut ask, &env).await.unwrap();
        // Mit Agent fragt es nicht nach dem Speicher
        assert_eq!(ask.unused(), vec!["speicher_mb"]);
        assert_eq!(files(&out), vec!["config.toml", "smtp-password"]);
        let cfg = toml_of(&out.join("config.toml"));
        assert_eq!(cfg["listen"].as_str(), Some("127.0.0.1:8000"));
        assert_eq!(cfg["database"].as_str(), Some("/var/lib/omega/omega.db"));
        assert_eq!(cfg["ui"]["secure_cookie"].as_bool(), Some(true));
        assert_eq!(
            cfg["auth"]["methods"],
            toml::Value::Array(vec!["passkey".into(), "totp".into(), "magic_link".into()])
        );
        assert_eq!(cfg["auth"]["verify_email"].as_bool(), Some(true));
        let mail = &cfg["mail"];
        assert_eq!(mail["smtp_server"].as_str(), Some("mail.example.org"));
        assert_eq!(mail["encryption"].as_str(), Some("starttls"));
        assert!(mail.get("smtp_port").is_none());
        assert_eq!(mail["username"].as_str(), Some("ai@example.org"));
        assert_eq!(
            mail["password_file"].as_str(),
            Some("/etc/omega/smtp-password")
        );
        assert_eq!(
            mail["from"].as_str(),
            Some("Omega AI Proxy <ai@example.org>")
        );
        assert_eq!(mail["templates"].as_str(), Some("/var/lib/omega/mail"));
        assert!(cfg.get("metrics").is_none());
        let node = &cfg["nodes"].as_array().unwrap()[0];
        assert_eq!(node["agent"]["token"].as_str(), Some(TOKEN_PLACEHOLDER));
        assert_eq!(read(&out.join("smtp-password")), "pw\n");
        assert_eq!(mode(&out.join("smtp-password")), 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ldap_without_mail_keeps_port_and_service_account() {
        let url = fake_machine().await;
        let dir = workdir();
        let env = test_env(&dir, &url);
        let out = dir.join("ldap");
        let a = args(
            &[
                "einsatz=ldap",
                "public_url=http://localhost:8000",
                "pfade=lokal",
                "ldap_server=ldap.example.org",
                "ldap_verschluesselung=starttls",
                "ldap_port=1389",
                "base_dn=dc=example,dc=org",
                "bind_dn=cn=svc,dc=example,dc=org",
                "bind_passwort=x",
                "mail=n",
                "first_admin=Anna.M",
            ],
            true,
            Some(&out),
        );
        setup(&a, &mut piped(&a), &env).await.unwrap();
        // Alle Karten zählen: keine agent.toml
        assert_eq!(files(&out), vec!["config.toml"]);
        let cfg = toml_of(&out.join("config.toml"));
        assert_eq!(cfg["first_admin"].as_str(), Some("anna.m"));
        assert_eq!(cfg["auth"]["registration"].as_str(), Some("ldap"));
        // localhost bekommt Passkeys; ohne Mail kein Link per Mail
        assert_eq!(
            cfg["auth"]["methods"],
            toml::Value::Array(vec!["passkey".into(), "totp".into()])
        );
        let ldap = &cfg["ldap"];
        assert_eq!(ldap["server"].as_str(), Some("ldap.example.org"));
        assert_eq!(ldap["port"].as_integer(), Some(1389));
        assert_eq!(ldap["encryption"].as_str(), Some("starttls"));
        assert_eq!(ldap["base_dn"].as_str(), Some("dc=example,dc=org"));
        assert_eq!(ldap["user_filter"].as_str(), Some("(uid={username})"));
        assert_eq!(ldap["bind_dn"].as_str(), Some("cn=svc,dc=example,dc=org"));
        assert_eq!(ldap["bind_password"].as_str(), Some("x"));
        assert!(cfg.get("mail").is_none());
        let node = &cfg["nodes"].as_array().unwrap()[0];
        assert_eq!(node["llamacpp"]["url"].as_str(), Some(url.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn team_with_another_machine() {
        let url = fake_machine().await;
        let dir = workdir();
        let env = test_env(&dir, &url);
        let out = dir.join("team");
        let a = args(
            &[
                "einsatz=team",
                "public_url=https://ai.example.org",
                "pfade=lokal",
                "weitere_rechner=j",
                &format!("agent_url={url}"),
                "agent_token=geheim-token",
                "ollama=n",
                "llamacpp=n",
                "agent=n",
                "speicher_mb=4000",
            ],
            true,
            Some(&out),
        );
        setup(&a, &mut piped(&a), &env).await.unwrap();
        let cfg = toml_of(&out.join("config.toml"));
        assert_eq!(cfg["auth"]["registration"].as_str(), Some("none"));
        assert_eq!(cfg["auth"]["min_password_length"].as_integer(), Some(12));
        let nodes = cfg["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 2);
        // Dieser Rechner ohne Engine, nur mit dem angegebenen Speicher
        assert_eq!(nodes[0]["memory_total_mb"].as_integer(), Some(4000));
        assert!(nodes[0].get("agent").is_none() && nodes[0].get("ollama").is_none());
        // Der weitere Rechner mit seinem Agenten und Ollama auf demselben Rechner
        assert_eq!(nodes[1]["name"].as_str(), Some("gpu2"));
        assert_eq!(nodes[1]["memory_reserve_mb"].as_integer(), Some(2000));
        assert_eq!(nodes[1]["agent"]["url"].as_str(), Some(url.as_str()));
        assert_eq!(nodes[1]["agent"]["token"].as_str(), Some("geheim-token"));
        assert_eq!(
            nodes[1]["ollama"]["url"].as_str(),
            Some("http://127.0.0.1:11434")
        );

        // Falsches Token oder nicht erreichbarer Agent: nur ein Hinweis, er kommt trotzdem hinein
        for (agent, token) in [(url.as_str(), "falsch"), (NOTHING, "x")] {
            let out = dir.join(format!("team-{token}"));
            let a = args(
                &[
                    "einsatz=team",
                    "public_url=https://ai.example.org",
                    "pfade=lokal",
                    "weitere_rechner=j",
                    &format!("agent_url={agent}"),
                    &format!("agent_token={token}"),
                    "speicher_mb=4000",
                ],
                true,
                Some(&out),
            );
            setup(&a, &mut piped(&a), &env).await.unwrap();
            let cfg = toml_of(&out.join("config.toml"));
            assert_eq!(
                cfg["nodes"][1]["agent"]["token"].as_str(),
                Some(token),
                "{agent}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn errors_without_terminal() {
        let dir = workdir();
        let env = test_env(&dir, NOTHING);
        let out = dir.join("f");
        let run = |set: &[&str], yes: bool| {
            let a = args(set, yes, Some(&out));
            let env = &env;
            async move {
                let mut ask = piped(&a);
                format!("{:#}", setup(&a, &mut ask, env).await.unwrap_err())
            }
        };
        let err = run(&[], false).await;
        assert!(
            err.contains("ohne Terminal: Antwort mit --set pfade="),
            "{err}"
        );
        let err = run(&["einsatz=https", "pfade=lokal"], true).await;
        assert!(err.contains("Angabe fehlt: --set public_url="), "{err}");
        let err = run(&["pfade=lokal", "public_url=ftp://x"], true).await;
        assert!(err.starts_with("--set public_url:"), "{err}");
        let err = run(
            &[
                "einsatz=https",
                "public_url=https://a.example.org",
                "pfade=lokal",
                "smtp_server=m",
                "smtp_verschluesselung=tls",
                "smtp_benutzer=u",
            ],
            true,
        )
        .await;
        assert!(err.contains("Angabe fehlt: --set smtp_passwort="), "{err}");
        // Nichts gefunden und nichts gewählt: der Proxy hätte nichts zu tun
        let err = run(&["pfade=lokal", "speicher_mb=1000"], true).await;
        assert!(err.contains("kein Rechner mit Engine"), "{err}");
        // Ohne agent.toml-Platz wird nie etwas geschrieben
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn without_root_and_without_output_it_asks_before_continuing() {
        let dir = workdir();
        let env = test_env(&dir, NOTHING);
        let a = args(&["fortfahren=n"], false, None);
        let mut ask = piped(&a);
        setup(&a, &mut ask, &env).await.unwrap();
        assert!(ask.unused().is_empty());
        // Als root ohne Paket ins aktuelle Verzeichnis; hier mit schreiben=n
        let mut env = env;
        env.root = true;
        env.ollama_url = fake_machine().await;
        let a = args(
            &["schreiben=n", "llamacpp=n", "speicher_mb=1000"],
            true,
            None,
        );
        let mut ask = piped(&a);
        setup(&a, &mut ask, &env).await.unwrap();
        assert!(ask.unused().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn running_agent_without_token_needs_the_memory() {
        let url = fake_machine().await;
        let dir = workdir();
        std::fs::remove_file(dir.join("agent.env")).unwrap();
        let env = test_env(&dir, &url);
        let out = dir.join("ohne-token");
        let a = args(
            &["pfade=lokal", "llamacpp=n", "speicher_mb=1000"],
            true,
            Some(&out),
        );
        setup(&a, &mut piped(&a), &env).await.unwrap();
        let cfg = toml_of(&out.join("config.toml"));
        let node = &cfg["nodes"].as_array().unwrap()[0];
        assert!(node.get("agent").is_none());
        assert_eq!(node["memory_total_mb"].as_integer(), Some(1000));
        assert_eq!(node["ollama"]["url"].as_str(), Some(url.as_str()));
        // Eine Engine, die gerade nicht läuft, kommt nur auf Wunsch hinein
        let env = test_env(&dir, NOTHING);
        let out = dir.join("ollama-aus");
        let a = args(
            &["pfade=lokal", "ollama=j", "speicher_mb=1000"],
            true,
            Some(&out),
        );
        setup(&a, &mut piped(&a), &env).await.unwrap();
        let cfg = toml_of(&out.join("config.toml"));
        assert_eq!(cfg["nodes"][0]["ollama"]["url"].as_str(), Some(NOTHING));
        assert!(cfg["nodes"][0].get("llamacpp").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn terminal_run_with_wrong_answers_hidden_token_and_another_machine() {
        let url = fake_machine().await;
        let dir = workdir();
        let env = test_env(&dir, &url);
        let out = dir.join("pty");
        let a = args(&[], false, Some(&out));
        let mut ask = scripted(
            &a,
            &[
                "x",
                "lokal", // Pfade
                "9",
                "homelab", // Einsatz
                "ftp://x",
                "", // public_url
                "", // listen
                "Kein Name!",
                "admin", // erster Administrator
                "fr",
                "en", // Sprache
                "vielleicht",
                "j", // Metriken
                "mein rechner",
                "spark1", // Name
                "",
                "",  // Ollama und seine Adresse
                "n", // llama-server
                "",  // Agent
                "abc",
                "1000", // frei halten
                "5",
                "1", // Karten
                "j", // weitere Rechner
                "",  // Name gpu2
                &url,
                "",
                "geheim-token", // Agent und Token, verdeckt
                "j",
                "", // Ollama dort
                "", // keine weiteren Rechner
                "", // schreiben
            ],
        );
        setup(&a, &mut ask, &env).await.unwrap();
        // Alle Antworten verbraucht
        assert_eq!(
            ask.text("x", "x", None, non_empty).unwrap_err().to_string(),
            "Eingabe beendet"
        );
        let cfg = toml_of(&out.join("config.toml"));
        assert_eq!(cfg["language"].as_str(), Some("en"));
        assert_eq!(cfg["first_admin"].as_str(), Some("admin"));
        assert!(cfg.get("metrics").is_some());
        let nodes = cfg["nodes"].as_array().unwrap();
        assert_eq!(nodes[0]["name"].as_str(), Some("spark1"));
        assert_eq!(nodes[0]["memory_reserve_mb"].as_integer(), Some(1000));
        assert_eq!(nodes[1]["name"].as_str(), Some("gpu2"));
        assert_eq!(nodes[1]["agent"]["token"].as_str(), Some("geheim-token"));
        assert!(read(&out.join("agent.toml")).contains("gpus = [1]"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn terminal_run_with_mail_test_that_fails_writes_nothing_when_declined() {
        let url = fake_machine().await;
        let dir = workdir();
        let env = test_env(&dir, &url);
        let out = dir.join("mail");
        let a = args(&[], false, Some(&out));
        let mut ask = scripted(
            &a,
            &[
                "2", // Pfade: lokal
                "2", // HTTPS mit Mail
                "https://ai.example.org",
                "",
                "admin",
                "",
                "127.0.0.1", // SMTP-Server
                "none",
                "99999",
                "1", // Port
                "kein absender",
                "Omega <ai@example.org>",
                "", // Testmail senden
                "",
                "x@example.org", // an
                "",              // Metriken
                "",              // Name
                "",
                "",  // Ollama
                "n", // llama-server
                "n", // Agent
                "viel",
                "8000", // Speicher
                "",     // frei halten
                "",     // weitere Rechner
                "n",    // schreiben
            ],
        );
        setup(&a, &mut ask, &env).await.unwrap();
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn terminal_run_with_directory_test_and_mail() {
        let url = fake_machine().await;
        let dir = workdir();
        let env = test_env(&dir, &url);
        let out = dir.join("ldap");
        let a = args(&[], false, Some(&out));
        let mut ask = scripted(
            &a,
            &[
                "lokal",
                "ldap",
                "http://localhost:8000",
                "",
                "anna",
                "",
                "127.0.0.1", // LDAP-Server
                "none",
                "1",
                "",
                "dc=test", // Basis-DN fehlt erst
                "(uid=x)",
                "",  // Filter ohne {username}, dann der Vorschlag
                "",  // anonym
                "",  // Verbindung testen: nicht erreichbar
                "j", // Mail
                "127.0.0.1",
                "4", // keine Verschlüsselung
                "",
                "ai@example.org",
                "n", // keine Testmail
                "",  // Metriken
                "",  // Name
                "",
                "",     // Ollama
                "n",    // llama-server
                "n",    // Agent
                "8000", // Speicher
                "",     // frei halten
                "",     // weitere Rechner
                "j",    // schreiben
            ],
        );
        setup(&a, &mut ask, &env).await.unwrap();
        let cfg = toml_of(&out.join("config.toml"));
        let ldap = &cfg["ldap"];
        assert_eq!(ldap["encryption"].as_str(), Some("none"));
        assert_eq!(ldap["port"].as_integer(), Some(1));
        assert_eq!(ldap["base_dn"].as_str(), Some("dc=test"));
        assert_eq!(ldap["user_filter"].as_str(), Some("(uid={username})"));
        assert!(ldap.get("bind_dn").is_none());
        let mail = &cfg["mail"];
        assert_eq!(mail["encryption"].as_str(), Some("none"));
        assert!(mail.get("username").is_none() && mail.get("smtp_port").is_none());
        assert_eq!(mail["from"].as_str(), Some("ai@example.org"));
        assert_eq!(
            cfg["auth"]["methods"],
            toml::Value::Array(vec!["passkey".into(), "totp".into(), "magic_link".into()])
        );
        assert_eq!(cfg["nodes"][0]["memory_total_mb"].as_integer(), Some(8000));
        assert_eq!(files(&out), vec!["config.toml"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn input_ending_early_aborts_the_setup() {
        let dir = workdir();
        let env = test_env(&dir, NOTHING);
        let out = dir.join("eof");
        let a = args(&[], false, Some(&out));
        let mut ask = scripted(&a, &["lokal", "1"]);
        let err = setup(&a, &mut ask, &env).await.unwrap_err();
        assert_eq!(err.to_string(), "Eingabe beendet");
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
