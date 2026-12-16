//! Startet und stoppt die vLLM-Instanzen dieses Rechners.
//!
//! Welche Instanzen es gibt und wie sie gestartet werden, steht in der Konfiguration des
//! Agenten. Der Proxy kann nur konfigurierte Instanzen beim Namen starten und stoppen,
//! aber keine eigenen Befehle ausführen lassen.

use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::model::ModelFacts;
use tokio::{
    process::{Child, Command},
    sync::Mutex,
};

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct InstanceConfig {
    /// Modellname, den Clients im Feld "model" senden (bei vLLM --served-model-name)
    pub name: String,
    pub port: u16,
    /// Speicher, den die Instanz belegt; vLLM reserviert ihn beim Start fest. Mit mehreren
    /// Karten zusammen; der Proxy rechnet je Karte mit dem gleichen Teil.
    pub memory_mb: u64,
    /// Karten der Instanz (Nummern wie bei nvidia-smi); der Agent setzt CUDA_VISIBLE_DEVICES und
    /// HIP_VISIBLE_DEVICES, sofern env sie nicht selbst setzt, und {gpus} im Befehl. Ohne Angabe
    /// prüft der Proxy nur den Speicher des ganzen Rechners.
    #[serde(default)]
    pub gpus: Vec<u32>,
    /// Startbefehl; {name}, {port} und {gpus} (etwa "0,1") werden ersetzt
    pub command: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Befehl zum Stoppen, z. B. für Container; sonst SIGTERM an die Prozessgruppe
    pub stop_command: Option<Vec<String>>,
    #[serde(default = "default_startup_timeout")]
    pub startup_timeout_secs: u64,
}

/// vLLM meldet sonst Nutzungsdaten an stats.vllm.ai, huggingface_hub an Hugging Face. Eigene
/// Werte aus env gehen vor. Modelle lädt vLLM weiterhin herunter; wer das nicht will, setzt
/// HF_HUB_OFFLINE=1 in env.
const NO_TELEMETRY: [(&str, &str); 3] = [
    ("VLLM_NO_USAGE_STATS", "1"),
    ("DO_NOT_TRACK", "1"),
    ("HF_HUB_DISABLE_TELEMETRY", "1"),
];

impl InstanceConfig {
    /// Ein Argument mit eingesetzten Platzhaltern {name}, {port} und {gpus}
    fn fill(&self, arg: &str) -> String {
        arg.replace("{name}", &self.name)
            .replace("{port}", &self.port.to_string())
            .replace("{gpus}", &self.gpu_list())
    }

    /// Karten als "0,1", wie CUDA_VISIBLE_DEVICES und docker --gpus device=… sie erwarten
    fn gpu_list(&self) -> String {
        self.gpus
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Umgebung des Startbefehls: env aus der Konfiguration, dazu die Karten und [`NO_TELEMETRY`]
    fn environment(&self) -> HashMap<String, String> {
        let mut env = self.env.clone();
        for (var, value) in NO_TELEMETRY {
            env.entry(var.to_string())
                .or_insert_with(|| value.to_string());
        }
        if !self.gpus.is_empty() {
            for var in ["CUDA_VISIBLE_DEVICES", "HIP_VISIBLE_DEVICES"] {
                env.entry(var.to_string())
                    .or_insert_with(|| self.gpu_list());
            }
        }
        env
    }
}

fn default_startup_timeout() -> u64 {
    900
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Stopped,
    Starting,
    Running,
    Stopping,
    Failed,
}

#[derive(Serialize)]
pub struct Status {
    pub name: String,
    pub port: u16,
    pub memory_mb: u64,
    /// Karten der Instanz; leer, wenn nicht eingestellt
    pub gpus: Vec<u32>,
    pub state: State,
    pub error: Option<String>,
    pub pid: Option<u32>,
    /// So lange darf der Start dauern; der Proxy wartet ebenso lange, bevor er ihn abbricht
    pub startup_timeout_secs: u64,
    /// Eckdaten des Modells, soweit seine config.json zu finden ist (siehe [`crate::model`])
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelFacts>,
}

struct Instance {
    cfg: InstanceConfig,
    state: State,
    error: Option<String>,
    child: Option<Child>,
    pid: Option<u32>,
    /// Zählt die Starts, damit eine alte Überwachung eine neue nicht stört
    generation: u64,
    /// Stoppbefehl nach Absturz oder Zeitlimit, der nebenher läuft. Solange er läuft, startet
    /// die Instanz nicht neu: er träfe sonst die neue.
    cleanup: Option<tokio::task::JoinHandle<bool>>,
    /// Eckdaten des Modells; gesucht, bis die config.json da ist (vLLM lädt sie beim ersten Start)
    facts: Option<ModelFacts>,
}

impl Instance {
    /// Der Stoppbefehl mit eingesetzten Platzhaltern, falls einer konfiguriert ist
    fn stop_command(&self) -> Option<Vec<String>> {
        let cmd: Vec<String> = self
            .cfg
            .stop_command
            .as_ref()?
            .iter()
            .map(|a| self.cfg.fill(a))
            .collect();
        (!cmd.is_empty()).then_some(cmd)
    }

    /// Startet den Stoppbefehl nebenher, falls einer konfiguriert ist und nicht schon einer läuft
    fn spawn_cleanup(&mut self) {
        if self.cleanup.as_ref().is_some_and(|c| !c.is_finished()) {
            return;
        }
        if let Some(cmd) = self.stop_command() {
            let name = self.cfg.name.clone();
            self.cleanup = Some(tokio::spawn(
                async move { run_stop_command(&name, &cmd).await },
            ));
        }
    }

    fn status(&self) -> Status {
        Status {
            name: self.cfg.name.clone(),
            port: self.cfg.port,
            memory_mb: self.cfg.memory_mb,
            gpus: self.cfg.gpus.clone(),
            state: self.state,
            error: self.error.clone(),
            pid: self.pid,
            startup_timeout_secs: self.cfg.startup_timeout_secs,
            model: self.facts.clone(),
        }
    }
}

pub struct Manager {
    instances: Vec<Arc<Mutex<Instance>>>,
    log_dir: PathBuf,
    http: reqwest::Client,
}

#[derive(Debug)]
pub enum Error {
    NotFound(String),
    Conflict(String),
    Internal(anyhow::Error),
}

/// In den Tests kurz, damit ein Prozess, der SIGTERM ignoriert, nicht eine halbe Minute braucht
const STOP_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 30 });
/// Größer wird das Log einer Instanz nicht; beim nächsten Start wird es zu `<name>.log.1`
const LOG_MAX_BYTES: u64 = if cfg!(test) { 1024 } else { 50 * 1024 * 1024 };
/// Nach SIGKILL braucht die Überwachung noch einen Moment, bis sie das Ende bemerkt
const KILL_TIMEOUT: Duration = Duration::from_secs(5);

