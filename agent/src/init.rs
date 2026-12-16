//! Einrichtung eines weiteren Rechners mit `omega-agent init`: Der Agent lauscht im Netz, das
//! Token kommt aus /etc/omega/agent.env (oder wird erzeugt), bei mehreren Karten wird gewählt,
//! welche zählen. Am Ende steht der Abschnitt, der beim Proxy unter [[nodes]] eingetragen wird.
//!
//! Läuft auf dem Rechner auch der Proxy, richtet `omega-proxy init` beides ein. Für Root-Rechte,
//! Ausgabeverzeichnis und Antworten ohne Terminal gelten dieselben Regeln wie dort (`--set`,
//! `--yes`, `--output`); die Abfragen sind eine kleine Kopie derer im Proxy. Es spricht die
//! Sprache des Systems (siehe [`crate::lang`]); die Schlüssel gibt es auf Deutsch und Englisch.

use std::{
    collections::HashMap,
    ffi::CString,
    io::{BufRead, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};

use crate::{l, memory};

/// Englische Namen der Schlüssel von `--set`, neben den deutschen
const KEY_NAMES: &[(&str, &str)] = &[
    ("fortfahren", "continue"),
    ("karten", "cards"),
    ("adresse", "address"),
    ("proxy_adresse", "proxy_address"),
    ("schreiben", "write"),
    ("ersetzen", "replace"),
];

fn canonical(key: &str) -> &str {
    KEY_NAMES
        .iter()
        .find(|(_, en)| *en == key)
        .map_or(key, |(de, _)| de)
}

/// Name eines Schlüssels in der Sprache der Einrichtung
fn shown(key: &str) -> &str {
    if crate::lang::english() {
        KEY_NAMES
            .iter()
            .find(|(de, _)| *de == key)
            .map_or(key, |(_, en)| en)
    } else {
        key
    }
}

#[derive(clap::Args, Debug)]
pub struct InitArgs {
    /// Answer to a question without asking, e.g. --set name=gpu2; repeatable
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
const AGENT_TOML: &str = "/etc/omega/agent.toml";
const AGENT_ENV: &str = "/etc/omega/agent.env";
const TOKEN_PLACEHOLDER: &str = "TOKEN-FROM-AGENT-ENV";

/// Wo die Einrichtung nach Ollama und den Dateien des Pakets sucht. Die Umgebungsvariablen gibt
/// es für die Systemtests (tests/multispark/init_test.py); im Betrieb gelten die Vorgaben.
fn local(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// Was die Einrichtung vom System nimmt: Rechte, Paket, Dateien des Pakets, Ollama, Name des
/// Rechners und Speicher. Im Betrieb aus [`Env::system`]; die Tests geben es vor, statt die
/// Umgebung des Prozesses zu ändern oder sich auf die Karten des Rechners zu verlassen.
struct Env {
    root: bool,
    package: bool,
    agent_env: String,
    agent_toml: String,
    ollama_url: String,
    host: String,
    /// Speicher und Karten; ohne Angabe liest die Einrichtung sie wie der Agent (erst dann,
    /// wenn sie gebraucht werden)
    memory: Option<Result<memory::Memory>>,
}

impl Env {
    fn system() -> Self {
        Self {
            root: is_root(),
            // OMEGA_TEST_PACKAGE: wie mit installiertem Paket, für die Systemtests ohne Root
            package: std::env::var_os("OMEGA_TEST_PACKAGE").is_some()
                || (Path::new(ETC).is_dir() && group_id("omega-agent").is_some()),
            agent_env: local("OMEGA_TEST_AGENT_ENV", AGENT_ENV),
            agent_toml: local("OMEGA_TEST_AGENT_TOML", AGENT_TOML),
            ollama_url: local("OMEGA_TEST_OLLAMA_URL", "http://127.0.0.1:11434"),
            host: hostname(),
            memory: None,
        }
    }
}

struct Ask {
    preset: HashMap<String, String>,
    interactive: bool,
    yes: bool,
    /// Woher die Antworten kommen: ohne Angabe von stdin, in Tests Zeile für Zeile aus einem
    /// vorgegebenen Text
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
            preset.insert(canonical(k.trim()).to_string(), v.to_string());
        }
        Ok(Self {
            preset,
            interactive: std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
            yes: args.yes,
            input: None,
        })
    }

    fn text(
        &mut self,
        key: &str,
        question: &str,
        default: Option<&str>,
        check: impl Fn(&str) -> Result<String, String>,
    ) -> Result<String> {
        let name = shown(key);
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
                let mut line = String::new();
                let read = match &mut self.input {
                    Some(input) => input.read_line(&mut line)?,
                    None => std::io::stdin().lock().read_line(&mut line)?,
                };
                if read == 0 {
                    bail!(l!("Eingabe beendet", "input ended"));
                }
                let input = line.trim();
                match check(if input.is_empty() {
                    default.unwrap_or("")
                } else {
                    input
                }) {
                    Ok(v) => return Ok(v),
                    Err(e) => println!("  {e}"),
                }
            }
        }
        match default {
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
        let hint = match (crate::lang::english(), default) {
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
}

fn is_root() -> bool {
    // SAFETY: geteuid hat keine Vorbedingungen
    unsafe { libc::geteuid() == 0 }
}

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
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let name = if ok {
        String::from_utf8_lossy(&buf[..end]).to_lowercase()
    } else {
        String::new()
    };
    if name.is_empty() { "gpu2".into() } else { name }
}

/// Zufälliges Token wie bei der Installation des Pakets (24 Bytes, hexadezimal)
fn random_token() -> Result<String> {
    let mut bytes = [0u8; 24];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn parse_agent_env(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("OMEGA_AGENT_TOKEN="))
        .map(|t| t.trim().trim_matches('"').to_string())
        .filter(|t| !t.is_empty())
}

fn q(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// Ersetzt die oberste Zeile `listen = …` und setzt [memory] gpus, sofern es den Abschnitt nicht
/// gibt; alles andere (Kommentare, [[vllm]]) bleibt, wie es ist
fn update_agent_toml(text: &str, listen: &str, gpus: Option<&[u32]>) -> (String, bool) {
    let mut done = false;
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        if !done && line.trim_start().starts_with("listen") && line.contains('=') {
            lines.push(format!("listen = {}", q(listen)));
            done = true;
        } else {
            lines.push(line.to_string());
        }
    }
    if !done {
        lines.insert(0, format!("listen = {}", q(listen)));
    }
    let mut out = lines.join("\n");
    let mut memory_kept = true;
    if let Some(gpus) = gpus {
        if text.lines().any(|l| l.trim() == "[memory]") {
            memory_kept = false;
        } else {
            let list: Vec<String> = gpus.iter().map(u32::to_string).collect();
            out = format!(
                "{}\n\n{}\n[memory]\ngpus = [{}]",
                out.trim_end(),
                l!(
                    "# Von „omega-agent init“: nur diese Karten zählen",
                    "# From \"omega-agent init\": only these cards count"
                ),
                list.join(", ")
            );
        }
    }
    out.push('\n');
    (out, memory_kept)
}

fn write_file(
    path: &Path,
    text: &str,
    in_place: bool,
    mode: u32,
    group: Option<&str>,
    ask: &mut Ask,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() {
        if in_place {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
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
    if in_place && let Some(group) = group {
        let gid = group_id(group)
            .with_context(|| l!("Gruppe {group} fehlt", "group {group} is missing"))?;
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

pub async fn run(args: InitArgs) -> Result<()> {
    let mut ask = Ask::new(&args)?;
    setup(&args, &mut ask, Env::system()).await
}

/// Der Ablauf nach dem Einlesen der Schalter: Fragen, Prüfung, Schreiben
async fn setup(args: &InitArgs, ask: &mut Ask, env: Env) -> Result<()> {
    let (root, package) = (env.root, env.package);
    println!(
        "{}\n",
        l!(
            "Omega Agent – Einrichtung eines weiteren Rechners",
            "Omega Agent – setting up an additional machine"
        )
    );
    if Path::new("/usr/bin/omega-proxy").exists() || Path::new("/etc/omega/config.toml").exists() {
        println!(
            "{}\n",
            l!(
                "Hinweis: Auf diesem Rechner ist auch der Proxy installiert. Dann richtet \
                 „sudo omega-proxy init“ Proxy und Agenten zusammen ein.",
                "Note: the proxy is installed on this machine too. Then \"sudo omega-proxy init\" \
                 sets up proxy and agent together."
            )
        );
    }
    let (out_dir, in_place) = match (&args.output, root, package) {
        (Some(dir), _, _) => (dir.clone(), false),
        (None, true, true) => (PathBuf::from(ETC), true),
        (None, true, false) => {
            println!(
                "{}\n",
                l!(
                    "Das Debian-Paket omega-agent ist nicht installiert; die Dateien kommen ins aktuelle Verzeichnis.",
                    "The Debian package omega-agent is not installed; the files go into the current directory."
                )
            );
            (std::env::current_dir()?, false)
        }
        (None, false, _) => {
            println!(
                "{}",
                l!(
                    "Hinweis: omega-agent init läuft ohne Root-Rechte. Mit „sudo omega-agent init“ \
                     schreibt es gleich nach {ETC}. Ohne landen die Dateien in diesem Verzeichnis, und \
                     am Ende stehen die Befehle, um sie an die richtige Stelle zu bringen.",
                    "Note: omega-agent init is running without root privileges. With \"sudo omega-agent \
                     init\" it writes directly to {ETC}. Without, the files end up in this directory, \
                     and at the end you get the commands to move them to the right place."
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
            (std::env::current_dir()?, false)
        }
    };

    // Token: aus agent.env, sonst neu
    let agent_env = &env.agent_env;
    let (token, token_new) = match std::fs::read_to_string(agent_env) {
        Ok(text) => match parse_agent_env(&text) {
            Some(t) => (t, false),
            None => (random_token()?, true),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (random_token()?, true),
        Err(_) => {
            println!(
                "{}",
                l!(
                    "{agent_env} ist ohne Root-Rechte nicht lesbar; das Token steht nachher als Platzhalter da.",
                    "{agent_env} is not readable without root privileges; the token appears as a placeholder."
                )
            );
            (TOKEN_PLACEHOLDER.to_string(), false)
        }
    };

    // Speicher und Karten, wie der Agent sie melden würde
    let found = match env.memory {
        Some(m) => m,
        None => memory::read(memory::Source::Auto, None).await,
    };
    let mut gpus = None;
    match &found {
        Ok(m) => {
            println!(
                "{}",
                l!(
                    "Speicher aus {}: {} MB",
                    "memory from {}: {} MB",
                    m.source,
                    m.total_mb
                )
            );
            for g in &m.gpus {
                println!(
                    "  {}",
                    l!(
                        "Karte {} ({}): {} MB",
                        "card {} ({}): {} MB",
                        g.index,
                        g.name,
                        g.total_mb
                    )
                );
            }
            println!();
            if m.gpus.len() > 1 {
                let all: Vec<String> = m.gpus.iter().map(|g| g.index.to_string()).collect();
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
                            Ok(p)
                                if !p.is_empty()
                                    && p.iter().all(|i| all.contains(&i.to_string())) =>
                            {
                                Ok(p.iter().map(u32::to_string).collect::<Vec<_>>().join(","))
                            }
                            _ => Err(l!("Nummern aus {}", "numbers from {}", all.join(", "))),
                        }
                    },
                )?;
                let picked: Vec<u32> = answer.split(',').filter_map(|s| s.parse().ok()).collect();
                if picked.len() < m.gpus.len() {
                    gpus = Some(picked);
                }
            }
        }
        Err(e) => println!(
            "{}\n",
            l!("Speicher nicht lesbar: {e:#}", "memory not readable: {e:#}")
        ),
    }

    let host = &env.host;
    let name = ask.text(
        "name",
        &l!(
            "Name des Rechners beim Proxy",
            "name of the machine at the proxy"
        ),
        Some(host.split('.').next().unwrap_or("gpu2")),
        |v| {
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
        },
    )?;
    let address = ask.text(
        "adresse",
        &l!(
            "Unter welchem Namen oder welcher Adresse erreicht der Proxy diesen Rechner?",
            "Under which name or address does the proxy reach this machine?"
        ),
        Some(host),
        |v| {
            if v.is_empty() || v.contains(['/', ' ']) {
                Err(l!(
                    "ein Rechnername oder eine IP-Adresse, ohne http://",
                    "a host name or an IP address, without http://"
                ))
            } else {
                Ok(v.to_string())
            }
        },
    )?;
    let port = ask.text(
        "port",
        &l!("Port des Agenten", "port of the agent"),
        Some("9100"),
        |v| {
            v.parse::<u16>()
                .map(|p| p.to_string())
                .map_err(|_| l!("eine Portnummer", "a port number"))
        },
    )?;
    let listen = format!("0.0.0.0:{port}");
    let proxy_ip = ask.text(
        "proxy_adresse",
        &l!(
            "Adresse des Proxys, für die Firewall-Regel (leer: später)",
            "address of the proxy, for the firewall rule (empty: later)"
        ),
        Some(""),
        |v| Ok(v.to_string()),
    )?;

    // Engines auf diesem Rechner
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let ollama_here = http
        .get(format!("{}/api/tags", env.ollama_url))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .is_ok();
    let ollama = ask.yes_no(
        "ollama",
        &if ollama_here {
            l!(
                "Ollama läuft hier. Soll der Proxy es nutzen?",
                "Ollama is running here. Should the proxy use it?"
            )
        } else {
            l!(
                "Ollama läuft gerade nicht. Trotzdem beim Proxy eintragen?",
                "Ollama is not running right now. Enter it at the proxy anyway?"
            )
        },
        ollama_here,
    )?;

    // Schreiben
    let (agent_toml, write_env) = if in_place || package {
        let base = std::fs::read_to_string(&env.agent_toml)
            .unwrap_or_else(|_| "log_dir = \"/var/log/omega-agent\"\n".to_string());
        (
            update_agent_toml(&base, &listen, gpus.as_deref()),
            token_new,
        )
    } else {
        // Ohne Paket: eigene Datei mit Token, Logs im Verzeichnis
        let mut text = format!(
            "{}\nlisten = {}\ntoken = {}\nlog_dir = \"logs\"\n",
            l!(
                "# Erzeugt mit „omega-agent init“. Alle Einstellungen: agent.example.de.toml",
                "# Created by \"omega-agent init\". All settings: agent.example.toml"
            ),
            q(&listen),
            q(&token)
        );
        if let Some(g) = &gpus {
            let list: Vec<String> = g.iter().map(u32::to_string).collect();
            text.push_str(&format!("\n[memory]\ngpus = [{}]\n", list.join(", ")));
        }
        ((text, true), false)
    };
    let (agent_toml, memory_written) = agent_toml;
    // Prüfen wie beim Start des Agenten
    let mut check = agent_toml.clone();
    if !check.lines().any(|l| l.trim_start().starts_with("token")) {
        check = format!("token = \"pruefung\"\n{check}");
    }
    toml::from_str::<crate::Config>(&check).with_context(|| {
        l!(
            "die erzeugte agent.toml ist ungültig",
            "the generated agent.toml is invalid"
        )
    })?;

    println!();
    if !ask.yes_no(
        "schreiben",
        &l!("Dateien schreiben?", "Write the files?"),
        true,
    )? {
        println!("{}", l!("Nichts geschrieben.", "Nothing written."));
        return Ok(());
    }
    std::fs::create_dir_all(&out_dir)?;
    let secret_mode = if in_place { 0o640 } else { 0o600 };
    let toml_mode = if in_place || package { 0o644 } else { 0o600 };
    write_file(
        &out_dir.join("agent.toml"),
        &agent_toml,
        in_place,
        toml_mode,
        None,
        ask,
    )?;
    if write_env {
        write_file(
            &out_dir.join("agent.env"),
            &format!("OMEGA_AGENT_TOKEN={token}\n"),
            in_place,
            secret_mode,
            Some("omega-agent"),
            ask,
        )?;
    }
    if !memory_written {
        println!(
            "  {}",
            l!(
                "agent.toml hat schon einen Abschnitt [memory]; dort gpus = {:?} selbst setzen",
                "agent.toml already has a section [memory]; set gpus = {:?} there yourself",
                gpus.unwrap_or_default()
            )
        );
    }

    // Nächste Schritte
    let mut steps = Vec::new();
    if !in_place && package {
        let here = std::env::current_dir().is_ok_and(|d| d == out_dir);
        let dir = if here {
            String::new()
        } else {
            format!("{}/", out_dir.display())
        };
        let mut cmds = vec![format!(
            "sudo install -o root -g root -m 0644 {dir}agent.toml {AGENT_TOML}"
        )];
        let mut files = vec![format!("{dir}agent.toml")];
        if write_env {
            cmds.push(format!(
                "sudo install -o root -g omega-agent -m 0640 {dir}agent.env {AGENT_ENV}"
            ));
            files.push(format!("{dir}agent.env"));
        }
        cmds.push(format!("rm {}", files.join(" ")));
        steps.push(l!(
            "Dateien an ihren Platz bringen:\n     {}",
            "Move the files into place:\n     {}",
            cmds.join("\n     ")
        ));
    }
    if in_place || package {
        steps.push(l!(
            "Agent starten (läuft er schon: restart statt enable --now):\n     sudo systemctl enable --now omega-agent",
            "Start the agent (if it is already running: restart instead of enable --now):\n     sudo systemctl enable --now omega-agent"
        ));
    } else {
        steps.push(l!(
            "Agent starten: omega-agent -c {}/agent.toml",
            "Start the agent: omega-agent -c {}/agent.toml",
            out_dir.display()
        ));
    }
    let token_shown = if token == TOKEN_PLACEHOLDER {
        l!("…Token aus {AGENT_ENV}…", "…token from {AGENT_ENV}…")
    } else {
        token.clone()
    };
    let mut node = format!(
        "[[nodes]]\n     name = {}\n     agent = {{ url = {}, token = {} }}",
        q(&name),
        q(&format!("http://{address}:{port}")),
        q(&token_shown)
    );
    if ollama {
        node.push_str(&format!(
            "\n     ollama = {{ url = {} }}",
            q(&format!("http://{address}:11434"))
        ));
    }
    steps.push(l!(
        "Beim Proxy in /etc/omega/config.toml eintragen (oder dort „sudo omega-proxy init“ erneut ausführen) und den Proxy neu starten:\n     {node}",
        "Enter at the proxy in /etc/omega/config.toml (or run \"sudo omega-proxy init\" there again) and restart the proxy:\n     {node}"
    ));
    let from = if proxy_ip.is_empty() {
        l!("die Adresse des Proxys", "the proxy's address")
    } else {
        proxy_ip.clone()
    };
    let ports = if ollama {
        l!(
            "{port} (Agent) und 11434 (Ollama)",
            "{port} (agent) and 11434 (Ollama)"
        )
    } else {
        l!("{port} (Agent)", "{port} (agent)")
    };
    let mut firewall = l!(
        "Firewall: Port {ports} nur für {from} öffnen",
        "Firewall: open port {ports} only for {from}"
    );
    if !proxy_ip.is_empty() {
        firewall.push_str(&format!(
            "{}:\n     sudo ufw allow from {proxy_ip} to any port {port} proto tcp{}",
            l!(", etwa mit ufw", ", for example with ufw"),
            if ollama {
                format!("\n     sudo ufw allow from {proxy_ip} to any port 11434 proto tcp")
            } else {
                String::new()
            }
        ));
    }
    if ollama {
        steps.push(l!(
            "Ollama muss für den Proxy im Netz lauschen (OLLAMA_HOST=0.0.0.0:11434). Es prüft \
             selbst keine Keys: Ohne Firewall ginge jede Anfrage an Kontingenten und Zeitplan vorbei.",
            "Ollama must listen on the network for the proxy (OLLAMA_HOST=0.0.0.0:11434). It checks \
             no keys itself: without a firewall every request would bypass quotas and schedule."
        ));
    }
    steps.push(firewall);
    println!("\n{}", l!("Nächste Schritte:", "Next steps:"));
    for (i, s) in steps.iter().enumerate() {
        println!("  {}. {s}", i + 1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_agent_toml_is_updated_in_place() {
        let text = include_str!("../../packaging/agent/agent.toml");
        let (new, memory) = update_agent_toml(text, "0.0.0.0:9100", Some(&[1]));
        assert!(memory);
        assert!(new.contains("\nlisten = \"0.0.0.0:9100\"\n"));
        assert!(!new.contains("listen = \"127.0.0.1:9100\""));
        // Kommentare bleiben, das Ergebnis lädt wie beim Start des Agenten
        assert!(new.contains("# Output of the vLLM instances"));
        let config: crate::Config = toml::from_str(&format!("token = \"x\"\n{new}")).unwrap();
        assert_eq!(config.listen, "0.0.0.0:9100");
        assert_eq!(config.memory.gpus.as_deref(), Some(&[1u32][..]));
        // Ein zweites Mal bleibt [memory], wie es ist
        let (_, memory) = update_agent_toml(&new, "0.0.0.0:9100", Some(&[0]));
        assert!(!memory);
    }

    #[test]
    fn token_and_names() {
        assert_eq!(
            parse_agent_env("OMEGA_AGENT_TOKEN=abc\n").as_deref(),
            Some("abc")
        );
        let t = random_token().unwrap();
        assert_eq!(t.len(), 48);
        assert!(t.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(t, random_token().unwrap());
    }

    // ---------- Fragen mit vorgegebener Eingabe ----------

    /// Der Text in der Sprache der Tests: Die des Agenten kommt aus der Locale des Systems
    fn t<'a>(de: &'a str, en: &'a str) -> &'a str {
        if crate::lang::english() { en } else { de }
    }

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

    /// Ohne Terminal (Pipe, Ansible); stdin wird nie gelesen
    fn piped(args: &InitArgs) -> Ask {
        let mut ask = scripted(args, &[]);
        ask.interactive = false;
        ask
    }

    fn port(v: &str) -> Result<String, String> {
        v.parse::<u16>()
            .map(|p| p.to_string())
            .map_err(|_| "eine Portnummer".to_string())
    }

    #[test]
    fn set_accepts_german_and_english_keys() {
        let mut ask = piped(&args(
            &["cards=1", "adresse= gpu7.lan ", "write=n"],
            false,
            None,
        ));
        assert_eq!(
            ask.text("karten", "Karten", Some("0,1"), port).unwrap(),
            "1"
        );
        // Antworten aus --set werden gekürzt
        assert_eq!(
            ask.text("adresse", "Adresse", None, |v| Ok(v.to_string()))
                .unwrap(),
            "gpu7.lan"
        );
        assert!(!ask.yes_no("schreiben", "Schreiben?", true).unwrap());
        // Eine Antwort gilt nur für eine Frage
        let err = ask
            .yes_no("schreiben", "Schreiben?", true)
            .unwrap_err()
            .to_string();
        assert!(err.contains(t("--set schreiben=", "--set write=")), "{err}");
        // Ungültiges aus --set nennt den Schlüssel
        let mut ask = piped(&args(&["port=x"], false, None));
        let err = ask
            .text("port", "Port", Some("9100"), port)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "--set port: eine Portnummer");
        let err = Ask::new(&args(&["nur-name"], false, None)).err().unwrap();
        assert!(
            err.to_string()
                .contains(t("erwartet schlüssel=wert", "expected key=value")),
            "{err}"
        );
    }

    #[test]
    fn without_terminal_answers_come_from_set_or_yes() {
        let mut ask = piped(&args(&[], false, None));
        let err = ask
            .text("port", "Port", Some("9100"), port)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(t(
                "ohne Terminal: Antwort mit --set port=",
                "without a terminal: give the answer with --set port="
            )),
            "{err}"
        );
        let err = ask
            .text("name", "Name", None, port)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(t(
                "Angabe fehlt: --set name=",
                "answer missing: --set name="
            )),
            "{err}"
        );
        // Mit --yes gelten die Vorschläge, auch am Terminal
        let mut ask = scripted(&args(&[], true, None), &[]);
        assert_eq!(
            ask.text("port", "Port", Some("9100"), port).unwrap(),
            "9100"
        );
        assert!(ask.yes_no("schreiben", "Schreiben?", true).unwrap());
        assert!(!ask.yes_no("ollama", "Ollama?", false).unwrap());
        assert_eq!(
            ask.text("port", "Port", Some("x"), port)
                .unwrap_err()
                .to_string(),
            "port: eine Portnummer"
        );
    }

    #[test]
    fn terminal_asks_again_until_the_answer_is_valid() {
        let mut ask = scripted(
            &args(&[], false, None),
            &["x", "  ", "vielleicht", "Ja", "", "no", "Y", "0"],
        );
        // Ungültig, dann leer: der Vorschlag
        assert_eq!(
            ask.text("port", "Port", Some("9100"), port).unwrap(),
            "9100"
        );
        assert!(ask.yes_no("ollama", "Ollama?", false).unwrap());
        assert!(!ask.yes_no("ollama", "Ollama?", false).unwrap());
        assert!(!ask.yes_no("ollama", "Ollama?", true).unwrap());
        assert!(ask.yes_no("ollama", "Ollama?", false).unwrap());
        assert!(!ask.yes_no("ollama", "Ollama?", true).unwrap());
        let err = ask
            .text("port", "Port", Some("9100"), port)
            .unwrap_err()
            .to_string();
        assert_eq!(err, t("Eingabe beendet", "input ended"));
    }

    #[test]
    fn key_names_in_both_languages() {
        assert_eq!(canonical("cards"), "karten");
        assert_eq!(canonical("proxy_address"), "proxy_adresse");
        assert_eq!(canonical("name"), "name");
        assert_eq!(shown("karten"), t("karten", "cards"));
        assert_eq!(shown("port"), "port");
        assert_eq!(q("a\"b"), "'a\"b'");
        assert!(!hostname().is_empty());
        assert_eq!(parse_agent_env("# nichts\n"), None);
    }

    #[test]
    fn agent_toml_without_listen_gets_one_and_without_cards_stays() {
        let (new, memory) = update_agent_toml("log_dir = \"/x\"\n", "0.0.0.0:9300", None);
        assert!(memory);
        assert_eq!(new, "listen = \"0.0.0.0:9300\"\nlog_dir = \"/x\"\n");
        // Nur die oberste Zeile listen wird ersetzt
        let (new, _) = update_agent_toml(
            "listen = \"127.0.0.1:9100\"\n[[vllm]]\nlisten = \"x\"\n",
            "0.0.0.0:9100",
            None,
        );
        assert_eq!(new, "listen = \"0.0.0.0:9100\"\n[[vllm]]\nlisten = \"x\"\n");
    }

    // ---------- Ganze Einrichtung ----------

    /// Ollama-Attrappe: antwortet auf /api/tags
    async fn fake_ollama() -> String {
        use axum::{Json, Router, routing::get};
        let app = Router::new().route(
            "/api/tags",
            get(|| async { Json(serde_json::json!({ "models": [] })) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    /// Hier läuft nichts: Verbindungen werden sofort abgewiesen
    const NOTHING: &str = "http://127.0.0.1:1";

    fn two_cards() -> Result<memory::Memory> {
        let card = |index: u32, name: &str| memory::Gpu {
            index,
            name: name.into(),
            total_mb: 24576,
            used_mb: 100,
        };
        Ok(memory::Memory {
            total_mb: 49152,
            used_mb: 200,
            free_mb: None,
            source: "nvidia-smi",
            gpus: vec![card(0, "Karte A"), card(1, "Karte B")],
        })
    }

    /// Eigenes Verzeichnis mit agent.env (Token geheim-token)
    fn workdir() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("omega-agent-init-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("agent.env"),
            "OMEGA_AGENT_TOKEN=\"geheim-token\"\n",
        )
        .unwrap();
        dir
    }

    /// Ohne Root-Rechte und ohne Paket, zwei Karten, Ollama unter `ollama`
    fn test_env(dir: &Path, ollama: &str) -> Env {
        Env {
            root: false,
            package: false,
            agent_env: dir.join("agent.env").display().to_string(),
            agent_toml: dir.join("paket.toml").display().to_string(),
            ollama_url: ollama.into(),
            host: "gpu7.lan".into(),
            memory: Some(two_cards()),
        }
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// Lädt wie beim Start des Agenten
    fn loads(text: &str) -> crate::Config {
        toml::from_str(text).unwrap_or_else(|e| panic!("{e}\n{text}"))
    }

    fn is_token(t: &str) -> bool {
        t.len() == 48 && t.bytes().all(|b| b.is_ascii_hexdigit())
    }

    #[tokio::test]
    async fn without_package_writes_own_agent_toml_with_token_and_card() {
        let ollama = fake_ollama().await;
        let dir = workdir();
        let out = dir.join("agent1");
        let a = args(
            &["karten=1", "proxy_adresse=10.0.0.5", "name=gpu7"],
            true,
            Some(&out),
        );
        setup(&a, &mut piped(&a), test_env(&dir, &ollama))
            .await
            .unwrap();
        let text = read(&out.join("agent.toml"));
        let config = loads(&text);
        assert_eq!(config.listen, "0.0.0.0:9100");
        assert_eq!(config.token.as_deref(), Some("geheim-token"));
        assert_eq!(config.log_dir, Path::new("logs"));
        assert_eq!(config.memory.gpus.as_deref(), Some(&[1u32][..]));
        // Das Token steht darin: nur für den eigenen Benutzer; ohne Paket keine agent.env
        assert_eq!(mode(&out.join("agent.toml")), 0o600);
        assert!(!out.join("agent.env").exists());

        // Noch einmal: ersetzen nur mit Zustimmung
        let a = args(&["karten=1"], true, Some(&out));
        let err = setup(&a, &mut piped(&a), test_env(&dir, &ollama))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(t("nicht ersetzt; abgebrochen", "not replaced; aborted")),
            "{err}"
        );
        let a = args(&["ersetzen=j", "schreiben=j"], true, Some(&out));
        setup(&a, &mut piped(&a), test_env(&dir, &ollama))
            .await
            .unwrap();
        // Vorschlag: alle Karten, also kein [memory]
        let config = loads(&read(&out.join("agent.toml")));
        assert!(config.memory.gpus.is_none());

        // schreiben=n: nichts geschrieben
        let fresh = dir.join("nichts");
        let a = args(&["schreiben=n"], true, Some(&fresh));
        setup(&a, &mut piped(&a), test_env(&dir, &ollama))
            .await
            .unwrap();
        assert!(!fresh.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn token_unreadable_or_missing() {
        let dir = workdir();
        // Ein Verzeichnis statt agent.env: nicht lesbar, auch für root
        let mut env = test_env(&dir, NOTHING);
        env.agent_env = dir.display().to_string();
        let out = dir.join("platzhalter");
        let a = args(&["karten=0,1", "port=9300"], true, Some(&out));
        setup(&a, &mut piped(&a), env).await.unwrap();
        let config = loads(&read(&out.join("agent.toml")));
        assert_eq!(config.token.as_deref(), Some(TOKEN_PLACEHOLDER));
        assert_eq!(config.listen, "0.0.0.0:9300");

        // Ohne agent.env (oder ohne Token darin): ein neues Token
        for content in [None, Some("# leer\n")] {
            match content {
                Some(c) => std::fs::write(dir.join("agent.env"), c).unwrap(),
                None => {
                    let _ = std::fs::remove_file(dir.join("agent.env"));
                }
            }
            let out = dir.join(format!("neu-{}", content.is_some()));
            let a = args(&["karten=0"], true, Some(&out));
            setup(&a, &mut piped(&a), test_env(&dir, NOTHING))
                .await
                .unwrap();
            let config = loads(&read(&out.join("agent.toml")));
            assert!(is_token(config.token.as_deref().unwrap()));
            assert!(!out.join("agent.env").exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn invalid_answers_without_terminal_abort() {
        let dir = workdir();
        let out = dir.join("f");
        let fail = |set: &'static [&'static str], yes: bool| {
            let a = args(set, yes, Some(&out));
            let env = test_env(&dir, NOTHING);
            async move {
                setup(&a, &mut piped(&a), env)
                    .await
                    .unwrap_err()
                    .to_string()
            }
        };
        let err = fail(&["karten=0", "port=x"], true).await;
        assert_eq!(
            err,
            format!("--set port: {}", t("eine Portnummer", "a port number"))
        );
        let err = fail(&["karten=7"], true).await;
        assert!(
            err.starts_with(&format!("--set {}:", t("karten", "cards"))),
            "{err}"
        );
        let err = fail(&["address=gpu 9", "cards=0"], true).await;
        assert!(
            err.starts_with(&format!("--set {}:", t("adresse", "address"))),
            "{err}"
        );
        let err = fail(&["name=mein rechner", "cards=0"], true).await;
        assert!(err.starts_with("--set name:"), "{err}");
        let err = fail(&[], false).await;
        assert!(err.contains("--set "), "{err}");
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn without_root_and_without_output_it_asks_before_continuing() {
        let dir = workdir();
        let a = args(&["fortfahren=n"], false, None);
        let mut ask = piped(&a);
        setup(&a, &mut ask, test_env(&dir, NOTHING)).await.unwrap();
        assert!(ask.preset.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn package_agent_toml_is_adapted_and_new_token_goes_to_agent_env() {
        let dir = workdir();
        std::fs::remove_file(dir.join("agent.env")).unwrap();
        std::fs::write(
            dir.join("paket.toml"),
            "# vom Paket\nlog_dir = \"/var/log/omega-agent\"\n\n[memory]\ngpus = [0]\n",
        )
        .unwrap();
        let mut env = test_env(&dir, NOTHING);
        env.package = true;
        let out = dir.join("paket");
        let a = args(&["karten=1", "port=9400"], true, Some(&out));
        setup(&a, &mut piped(&a), env).await.unwrap();
        let text = read(&out.join("agent.toml"));
        // listen ergänzt, [memory] des Pakets bleibt, das Token steht nicht darin
        assert!(
            text.starts_with("listen = \"0.0.0.0:9400\"\n# vom Paket\n"),
            "{text}"
        );
        assert!(!text.contains("token"), "{text}");
        assert!(
            text.contains("gpus = [0]") && !text.contains("gpus = [1]"),
            "{text}"
        );
        assert_eq!(mode(&out.join("agent.toml")), 0o644);
        let env_file = read(&out.join("agent.env"));
        let token = env_file
            .strip_prefix("OMEGA_AGENT_TOKEN=")
            .and_then(|t| t.strip_suffix('\n'))
            .unwrap();
        assert!(is_token(token), "{env_file}");
        assert_eq!(mode(&out.join("agent.env")), 0o600);

        // Vorhandenes Token: keine agent.env; listen ersetzt, Karte gesetzt
        std::fs::write(
            dir.join("agent.env"),
            "OMEGA_AGENT_TOKEN=\"geheim-token\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("paket.toml"),
            "listen = \"127.0.0.1:9100\"\nlog_dir = \"/var/log/omega-agent\"\n",
        )
        .unwrap();
        let mut env = test_env(&dir, NOTHING);
        env.package = true;
        let out = dir.join("paket2");
        let a = args(&["karten=0"], true, Some(&out));
        setup(&a, &mut piped(&a), env).await.unwrap();
        let text = read(&out.join("agent.toml"));
        assert_eq!(text.matches("listen").count(), 1, "{text}");
        let config = loads(&format!("token = \"x\"\n{text}"));
        assert_eq!(config.listen, "0.0.0.0:9100");
        assert_eq!(config.memory.gpus.as_deref(), Some(&[0u32][..]));
        assert!(!out.join("agent.env").exists());

        // Ohne agent.toml des Pakets: eine mit Vorgaben
        std::fs::remove_file(dir.join("paket.toml")).unwrap();
        let mut env = test_env(&dir, NOTHING);
        env.package = true;
        let out = dir.join("paket3");
        let a = args(&["karten=0,1"], true, Some(&out));
        setup(&a, &mut piped(&a), env).await.unwrap();
        assert_eq!(
            read(&out.join("agent.toml")),
            "listen = \"0.0.0.0:9100\"\nlog_dir = \"/var/log/omega-agent\"\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn without_readable_memory_or_with_one_card_there_is_nothing_to_choose() {
        let dir = workdir();
        let one_card = two_cards().map(|mut m| {
            m.gpus.truncate(1);
            m
        });
        for (i, memory) in [Err(anyhow::anyhow!("kein Speicher")), one_card]
            .into_iter()
            .enumerate()
        {
            let mut env = test_env(&dir, NOTHING);
            env.memory = Some(memory);
            let out = dir.join(format!("ohne-wahl-{i}"));
            // Genau sechs Antworten: Name, Adresse, Port, Proxy, Ollama, schreiben; eine Frage
            // nach den Karten ließe die letzte fehlen
            let a = args(&[], false, Some(&out));
            let mut ask = scripted(&a, &["", "", "", "", "", ""]);
            setup(&a, &mut ask, env).await.unwrap();
            assert!(ask.text("x", "x", None, port).is_err());
            let config = loads(&read(&out.join("agent.toml")));
            assert!(config.memory.gpus.is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn terminal_run_with_wrong_answers() {
        let dir = workdir();
        let out = dir.join("pty");
        let a = args(&[], false, Some(&out));
        let mut ask = scripted(
            &a,
            &[
                "7",
                "1", // Karten
                "ungültig name",
                "gpu9", // Name
                "http://x",
                "gpu9.lan", // Adresse
                "",         // Port
                "",         // Adresse des Proxys
                "x",
                "j", // Ollama trotzdem eintragen
                "",  // schreiben
            ],
        );
        setup(&a, &mut ask, test_env(&dir, NOTHING)).await.unwrap();
        let config = loads(&read(&out.join("agent.toml")));
        assert_eq!(config.memory.gpus.as_deref(), Some(&[1u32][..]));
        assert_eq!(config.listen, "0.0.0.0:9100");
        // Alle Antworten verbraucht
        assert!(ask.text("x", "x", None, port).is_err());

        // Eingabe endet mittendrin: Abbruch, nichts geschrieben
        let out = dir.join("eof");
        let a = args(&[], false, Some(&out));
        let mut ask = scripted(&a, &["1"]);
        let err = setup(&a, &mut ask, test_env(&dir, NOTHING))
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), t("Eingabe beendet", "input ended"));
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
