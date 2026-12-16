//! Omega Agent: läuft auf jedem Inference-Rechner. Er meldet dem Proxy den belegten Speicher
//! und startet und stoppt in seinem Auftrag die vLLM-Instanzen.

mod help;
mod init;
mod lang;
mod memory;
mod model;
mod vllm;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use clap::{CommandFactory, FromArgMatches, Parser};
use serde::Deserialize;
use serde_json::json;

use crate::vllm::{InstanceConfig, Manager};

#[derive(Parser)]
#[command(version, about = "Omega Agent")]
struct Args {
    #[arg(short, long, default_value = "agent.toml", global = true)]
    config: PathBuf,
    /// Without a command the agent starts
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Set up an additional machine: agent on the network, token, cards; prints the section for the
    /// proxy configuration (with sudo to /etc/omega, otherwise into the current directory)
    Init(init::InitArgs),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default = "default_listen")]
    listen: String,
    /// Gemeinsames Geheimnis mit dem Proxy; OMEGA_AGENT_TOKEN hat Vorrang
    token: Option<String>,
    #[serde(default = "default_log_dir")]
    log_dir: PathBuf,
    #[serde(default)]
    vllm: Vec<InstanceConfig>,
    #[serde(default)]
    memory: MemoryConfig,
    /// Sprache von Log und Meldungen, "de" oder "en"; ohne Angabe die des Systems
    language: Option<String>,
}

/// Woher der Agent den Speicher nimmt; ohne Angabe sucht er selbst
#[derive(Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
struct MemoryConfig {
    #[serde(default)]
    source: memory::Source,
    /// Nur diese Karten zählen (Nummern wie bei nvidia-smi bzw. Reihenfolge der AMD-Karten);
    /// ohne Angabe alle
    gpus: Option<Vec<u32>>,
}

impl MemoryConfig {
    async fn read(&self) -> Result<memory::Memory> {
        memory::read(self.source, self.gpus.as_deref()).await
    }
}

/// Ohne Angabe nur lokal: Im Netz lauscht der Agent erst, wenn das jemand einträgt (und den
/// Port mit einer Firewall auf den Proxy beschränkt)
fn default_listen() -> String {
    "127.0.0.1:9100".into()
}

fn default_log_dir() -> PathBuf {
    "logs".into()
}

#[derive(Clone)]
struct AppState {
    token: Arc<str>,
    manager: Arc<Manager>,
    memory: Arc<MemoryConfig>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    // Hilfe in der Sprache des Systems; language aus der Konfiguration gilt erst danach
    let matches = help::localize(Args::command(), lang::system() == "de").get_matches();
    let args = Args::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    if let Some(Command::Init(init)) = args.command {
        return init::run(init).await;
    }
    let text = std::fs::read_to_string(&args.config).with_context(|| {
        crate::l!(
            "Konfiguration {} lesen",
            "reading configuration {}",
            args.config.display()
        )
    })?;
    let config: Config = toml::from_str(&text)
        .with_context(|| crate::l!("Konfiguration parsen", "parsing the configuration"))?;
    if let Some(code) = &config.language {
        lang::set(code);
    }
    let token = std::env::var("OMEGA_AGENT_TOKEN")
        .ok()
        .or(config.token)
        .with_context(|| {
            crate::l!(
                "token in der Konfiguration oder OMEGA_AGENT_TOKEN angeben",
                "give token in the configuration or OMEGA_AGENT_TOKEN"
            )
        })?;
    // Wer das Beispiel übernimmt, soll nicht mit dessen Platzhalter im Netz stehen
    if token.trim().is_empty() || ["ERSETZEN", "REPLACE"].iter().any(|p| token.contains(p)) {
        bail!(crate::l!(
            "token ist nicht gesetzt (Platzhalter aus dem Beispiel); einen zufälligen eintragen",
            "token is not set (placeholder from the example); enter a random one"
        ));
    }