/// Führt den Stoppbefehl aus, höchstens STOP_TIMEOUT lang. Er räumt auf, was das Ende des
/// Prozesses nicht mitnimmt: ein Container läuft weiter, wenn nur `docker run` stirbt.
async fn run_stop_command(name: &str, cmd: &[String]) -> bool {
    let run = Command::new(&cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(STOP_TIMEOUT, run).await {
        Ok(Ok(out)) if out.status.success() => true,
        Ok(Ok(out)) => {
            tracing::debug!(
                "{}",
                crate::l!(
                    "{name}: Stoppbefehl endete mit {}: {}",
                    "{name}: stop command ended with {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                )
            );
            false
        }
        Ok(Err(e)) => {
            tracing::warn!(
                "{}",
                crate::l!(
                    "{name}: Stoppbefehl gescheitert: {e}",
                    "{name}: stop command failed: {e}"
                )
            );
            false
        }
        Err(_) => {
            tracing::warn!(
                "{}",
                crate::l!(
                    "{name}: Stoppbefehl nach {} s abgebrochen",
                    "{name}: stop command aborted after {} s",
                    STOP_TIMEOUT.as_secs()
                )
            );
            false
        }
    }
}

/// Signal an die ganze Prozessgruppe, denn vLLM startet eigene Kindprozesse (EngineCore).
fn kill_group(pid: u32, signal: i32) {
    // SAFETY: kill() hat keine Vorbedingungen; eine negative PID adressiert die Gruppe.
    unsafe {
        libc::kill(-(pid as i32), signal);
    }
}

impl Manager {
    pub fn new(configs: Vec<InstanceConfig>, log_dir: PathBuf) -> Result<Arc<Self>> {
        for (i, a) in configs.iter().enumerate() {
            if a.command.is_empty() {
                bail!(crate::l!(
                    "vLLM-Instanz {}: command ist leer",
                    "vLLM instance {}: command is empty",
                    a.name
                ));
            }
            if configs[..i]
                .iter()
                .any(|b| b.name == a.name || b.port == a.port)
            {
                bail!(crate::l!(
                    "vLLM-Instanz {}: Name oder Port doppelt",
                    "vLLM instance {}: duplicate name or port",
                    a.name
                ));
            }
        }
        std::fs::create_dir_all(&log_dir).with_context(|| {
            crate::l!(
                "Log-Verzeichnis {} anlegen",
                "creating log directory {}",
                log_dir.display()
            )
        })?;
        let instances = configs
            .into_iter()
            .map(|cfg| {
                Arc::new(Mutex::new(Instance {
                    cfg,
                    state: State::Stopped,
                    error: None,
                    child: None,
                    pid: None,
                    generation: 0,
                    cleanup: None,
                    facts: None,
                }))
            })
            .collect();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            // Fragt nur die eigenen Instanzen auf 127.0.0.1: kein Proxy, keine Weiterleitung
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Arc::new(Self {
            instances,
            log_dir,
            http,
        }))
    }

    /// Beim Start des Agenten: Container einer früheren Laufzeit (Absturz, SIGKILL) gehören
    /// nicht zur cgroup des Dienstes und laufen sonst weiter; ihr Port blockierte jeden Start.
    pub async fn clean_up(&self) {
        let mut stops = Vec::new();
        for inst in &self.instances {
            let i = inst.lock().await;
            if let Some(cmd) = i.stop_command() {
                stops.push((i.cfg.name.clone(), cmd));
            }
        }
        let mut runs = tokio::task::JoinSet::new();
        for (name, cmd) in stops {
            runs.spawn(async move {
                if run_stop_command(&name, &cmd).await {
                    tracing::info!(
                        "{}",
                        crate::l!(
                            "{name}: Überbleibsel einer früheren Laufzeit beendet",
                            "{name}: leftover from an earlier run stopped"
                        )
                    );
                }
            });
        }
        runs.join_all().await;
    }

    async fn get(&self, name: &str) -> Result<Arc<Mutex<Instance>>, Error> {
        for inst in &self.instances {
            if inst.lock().await.cfg.name == name {
                return Ok(inst.clone());
            }
        }
        Err(Error::NotFound(crate::l!(
            "keine vLLM-Instanz {name}",
            "no vLLM instance {name}"
        )))
    }

    pub async fn list(&self) -> Vec<Status> {
        let mut list = Vec::new();
        for inst in &self.instances {
            let mut inst = inst.lock().await;
            if inst.facts.is_none() {
                let command: Vec<String> =
                    inst.cfg.command.iter().map(|a| inst.cfg.fill(a)).collect();
                inst.facts = crate::model::facts(&command, &inst.cfg.env);
            }
            list.push(inst.status());
        }
        list
    }

    fn log_path(&self, name: &str) -> PathBuf {
        let file: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.log_dir.join(format!("{file}.log"))
    }

    /// Letzte Zeilen des Logs, damit eine Fehlermeldung zeigt, woran der Start scheiterte
    fn log_tail(&self, name: &str) -> String {
        let read = || -> std::io::Result<String> {
            let mut f = std::fs::File::open(self.log_path(name))?;
            let len = f.metadata()?.len();
            f.seek(SeekFrom::Start(len.saturating_sub(4096)))?;
            let mut buf = Vec::new();
            f.read_to_end(&mut buf)?;
            let text = String::from_utf8_lossy(&buf);
            let lines: Vec<&str> = text.lines().collect();
            Ok(lines[lines.len().saturating_sub(10)..].join("\n"))
        };
        read().unwrap_or_default()
    }

    /// Startet eine Instanz. Kehrt sofort zurück; bereit ist sie, wenn der Zustand "running" ist.
    pub async fn start(self: &Arc<Self>, name: &str) -> Result<Status, Error> {
        let inst = self.get(name).await?;
        let mut i = inst.lock().await;
        match i.state {
            State::Starting | State::Running => return Ok(i.status()),
            State::Stopping => {
                return Err(Error::Conflict(crate::l!(
                    "{name} wird gerade gestoppt",
                    "{name} is being stopped"
                )));
            }
            State::Stopped | State::Failed => {}
        }
        if i.cleanup.as_ref().is_some_and(|c| !c.is_finished()) {
            return Err(Error::Conflict(crate::l!(
                "{name} wird noch aufgeräumt",
                "{name} is still being cleaned up"
            )));
        }
        i.cleanup = None;
        let port = i.cfg.port;
        let port_busy = || async move {
            tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
        };
        if port_busy().await
            && let Some(cmd) = i.stop_command()
        {
            // Meist der Container eines früheren Laufs, dessen Stoppbefehl nicht durchkam. Ohne
            // die Sperre, damit Statusabfragen nicht so lange warten; Stopping hält andere Starts ab.
            let before = i.state;
            i.state = State::Stopping;
            drop(i);
            tracing::info!(
                "{}",
                crate::l!(
                    "{name}: Port {port} belegt, führe den Stoppbefehl erneut aus",
                    "{name}: port {port} in use, running the stop command again"
                )
            );
            run_stop_command(name, &cmd).await;
            i = inst.lock().await;
            if i.state == State::Stopping {
                i.state = before;
            }
        }
        // Sonst hielte die Überwachung einen fremden Dienst auf dem Port für die Instanz.
        if port_busy().await {
            return Err(Error::Conflict(crate::l!(
                "Port {port} ist bereits belegt",
                "port {port} is already in use"
            )));
        }

        let args: Vec<String> = i.cfg.command.iter().map(|a| i.cfg.fill(a)).collect();
        let log_path = self.log_path(name);
        // Start- und Absturzschleifen ließen das Log sonst unbegrenzt wachsen
        if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
            let _ = std::fs::rename(&log_path, log_path.with_extension("log.1"));
        }
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| Error::Internal(e.into()))?;
        let _ = writeln!(log, "=== omega-agent: Start {} ===", args.join(" "));
        let stderr = log.try_clone().map_err(|e| Error::Internal(e.into()))?;

        let spawned = Command::new(&args[0])
            .args(&args[1..])
            .envs(i.cfg.environment())
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(stderr)
            .process_group(0)
            .kill_on_drop(true)
            .spawn();
        let child = match spawned {
            Ok(child) => child,
            Err(e) => {
                i.state = State::Failed;
                i.error = Some(crate::l!(
                    "{} lässt sich nicht starten: {e}",
                    "{} cannot be started: {e}",
                    args[0]
                ));
                tracing::error!("{name}: {}", i.error.as_deref().unwrap_or_default());
                return Ok(i.status());
            }
        };
        tracing::info!(
            "{}",
            crate::l!(
                "{name}: gestartet (PID {:?})",
                "{name}: started (PID {:?})",
                child.id()
            )
        );
        i.pid = child.id();
        i.child = Some(child);
        i.state = State::Starting;
        i.error = None;
        i.generation += 1;
        let generation = i.generation;
        let status = i.status();
        drop(i);

        tokio::spawn(self.clone().monitor(inst, generation));
        Ok(status)
    }

    /// Überwacht eine gestartete Instanz: Bereitschaft über /health, Ende des Prozesses.
    async fn monitor(self: Arc<Self>, inst: Arc<Mutex<Instance>>, generation: u64) {
        let started = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let mut i = inst.lock().await;
            if i.generation != generation {
                return;
            }
            let name = i.cfg.name.clone();

            let exited = match i.child.as_mut().map(Child::try_wait) {
                Some(Ok(Some(status))) => Some(status.to_string()),
                Some(Err(e)) => Some(e.to_string()),
                Some(Ok(None)) => None,
                None => Some(crate::l!("kein Prozess", "no process")),
            };
            if let Some(exit) = exited {
                // Zurückgebliebene Kindprozesse mitbeenden
                if let Some(pid) = i.pid.take() {
                    kill_group(pid, libc::SIGKILL);
                }
                // Was nicht zur Prozessgruppe gehört (Container), räumt der Stoppbefehl ab;
                // beim Stoppen hat stop() ihn schon ausgeführt
                if i.state != State::Stopping {
                    i.spawn_cleanup();
                }
                i.child = None;
                match i.state {
                    State::Stopping => {
                        i.state = State::Stopped;
                        tracing::info!("{}", crate::l!("{name}: gestoppt", "{name}: stopped"));
                    }
                    State::Failed => {}
                    _ => {
                        i.state = State::Failed;
                        // Die letzten Log-Zeilen gehören ins Journal und in die Log-Datei; der
                        // Proxy gibt sie nicht an seine Clients weiter.
                        let tail = self.log_tail(&name);
                        i.error = Some(crate::l!(
                            "Prozess beendet ({exit}):\n{tail}",
                            "process ended ({exit}):\n{tail}"
                        ));
                        tracing::error!(
                            "{}",
                            crate::l!(
                                "{name}: Prozess unerwartet beendet ({exit}):\n{tail}",
                                "{name}: process ended unexpectedly ({exit}):\n{tail}"
                            )
                        );
                    }
                }
                return;
            }

            if i.state == State::Starting {
                let url = format!("http://127.0.0.1:{}/health", i.cfg.port);
                let timeout = Duration::from_secs(i.cfg.startup_timeout_secs);
                drop(i);
                let healthy = self
                    .http
                    .get(&url)
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success());
                let mut i = inst.lock().await;
                if i.generation != generation || i.state != State::Starting {
                    continue;
                }
                if healthy {
                    i.state = State::Running;
                    tracing::info!(
                        "{}",
                        crate::l!(
                            "{name}: bereit nach {:.1} s",
                            "{name}: ready after {:.1} s",
                            started.elapsed().as_secs_f64()
                        )
                    );
                } else if started.elapsed() > timeout {
                    i.state = State::Failed;
                    let tail = self.log_tail(&name);
                    i.error = Some(crate::l!(
                        "nicht bereit nach {} s:\n{tail}",
                        "not ready after {} s:\n{tail}",
                        timeout.as_secs()
                    ));
                    tracing::error!(
                        "{}",
                        crate::l!(
                            "{name}: nicht bereit nach {} s:\n{tail}",
                            "{name}: not ready after {} s:\n{tail}",
                            timeout.as_secs()
                        )
                    );
                    tracing::warn!(
                        "{}",
                        crate::l!(
                            "{name}: Start dauert zu lange, wird beendet",
                            "{name}: start takes too long, stopping"
                        )
                    );
                    if let Some(pid) = i.pid {
                        kill_group(pid, libc::SIGKILL);
                    }
                    i.spawn_cleanup();
                }
            }
        }
    }

    /// Stoppt eine Instanz und wartet, bis der Prozess beendet ist.
    pub async fn stop(&self, name: &str) -> Result<Status, Error> {
        let inst = self.get(name).await?;
        let mut i = inst.lock().await;
        if i.child.is_none() {
            // Nach Absturz oder Zeitlimit lief der Stoppbefehl nur nebenher; kam er nicht durch,
            // läuft der Container noch. Ein zweiter Versuch schadet nicht.
            if i.state == State::Failed
                && let Some(cmd) = i.stop_command()
            {
                let pending = i.cleanup.take();
                i.state = State::Stopping;
                drop(i);
                if let Some(pending) = pending {
                    let _ = pending.await;
                }
                run_stop_command(name, &cmd).await;
                i = inst.lock().await;
            }
            i.state = State::Stopped;
            i.error = None;
            return Ok(i.status());
        }
        i.state = State::Stopping;
        let pid = i.pid;
        let stop_command = i.stop_command();
        drop(i);

        tracing::info!("{}", crate::l!("{name}: stoppe", "{name}: stopping"));
        match (stop_command, pid) {
            (Some(cmd), _) => {
                run_stop_command(name, &cmd).await;
            }
            (_, Some(pid)) => kill_group(pid, libc::SIGTERM),
            _ => {}
        }

        // Die Überwachung bemerkt das Ende des Prozesses; bei Bedarf hart nachhelfen.
        let mut deadline = Instant::now() + STOP_TIMEOUT;
        let mut killed = false;
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let i = inst.lock().await;
            if i.child.is_none() {
                return Ok(i.status());
            }
            if Instant::now() > deadline {
                if killed {
                    return Err(Error::Internal(anyhow::anyhow!(crate::l!(
                        "{name} lässt sich nicht beenden",
                        "{name} cannot be stopped"
                    ))));
                }
                tracing::warn!(
                    "{}",
                    crate::l!(
                        "{name}: reagiert nicht auf SIGTERM, sende SIGKILL",
                        "{name}: does not respond to SIGTERM, sending SIGKILL"
                    )
                );
                if let Some(pid) = i.pid {
                    kill_group(pid, libc::SIGKILL);
                }
                killed = true;
                deadline = Instant::now() + KILL_TIMEOUT;
            }
        }
    }

    /// Beim Beenden des Agenten sollen keine verwaisten Instanzen Speicher belegen.
    pub async fn stop_all(&self) {
        let mut names = Vec::new();
        for inst in &self.instances {
            let i = inst.lock().await;
            if i.child.is_some() {
                names.push(i.cfg.name.clone());
            }
        }
        for name in names {
            if let Err(e) = self.stop(&name).await {
                tracing::warn!("{name}: {e:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eigenes Log-Verzeichnis je Test, damit parallele Tests sich nicht stören
    fn log_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("omega-agent-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Fortlaufend unterhalb der Ports für ausgehende Verbindungen (Linux ab 32768, macOS ab
    /// 49152); sonst kann ein paralleler Test den Port belegen, bevor die Instanz startet.
    /// Geprüft wird wie im Agenten per connect: ein eigener Listener zur Probe läge kurz auch in
    /// Prozessen, die ein anderer Test gerade forkt.
    fn free_port() -> u16 {
        static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(23000);
        loop {
            let port = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert!(port < 24000, "kein freier Port");
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
                return port;
            }
        }
    }

    fn instance(name: &str, port: u16, command: &[&str]) -> InstanceConfig {
        InstanceConfig {
            name: name.into(),
            port,
            memory_mb: 1000,
            gpus: Vec::new(),
            command: command.iter().map(|s| s.to_string()).collect(),
            env: HashMap::new(),
            stop_command: None,
            startup_timeout_secs: 30,
        }
    }

    fn manager(test: &str, configs: Vec<InstanceConfig>) -> Arc<Manager> {
        Manager::new(configs, log_dir(test)).unwrap()
    }

    async fn status(m: &Manager, name: &str) -> Status {
        m.get(name).await.unwrap().lock().await.status()
    }

    /// Wartet, bis die Instanz den Zustand erreicht (höchstens 15 s)
    async fn wait_for(m: &Manager, name: &str, want: State) -> Status {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let s = status(m, name).await;
            if s.state == want {
                return s;
            }
            assert!(
                Instant::now() < deadline,
                "{name}: {:?} statt {want:?}",
                s.state
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn alive(pid: u32) -> bool {
        // SAFETY: Signal 0 prüft nur, ob der Prozess existiert.
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    /// Ein beendeter Enkelprozess bleibt kurz als Zombie, bis init ihn abholt
    async fn gone(pid: u32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(pid) {
            if Instant::now() > deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        true
    }

    #[test]
    fn rejects_empty_command_and_duplicates() {
        let empty = instance("a", 9000, &[]);
        assert!(Manager::new(vec![empty], log_dir("empty")).is_err());
        let a = instance("a", 9000, &["true"]);
        let same_name = instance("a", 9001, &["true"]);
        let same_port = instance("b", 9000, &["true"]);
        assert!(Manager::new(vec![a.clone(), same_name], log_dir("dup-name")).is_err());
        assert!(Manager::new(vec![a.clone(), same_port], log_dir("dup-port")).is_err());
        assert!(Manager::new(vec![a, instance("b", 9001, &["true"])], log_dir("ok")).is_ok());
    }

    #[test]
    fn log_file_name_cannot_leave_log_dir() {
        let m = manager("log-path", vec![]);
        assert_eq!(
            m.log_path("../../etc/passwd").file_name().unwrap(),
            ".._.._etc_passwd.log"
        );
        assert_eq!(
            m.log_path("Qwen/Qwen3-8B-FP4").parent(),
            Some(m.log_dir.as_path())
        );
    }

    #[test]
    fn log_tail_keeps_last_ten_lines() {
        let m = manager("log-tail", vec![]);
        let lines: Vec<String> = (1..=25).map(|n| format!("Zeile {n}")).collect();
        std::fs::write(m.log_path("x"), lines.join("\n")).unwrap();
        assert_eq!(m.log_tail("x"), lines[15..].join("\n"));
        assert_eq!(m.log_tail("gibt-es-nicht"), "");
    }

    #[tokio::test]
    async fn unknown_instance_is_not_found() {
        let m = manager("unknown", vec![]);
        assert!(matches!(m.start("x").await, Err(Error::NotFound(_))));
        assert!(matches!(m.stop("x").await, Err(Error::NotFound(_))));
    }

    #[tokio::test]
    async fn missing_binary_fails_without_process() {
        let m = manager(
            "missing",
            vec![instance("m", free_port(), &["/gibt/es/nicht"])],
        );
        let s = m.start("m").await.unwrap();
        assert_eq!(s.state, State::Failed);
        let error = s.error.unwrap();
        // Je nach Sprache des Systems
        assert!(error.contains("lässt sich nicht starten") || error.contains("cannot be started"));
        assert_eq!(s.pid, None);
    }

    #[tokio::test]
    async fn occupied_port_is_a_conflict() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let m = manager("port", vec![instance("p", port, &["sleep", "30"])]);
        assert!(matches!(m.start("p").await, Err(Error::Conflict(_))));
        assert_eq!(status(&m, "p").await.state, State::Stopped);
    }

    #[tokio::test]
    async fn becomes_running_when_health_answers() {
        let logs = crate::test_log::capture();
        // Kleiner Server, der wie vLLM auf /health antwortet; {port} setzt der Agent ein
        let script = "import http.server, sys\n\
            class H(http.server.BaseHTTPRequestHandler):\n\
            \x20   def do_GET(self):\n\
            \x20       self.send_response(200 if self.path == '/health' else 404)\n\
            \x20       self.end_headers()\n\
            http.server.HTTPServer(('127.0.0.1', int(sys.argv[1])), H).serve_forever()\n";
        let m = manager(
            "running",
            vec![instance(
                "r",
                free_port(),
                &["python3", "-c", script, "{port}"],
            )],
        );
        assert_eq!(m.start("r").await.unwrap().state, State::Starting);
        // Ein zweiter Start ändert nichts
        assert_eq!(m.start("r").await.unwrap().state, State::Starting);
        let pid = wait_for(&m, "r", State::Running).await.pid.unwrap();
        assert_eq!(m.stop("r").await.unwrap().state, State::Stopped);
        assert!(gone(pid).await);
        let text = logs.text();
        for de_en in [
            [
                format!("r: gestartet (PID Some({pid}))"),
                format!("r: started (PID Some({pid}))"),
            ],
            ["r: bereit nach".into(), "r: ready after".into()],
        ] {
            assert!(de_en.iter().any(|t| text.contains(t)), "{de_en:?}: {text}");
        }
    }

    #[tokio::test]
    async fn crash_is_failed_with_log_tail() {
        let logs = crate::test_log::capture();
        let m = manager(
            "crash",
            vec![instance(
                "c",
                free_port(),
                &["sh", "-c", "echo CUDA out of memory; exit 3"],
            )],
        );
        m.start("c").await.unwrap();
        let s = wait_for(&m, "c", State::Failed).await;
        assert!(s.error.unwrap().contains("CUDA out of memory"));
        assert_eq!(s.pid, None);
        // Auch im Journal steht, woran es lag
        let text = logs.text();
        assert!(
            text.contains("c: Prozess unerwartet beendet")
                || text.contains("c: process ended unexpectedly"),
            "{text}"
        );
        assert!(text.contains("CUDA out of memory"), "{text}");
        // Die nächste Anfrage startet sie neu
        assert_eq!(m.start("c").await.unwrap().state, State::Starting);
    }

    #[tokio::test]
    async fn startup_timeout_kills_instance() {
        let logs = crate::test_log::capture();
        let mut cfg = instance("t", free_port(), &["sleep", "30"]);
        cfg.startup_timeout_secs = 0;
        let m = manager("timeout", vec![cfg]);
        let pid = m.start("t").await.unwrap().pid.unwrap();
        let s = wait_for(&m, "t", State::Failed).await;
        let error = s.error.unwrap();
        assert!(error.contains("nicht bereit nach 0 s") || error.contains("not ready after 0 s"));
        // Die Überwachung räumt den Prozess ab
        let deadline = Instant::now() + Duration::from_secs(5);
        while status(&m, "t").await.pid.is_some() || alive(pid) {
            assert!(Instant::now() < deadline, "Prozess läuft noch");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let text = logs.text();
        assert!(
            text.contains("t: nicht bereit nach 0 s") || text.contains("t: not ready after 0 s"),
            "{text}"
        );
        assert!(
            text.contains("t: Start dauert zu lange") || text.contains("t: start takes too long"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn stop_ends_whole_process_group() {
        // Wie vLLM mit EngineCore: ein Kindprozess, den SIGTERM an den Elternprozess allein
        // nicht beenden würde
        let dir = log_dir("group");
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("child.pid");
        let script = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
        let cfg = instance("g", free_port(), &["sh", "-c", &script]);
        let m = Manager::new(vec![cfg], dir).unwrap();
        m.start("g").await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let child = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "Kindprozess nicht gestartet");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert!(alive(child));
        assert_eq!(m.stop("g").await.unwrap().state, State::Stopped);
        assert!(gone(child).await);
    }

    #[tokio::test]
    async fn stop_command_replaces_sigterm() {
        let dir = log_dir("stop-command");
        let marker = dir.join("gestoppt");
        let port = free_port();
        let mut cfg = instance("s", port, &["sleep", "47"]);
        // Wie `docker stop {name}`: der Befehl beendet den Prozess selbst
        cfg.stop_command = Some(vec![
            "sh".into(),
            "-c".into(),
            format!(
                "echo {{name}} {{port}} > {}; pkill -f '^sleep 47$'",
                marker.display()
            ),
        ]);
        let m = Manager::new(vec![cfg], dir).unwrap();
        m.start("s").await.unwrap();
        assert_eq!(m.stop("s").await.unwrap().state, State::Stopped);
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap().trim(),
            format!("s {port}")
        );
    }

    #[tokio::test]
    async fn stop_waits_for_sigkill_to_take_effect() {
        // Ignoriert SIGTERM; erst SIGKILL beendet die Gruppe, und das bemerkt die Überwachung
        // erst bei ihrer nächsten Runde
        let cfg = instance(
            "k",
            free_port(),
            &["sh", "-c", "trap '' TERM; while true; do sleep 1; done"],
        );
        let m = manager("sigkill", vec![cfg]);
        let pid = m.start("k").await.unwrap().pid.unwrap();
        // Erst wenn die Shell den trap gesetzt hat
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(m.stop("k").await.unwrap().state, State::Stopped);
        assert!(gone(pid).await);
    }

    /// Ein Stoppbefehl, der nur vermerkt, dass er lief
    fn marking_stop_command(cfg: &mut InstanceConfig, marker: &std::path::Path) {
        cfg.stop_command = Some(vec![
            "sh".into(),
            "-c".into(),
            format!("echo {{name}} >> {}", marker.display()),
        ]);
    }

    async fn wait_for_file(path: &std::path::Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(s) = std::fs::read_to_string(path) {
                return s;
            }
            assert!(Instant::now() < deadline, "{} fehlt", path.display());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn startup_timeout_runs_stop_command() {
        // Wie bei `docker run`: SIGKILL trifft nur den Client, der Container liefe weiter
        let dir = log_dir("timeout-stop");
        let marker = dir.join("gestoppt");
        let mut cfg = instance("t", free_port(), &["sleep", "30"]);
        cfg.startup_timeout_secs = 0;
        marking_stop_command(&mut cfg, &marker);
        let m = Manager::new(vec![cfg], dir).unwrap();
        m.start("t").await.unwrap();
        wait_for(&m, "t", State::Failed).await;
        assert_eq!(wait_for_file(&marker).await.trim(), "t");
    }

    #[tokio::test]
    async fn crash_runs_stop_command() {
        let dir = log_dir("crash-stop");
        let marker = dir.join("gestoppt");
        let mut cfg = instance("c", free_port(), &["sh", "-c", "exit 3"]);
        marking_stop_command(&mut cfg, &marker);
        let m = Manager::new(vec![cfg], dir).unwrap();
        m.start("c").await.unwrap();
        wait_for(&m, "c", State::Failed).await;
        assert_eq!(wait_for_file(&marker).await.trim(), "c");
    }

    #[tokio::test]
    async fn stop_after_crash_runs_stop_command_again() {
        let dir = log_dir("crash-stop-again");
        let marker = dir.join("gestoppt");
        let mut cfg = instance("c", free_port(), &["sh", "-c", "exit 3"]);
        marking_stop_command(&mut cfg, &marker);
        let m = Manager::new(vec![cfg], dir).unwrap();
        m.start("c").await.unwrap();
        wait_for(&m, "c", State::Failed).await;
        wait_for_file(&marker).await;
        // Der erste Versuch kann gescheitert sein; stop verlässt sich nicht darauf
        assert_eq!(m.stop("c").await.unwrap().state, State::Stopped);
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "c\nc\n");
    }

    #[tokio::test]
    async fn start_waits_for_running_cleanup() {
        let dir = log_dir("cleanup-running");
        let marker = dir.join("gestoppt");
        let mut cfg = instance("c", free_port(), &["sh", "-c", "exit 3"]);
        cfg.stop_command = Some(vec![
            "sh".into(),
            "-c".into(),
            format!("sleep 1; echo {{name}} >> {}", marker.display()),
        ]);
        let m = Manager::new(vec![cfg], dir).unwrap();
        m.start("c").await.unwrap();
        wait_for(&m, "c", State::Failed).await;
        assert!(matches!(m.start("c").await, Err(Error::Conflict(_))));
        wait_for_file(&marker).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(m.start("c").await.is_ok());
    }

    #[tokio::test]
    async fn busy_port_runs_stop_command() {
        let logs = crate::test_log::capture();
        let dir = log_dir("busy-port");
        let marker = dir.join("gestoppt");
        let port = free_port();
        let _occupied = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        let mut cfg = instance("c", port, &["sleep", "30"]);
        marking_stop_command(&mut cfg, &marker);
        let m = Manager::new(vec![cfg], dir).unwrap();
        // Der Stoppbefehl hilft hier nicht, der Port gehört einem Fremden
        assert!(matches!(m.start("c").await, Err(Error::Conflict(_))));
        assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "c");
        assert_eq!(status(&m, "c").await.state, State::Stopped);
        let text = logs.text();
        assert!(
            text.contains(&format!("c: Port {port} belegt"))
                || text.contains(&format!("c: port {port} in use")),
            "{text}"
        );
    }

    #[tokio::test]
    async fn large_log_is_rotated_on_start() {
        let dir = log_dir("log-rotation");
        let m = Manager::new(vec![instance("c", free_port(), &["true"])], dir.clone()).unwrap();
        std::fs::write(dir.join("c.log"), vec![b'x'; 2000]).unwrap();
        m.start("c").await.unwrap();
        assert_eq!(std::fs::metadata(dir.join("c.log.1")).unwrap().len(), 2000);
        assert!(std::fs::metadata(dir.join("c.log")).unwrap().len() < 1024);
    }

    #[tokio::test]
    async fn clean_up_runs_stop_commands() {
        let logs = crate::test_log::capture();
        let dir = log_dir("clean-up");
        let marker = dir.join("gestoppt");
        let mut a = instance("a", free_port(), &["true"]);
        marking_stop_command(&mut a, &marker);
        // Ohne Stoppbefehl gibt es nichts aufzuräumen
        let b = instance("b", free_port(), &["true"]);
        let m = Manager::new(vec![a, b], dir).unwrap();
        m.clean_up().await;
        assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "a");
        let text = logs.text();
        assert!(
            text.contains("a: Überbleibsel") || text.contains("a: leftover"),
            "{text}"
        );
        assert!(!text.contains("b: "), "{text}");
    }

    #[tokio::test]
    async fn failed_stop_command_is_reported() {
        let logs = crate::test_log::capture();
        let cmd = ["sh", "-c", "echo kein Container >&2; exit 1"].map(String::from);
        assert!(!run_stop_command("x", &cmd).await);
        let missing = ["/gibt/es/nicht".to_string()];
        assert!(!run_stop_command("y", &missing).await);
        let text = logs.text();
        assert!(
            text.contains("x: Stoppbefehl endete mit")
                || text.contains("x: stop command ended with"),
            "{text}"
        );
        assert!(text.contains("kein Container"), "{text}");
        assert!(
            text.contains("y: Stoppbefehl gescheitert") || text.contains("y: stop command failed"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn hanging_stop_command_is_aborted() {
        let logs = crate::test_log::capture();
        let started = Instant::now();
        let cmd = ["sleep", "30"].map(String::from);
        assert!(!run_stop_command("h", &cmd).await);
        // STOP_TIMEOUT, in den Tests 2 s
        let elapsed = started.elapsed();
        assert!(
            elapsed >= STOP_TIMEOUT && elapsed < STOP_TIMEOUT + Duration::from_secs(3),
            "{elapsed:?}"
        );
        let text = logs.text();
        assert!(
            text.contains("h: Stoppbefehl nach 2 s abgebrochen")
                || text.contains("h: stop command aborted after 2 s"),
            "{text}"
        );
    }

    #[test]
    fn log_dir_that_cannot_be_created_is_an_error() {
        let dir = log_dir("log-dir-file");
        std::fs::create_dir_all(&dir).unwrap();
        // Unterhalb einer Datei lässt sich kein Verzeichnis anlegen
        let file = dir.join("datei");
        std::fs::write(&file, "").unwrap();
        let err = format!(
            "{:#}",
            Manager::new(vec![], file.join("logs")).err().unwrap()
        );
        assert!(
            err.contains("Log-Verzeichnis") || err.contains("creating log directory"),
            "{err}"
        );
        assert!(err.contains("datei/logs"), "{err}");
    }

    #[tokio::test]
    async fn start_while_stopping_is_a_conflict() {
        let logs = crate::test_log::capture();
        let mut cfg = instance("s", free_port(), &["sleep", "30"]);
        // Ein Stoppbefehl, der nichts beendet: stop wartet und hilft dann mit SIGKILL nach
        cfg.stop_command = Some(vec!["sleep".into(), "1".into()]);
        let m = manager("start-while-stopping", vec![cfg]);
        let pid = m.start("s").await.unwrap().pid.unwrap();
        let stopping = tokio::spawn({
            let m = m.clone();
            async move { m.stop("s").await }
        });
        wait_for(&m, "s", State::Stopping).await;
        assert!(matches!(m.start("s").await, Err(Error::Conflict(_))));
        let s = stopping.await.unwrap().unwrap();
        assert_eq!(s.state, State::Stopped);
        assert!(gone(pid).await);
        let text = logs.text();
        assert!(
            text.contains("s: reagiert nicht auf SIGTERM") || text.contains("s: does not respond"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn cleanup_after_timeout_does_not_run_twice_while_running() {
        // Nach dem Zeitlimit startet der Stoppbefehl; bemerkt die Überwachung danach das Ende
        // des Prozesses, darf sie keinen zweiten danebenstellen
        let dir = log_dir("timeout-cleanup-once");
        let marker = dir.join("gestoppt");
        let mut cfg = instance("t", free_port(), &["sleep", "30"]);
        cfg.startup_timeout_secs = 0;
        cfg.stop_command = Some(vec![
            "sh".into(),
            "-c".into(),
            // Unter STOP_TIMEOUT (in den Tests 2 s), aber länger als eine Runde der Überwachung
            format!("sleep 1.5; echo {{name}} >> {}", marker.display()),
        ]);
        let m = Manager::new(vec![cfg], dir).unwrap();
        m.start("t").await.unwrap();
        wait_for(&m, "t", State::Failed).await;
        // Die Überwachung hat das Ende des Prozesses bemerkt
        let deadline = Instant::now() + Duration::from_secs(5);
        while status(&m, "t").await.pid.is_some() {
            assert!(Instant::now() < deadline, "Prozess läuft noch");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        wait_for_file(&marker).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "t\n");
    }

    /// Wie vLLM: antwortet auf /health mit 200; mit `delay` erst nach so vielen Sekunden und
    /// erst, nachdem es die Anfrage in der Datei `seen` vermerkt hat. SIGTERM ignoriert es.
    fn health_server(delay: f64, seen: &std::path::Path) -> String {
        format!(
            "import http.server, signal, sys, time\n\
            signal.signal(signal.SIGTERM, signal.SIG_IGN)\n\
            class H(http.server.BaseHTTPRequestHandler):\n\
            \x20   def do_GET(self):\n\
            \x20       open({seen:?}, 'a').write('health\\n')\n\
            \x20       time.sleep({delay})\n\
            \x20       self.send_response(200 if self.path == '/health' else 404)\n\
            \x20       self.end_headers()\n\
            http.server.HTTPServer(('127.0.0.1', int(sys.argv[1])), H).serve_forever()\n",
            seen = seen.display().to_string(),
        )
    }

    #[tokio::test]
    async fn stop_during_health_check_does_not_end_as_running() {
        // Die Antwort auf /health kommt erst, nachdem stop begonnen hat; sie darf die Instanz
        // nicht mehr auf "running" setzen, sonst endete das Stoppen als Absturz
        let dir = log_dir("stop-during-health");
        std::fs::create_dir_all(&dir).unwrap();
        let seen = dir.join("health");
        let script = health_server(1.0, &seen);
        let cfg = instance("h", free_port(), &["python3", "-c", &script, "{port}"]);
        let m = Manager::new(vec![cfg], dir).unwrap();
        m.start("h").await.unwrap();
        wait_for_file(&seen).await;
        let s = m.stop("h").await.unwrap();
        assert_eq!((s.state, s.error), (State::Stopped, None));
    }

    #[tokio::test]
    async fn restart_after_timeout_is_not_disturbed_by_the_old_monitor() {
        let dir = log_dir("restart-after-timeout");
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("erster-start");
        let seen = dir.join("health");
        // Der erste Start hängt, der zweite antwortet auf /health
        let script = format!(
            "if [ -e {first} ]; then exec python3 -c \"$0\" \"$1\"; else touch {first}; exec sleep 30; fi",
            first = first.display()
        );
        let server = health_server(0.0, &seen);
        let mut cfg = instance("r", free_port(), &["sh", "-c", &script, &server, "{port}"]);
        cfg.startup_timeout_secs = 1;
        let m = Manager::new(vec![cfg], dir).unwrap();
        let old = m.start("r").await.unwrap().pid.unwrap();
        wait_for(&m, "r", State::Failed).await;
        // Sofort neu starten, bevor die alte Überwachung ihre nächste Runde dreht
        let new = m.start("r").await.unwrap().pid.unwrap();
        assert_ne!(old, new);
        let s = wait_for(&m, "r", State::Running).await;
        assert_eq!(s.pid, Some(new));
        assert!(gone(old).await);
        // Die alte Überwachung hat sich beendet und lässt die neue Instanz in Ruhe
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let s = status(&m, "r").await;
        assert_eq!((s.state, s.pid), (State::Running, Some(new)));
        assert_eq!(m.stop("r").await.unwrap().state, State::Stopped);
    }

    #[tokio::test]
    async fn stop_after_crash_waits_for_the_running_cleanup() {
        let dir = log_dir("crash-pending-cleanup");
        let marker = dir.join("gestoppt");
        let mut cfg = instance("c", free_port(), &["sh", "-c", "exit 3"]);
        cfg.stop_command = Some(vec![
            "sh".into(),
            "-c".into(),
            format!("sleep 1; echo {{name}} >> {}", marker.display()),
        ]);
        let m = Manager::new(vec![cfg], dir).unwrap();
        m.start("c").await.unwrap();
        wait_for(&m, "c", State::Failed).await;
        // Der Stoppbefehl nach dem Absturz läuft noch; stop wartet ihn ab und führt ihn
        // danach selbst aus, nicht beide gleichzeitig
        let started = Instant::now();
        assert_eq!(m.stop("c").await.unwrap().state, State::Stopped);
        assert!(
            started.elapsed() >= Duration::from_millis(1500),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "c\nc\n");
    }

    #[tokio::test]
    async fn stop_without_process_clears_the_failure() {
        let dir = log_dir("stop-without-process");
        let marker = dir.join("gestoppt");
        // Nie gestartet: nichts zu tun, auch kein Stoppbefehl
        let mut idle = instance("i", free_port(), &["sleep", "30"]);
        marking_stop_command(&mut idle, &marker);
        // Start gescheitert, ohne Stoppbefehl: der Fehler verschwindet
        let plain = instance("p", free_port(), &["/gibt/es/nicht"]);
        // Start gescheitert, mit Stoppbefehl: er läuft einmal, ohne dass einer nebenher lief
        let mut cleaned = instance("c", free_port(), &["/gibt/es/nicht"]);
        marking_stop_command(&mut cleaned, &marker);
        let m = Manager::new(vec![idle, plain, cleaned], dir).unwrap();
        let s = m.stop("i").await.unwrap();
        assert_eq!((s.state, s.error), (State::Stopped, None));
        assert!(!marker.exists());
        for name in ["p", "c"] {
            assert_eq!(m.start(name).await.unwrap().state, State::Failed);
            let s = m.stop(name).await.unwrap();
            assert_eq!((s.state, s.error), (State::Stopped, None), "{name}");
        }
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "c\n");
    }

    #[tokio::test]
    async fn process_that_leaves_its_group_is_reported_as_not_stoppable() {
        // Ein Prozess, der in eine andere Prozessgruppe wechselt, entgeht SIGTERM und SIGKILL
        // an die Gruppe; stop_all gibt nach SIGKILL auf und meldet es
        let logs = crate::test_log::capture();
        let dir = log_dir("leaves-group");
        std::fs::create_dir_all(&dir).unwrap();
        let moved = dir.join("gewechselt");
        let script = format!(
            "import os, time\n\
            os.setpgid(0, os.getpgid(os.getppid()))\n\
            open({moved:?}, 'w').write('ja')\n\
            time.sleep(60)\n",
            moved = moved.display().to_string(),
        );
        let cfg = instance("e", free_port(), &["python3", "-c", &script]);
        let m = Manager::new(vec![cfg], dir).unwrap();
        let pid = m.start("e").await.unwrap().pid.unwrap();
        wait_for_file(&moved).await;
        m.stop_all().await;
        let still_running = alive(pid);
        // SAFETY: Der Prozess gehört diesem Test
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        assert!(still_running);
        assert_eq!(status(&m, "e").await.state, State::Stopping);
        let text = logs.text();
        assert!(
            text.contains("e: reagiert nicht auf SIGTERM") || text.contains("e: does not respond"),
            "{text}"
        );
        assert!(
            text.contains("e lässt sich nicht beenden") || text.contains("e cannot be stopped"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn stop_all_leaves_nothing_running() {
        let m = manager(
            "stop-all",
            vec![
                instance("a", free_port(), &["sleep", "30"]),
                instance("b", free_port(), &["sleep", "30"]),
            ],
        );
        let pa = m.start("a").await.unwrap().pid.unwrap();
        let pb = m.start("b").await.unwrap().pid.unwrap();
        m.stop_all().await;
        for s in m.list().await {
            assert_eq!(s.state, State::Stopped, "{}", s.name);
        }
        assert!(gone(pa).await && gone(pb).await);
    }

    #[test]
    fn gpus_fill_the_command_and_the_environment() {
        let mut cfg = instance(
            "qwen",
            8101,
            &[
                "docker",
                "run",
                "--gpus",
                "device={gpus}",
                "-p",
                "{port}",
                "{name}",
            ],
        );
        let env = cfg.environment();
        assert!(
            !env.contains_key("CUDA_VISIBLE_DEVICES") && !env.contains_key("HIP_VISIBLE_DEVICES"),
            "ohne Karten keine Kartenauswahl"
        );
        assert_eq!(cfg.fill("{gpus}"), "");
        cfg.gpus = vec![0, 2];
        let args: Vec<String> = cfg.command.iter().map(|a| cfg.fill(a)).collect();
        assert_eq!(
            args,
            [
                "docker",
                "run",
                "--gpus",
                "device=0,2",
                "-p",
                "8101",
                "qwen"
            ]
        );
        let env = cfg.environment();
        assert_eq!(env["CUDA_VISIBLE_DEVICES"], "0,2");
        assert_eq!(env["HIP_VISIBLE_DEVICES"], "0,2");
        // Eigene Werte aus env bleiben
        cfg.env
            .insert("CUDA_VISIBLE_DEVICES".into(), "GPU-uuid".into());
        assert_eq!(cfg.environment()["CUDA_VISIBLE_DEVICES"], "GPU-uuid");
    }

    #[test]
    fn vllm_starts_without_telemetry() {
        let mut cfg = instance("qwen", 8101, &["vllm", "serve"]);
        let env = cfg.environment();
        assert_eq!(env["VLLM_NO_USAGE_STATS"], "1");
        assert_eq!(env["DO_NOT_TRACK"], "1");
        assert_eq!(env["HF_HUB_DISABLE_TELEMETRY"], "1");
        // Eigene Werte aus env bleiben
        cfg.env.insert("DO_NOT_TRACK".into(), "0".into());
        assert_eq!(cfg.environment()["DO_NOT_TRACK"], "0");
    }

    #[tokio::test]
    async fn status_reports_the_gpus() {
        let mut cfg = instance("karten", 18799, &["sleep", "60"]);
        cfg.gpus = vec![1];
        let m = manager("gpus", vec![cfg]);
        let list = m.list().await;
        assert_eq!(list[0].gpus, [1]);
        let json = serde_json::to_value(&list[0]).unwrap();
        assert_eq!(json["gpus"], serde_json::json!([1]));
    }
}