    let manager = Manager::new(config.vllm, config.log_dir)?;
    manager.clean_up().await;
    // Gleich beim Start zeigen, woher der Speicher kommt; eine falsche Quelle fällt sonst erst
    // auf, wenn der Proxy zu viel oder zu wenig lädt
    if config.memory.gpus.as_ref().is_some_and(Vec::is_empty) {
        bail!(crate::l!(
            "[memory] gpus ist leer; weglassen, um alle Karten zu zählen",
            "[memory] gpus is empty; leave it out to count all cards"
        ));
    }
    match config.memory.read().await {
        Ok(m) => {
            tracing::info!(
                "{}",
                crate::l!(
                    "Speicher aus {}: {} MB, davon {} MB belegt",
                    "memory from {}: {} MB, of which {} MB in use",
                    m.source,
                    m.total_mb,
                    m.used_mb
                )
            );
            for g in &m.gpus {
                tracing::info!(
                    "{}",
                    crate::l!(
                        "  Karte {} ({}): {} MB, davon {} MB belegt",
                        "  card {} ({}): {} MB, of which {} MB in use",
                        g.index,
                        g.name,
                        g.total_mb,
                        g.used_mb
                    )
                );
            }
        }
        Err(e) => tracing::warn!(
            "{}",
            crate::l!(
                "Speicher nicht lesbar ({:?}): {e:#}",
                "memory not readable ({:?}): {e:#}",
                config.memory.source
            )
        ),
    }
    let state = AppState {
        token: token.into(),
        manager: manager.clone(),
        memory: Arc::new(config.memory.clone()),
    };
    let listener = tokio::net::TcpListener::bind(&config.listen).await?;
    tracing::info!(
        "{}",
        crate::l!(
            "Agent lauscht auf {}",
            "agent listening on {}",
            config.listen
        )
    );
    axum::serve(listener, app(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    tracing::info!(
        "{}",
        crate::l!("beende alle vLLM-Instanzen", "stopping all vLLM instances")
    );
    manager.stop_all().await;
    Ok(())
}

fn app(state: AppState) -> Router {
    Router::new()
        .route("/v1/memory", get(memory))
        .route("/v1/vllm", get(list))
        .route("/v1/vllm/start", post(start))
        .route("/v1/vllm/stop", post(stop))
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .with_state(state)
}

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("SIGTERM abfangen");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

async fn auth(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let expected = format!("Bearer {}", st.token);
    let given = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if !constant_time_eq(given.unwrap_or(""), expected.as_str()) {
        return error(StatusCode::UNAUTHORIZED, "ungültiges Token");
    }
    next.run(req).await
}

/// Vergleich, dessen Laufzeit nur von der Länge abhält, nicht vom längsten gemeinsamen Anfang —
/// damit die Antwortzeit das Token nicht Bit für Bit preisgibt
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn manager_error(e: vllm::Error) -> Response {
    match e {
        vllm::Error::NotFound(m) => error(StatusCode::NOT_FOUND, &m),
        vllm::Error::Conflict(m) => error(StatusCode::CONFLICT, &m),
        vllm::Error::Internal(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")),
    }
}

async fn memory(State(st): State<AppState>) -> Response {
    match st.memory.read().await {
        Ok(m) => Json(m).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")),
    }
}

async fn list(State(st): State<AppState>) -> Response {
    Json(st.manager.list().await).into_response()
}

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

async fn start(State(st): State<AppState>, Json(body): Json<NameBody>) -> Response {
    match st.manager.start(&body.name).await {
        Ok(status) => Json(status).into_response(),
        Err(e) => manager_error(e),
    }
}

async fn stop(State(st): State<AppState>, Json(body): Json<NameBody>) -> Response {
    match st.manager.stop(&body.name).await {
        Ok(status) => Json(status).into_response(),
        Err(e) => manager_error(e),
    }
}

/// Fängt in Tests die Logs ab, um zu prüfen, was der Betreiber zu sehen bekommt
#[cfg(test)]
mod test_log {
    use std::sync::{Arc, Mutex};

    /// Die abgefangenen Logs; solange der Wert lebt, gehen die Logs des Threads hierher
    pub struct Logs {
        buf: Arc<Mutex<Vec<u8>>>,
        _guard: tracing::subscriber::DefaultGuard,
    }

    impl Logs {
        pub fn text(&self) -> String {
            String::from_utf8_lossy(&self.buf.lock().unwrap()).into_owned()
        }
    }

    struct Writer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Writer {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Alle Logs bis Debug, nur auf diesem Thread. Mit `#[tokio::test]` (ein Thread) gehören
    /// auch die Tasks dazu, die der Test startet.
    pub fn capture() -> Logs {
        // Gibt es nur einen Subscriber, fragt tracing beim ersten Treffer einer Log-Stelle nur
        // den des Threads, auf dem das geschieht; ein paralleler Test ohne Subscriber schaltete
        // die Stelle dann für alle ab. Ein zweiter, dauerhafter verhindert das.
        static SECOND: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
        SECOND.get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
        let buf = Arc::new(Mutex::new(Vec::new()));
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(move || Writer(writer.clone()))
            .finish();
        Logs {
            buf,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    async fn body(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn manager_errors_become_status_codes() {
        let conflict = manager_error(vllm::Error::Conflict("Port 1 belegt".into()));
        assert_eq!(
            body(conflict).await,
            (StatusCode::CONFLICT, json!({ "error": "Port 1 belegt" }))
        );
        // Bei internen Fehlern steht die ganze Kette in der Meldung
        let internal = manager_error(vllm::Error::Internal(
            anyhow::anyhow!("Zugriff verweigert").context("Log öffnen"),
        ));
        assert_eq!(
            body(internal).await,
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "error": "Log öffnen: Zugriff verweigert" })
            )
        );
    }

    #[test]
    fn example_configs_load_also_with_the_options_turned_on() {
        for text in [
            include_str!("../../agent.example.toml"),
            include_str!("../../agent.example.de.toml"),
            include_str!("../../packaging/agent/agent.toml"),
            include_str!("../../packaging/agent/agent.de.toml"),
        ] {
            toml::from_str::<Config>(text).unwrap();
            // Wer die Zeilen von language und [memory] einkommentiert, bekommt gültiges TOML
            let on = text
                .replace("# language = ", "language = ")
                .replace("# [memory]", "[memory]")
                .replace("# source = ", "source = ")
                .replace("# gpus = ", "gpus = ");
            let config: Config = toml::from_str(&on).unwrap();
            assert!(config.language.is_some());
            assert_eq!(config.memory.gpus.as_deref(), Some(&[0u32, 1][..]));
        }
    }

    #[test]
    fn constant_time_eq_compares_whole_string() {
        assert!(constant_time_eq("Bearer abc", "Bearer abc"));
        assert!(!constant_time_eq("Bearer abd", "Bearer abc"));
        assert!(!constant_time_eq("Bearer ab", "Bearer abc"));
        assert!(!constant_time_eq("", "Bearer abc"));
    }

    #[test]
    fn config_rejects_unknown_fields() {
        assert!(toml::from_str::<Config>("token = \"x\"\nlisten_addr = \"0.0.0.0:1\"\n").is_err());
        let c: Config = toml::from_str("token = \"x\"\n").unwrap();
        assert_eq!(c.listen, "127.0.0.1:9100");
        assert!(c.vllm.is_empty());
    }

    /// Agent ohne vLLM-Instanzen auf einem freien Port
    async fn serve() -> String {
        let dir = std::env::temp_dir().join(format!("omega-agent-{}-http", std::process::id()));
        let state = AppState {
            token: "geheim".into(),
            manager: Manager::new(vec![], dir).unwrap(),
            memory: Arc::default(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app(state)).await });
        url
    }

    #[tokio::test]
    async fn every_endpoint_needs_the_token() {
        let url = serve().await;
        let http = reqwest::Client::new();
        for (method, path) in [
            (reqwest::Method::GET, "/v1/memory"),
            (reqwest::Method::GET, "/v1/vllm"),
            (reqwest::Method::POST, "/v1/vllm/start"),
            (reqwest::Method::POST, "/v1/vllm/stop"),
        ] {
            for auth in [
                None,
                Some("Bearer falsch"),
                Some("geheim"),
                Some("Bearer geheim2"),
            ] {
                let mut req = http
                    .request(method.clone(), format!("{url}{path}"))
                    .json(&json!({ "name": "x" }));
                if let Some(auth) = auth {
                    req = req.header(header::AUTHORIZATION, auth);
                }
                let resp = req.send().await.unwrap();
                assert_eq!(
                    resp.status(),
                    StatusCode::UNAUTHORIZED,
                    "{path} mit {auth:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn answers_with_the_token() {
        let url = serve().await;
        let http = reqwest::Client::new();
        let list: Value = http
            .get(format!("{url}/v1/vllm"))
            .bearer_auth("geheim")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list, json!([]));
        // Nur konfigurierte Instanzen lassen sich starten
        let resp = http
            .post(format!("{url}/v1/vllm/start"))
            .bearer_auth("geheim")
            .json(&json!({ "name": "rm -rf /" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        // Ebenso nur konfigurierte stoppen
        let resp = http
            .post(format!("{url}/v1/vllm/stop"))
            .bearer_auth("geheim")
            .json(&json!({ "name": "sshd" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let error: Value = resp.json().await.unwrap();
        assert!(error["error"].as_str().unwrap().contains("sshd"), "{error}");
    }
}
