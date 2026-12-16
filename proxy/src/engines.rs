//! Steuerung der Inference-Engines: Ollama und llama-server über ihre eigenen APIs,
//! vLLM über den Agenten des Rechners.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Datelike;
use serde_json::{Value, json};

use crate::config::{AgentConfig, NodeConfig};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Engine {
    Ollama,
    LlamaCpp,
    Vllm,
}

impl Engine {
    pub const ALL: [Engine; 3] = [Engine::Ollama, Engine::LlamaCpp, Engine::Vllm];

    pub fn parse(s: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| e.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Ollama => "ollama",
            Engine::LlamaCpp => "llamacpp",
            Engine::Vllm => "vllm",
        }
    }
}

/// Ein Modell, das die Engine anbietet
pub struct Available {
    pub name: String,
    /// Dateigröße, soweit die Engine sie meldet
    pub file_mb: Option<u64>,
    /// Fest reservierter Speicher (vLLM)
    pub reserved_mb: Option<u64>,
    /// Eigene Adresse des Modells (vLLM: eine Instanz je Modell)
    pub url: Option<String>,
    /// Karten der vLLM-Instanz laut Agent; leer, wenn nicht eingestellt oder unbekannt
    pub gpus: Vec<u32>,
    /// Höchstdauer eines Starts laut Agent (vLLM); ältere Agenten melden sie nicht
    pub startup_secs: Option<u64>,
}

/// Ein Modell, das die Engine gerade im Speicher hält
pub struct Loaded {
    pub name: String,
    /// Belegter Speicher, soweit die Engine ihn meldet
    pub mb: Option<u64>,
    /// Ollama: bleibt das Modell unbefristet geladen (keep_alive -1)?
    pub permanent: Option<bool>,
    pub phase: Phase,
}

/// Wie weit ein Modell ist, das Speicher belegt
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// beantwortet Anfragen
    Ready,
    /// wird noch geladen oder gestartet
    Starting,
    /// wird beendet
    Stopping,
}

/// Ollama meldet für unbefristet geladene Modelle ein Ablaufdatum weit in der Zukunft.
pub fn is_permanent(expires_at: &str) -> Option<bool> {
    let t = chrono::DateTime::parse_from_rfc3339(expires_at).ok()?;
    Some(t.year() > 2200)
}

/// Einstellungen von llama-server im Router-Modus laut /props
pub struct LlamaProps {
    pub router: bool,
    pub max_instances: Option<u64>,
    pub autoload: Option<bool>,
}

pub async fn llama_props(http: &reqwest::Client, base: &str) -> Result<LlamaProps> {
    let v = get_json(http, &format!("{base}/props"), None).await?;
    Ok(LlamaProps {
        router: str_field(&v, "role") == Some("router"),
        max_instances: v.get("max_instances").and_then(Value::as_u64),
        autoload: v.get("models_autoload").and_then(Value::as_bool),
    })
}

const MB: u64 = 1024 * 1024;

/// Ollama nennt "qwen3" und "qwen3:latest" dasselbe Modell.
pub fn normalize_model(engine: Engine, model: &str) -> String {
    if engine == Engine::Ollama && !model.contains(':') {
        format!("{model}:latest")
    } else {
        model.to_string()
    }
}

/// Basis-URL der Engine; bei vLLM die des Agenten
pub fn base_url(node: &NodeConfig, engine: Engine) -> Option<&str> {
    match engine {
        Engine::Ollama => node.ollama.as_ref().map(|e| e.url.as_str()),
        Engine::LlamaCpp => node.llamacpp.as_ref().map(|e| e.url.as_str()),
        Engine::Vllm => node.agent.as_ref().map(|a| a.url.as_str()),
    }
}

fn base(node: &NodeConfig, engine: Engine) -> Result<&str> {
    base_url(node, engine).with_context(|| {
        crate::l!(
            "{}: {} nicht konfiguriert",
            "{}: {} not configured",
            node.name,
            engine.as_str()
        )
    })
}

fn agent(node: &NodeConfig) -> Result<&AgentConfig> {
    node.agent.as_ref().with_context(|| {
        crate::l!(
            "{}: kein Agent konfiguriert",
            "{}: no agent configured",
            node.name
        )
    })
}

async fn get_json(http: &reqwest::Client, url: &str, token: Option<&str>) -> Result<Value> {
    let mut req = http.get(url).timeout(Duration::from_secs(10));
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let resp = req.send().await.with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        bail!("GET {url}: {}", resp.status());
    }
    Ok(resp.json().await?)
}

async fn post_json(
    http: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    body: Value,
) -> Result<Value> {
    let mut req = http.post(url).json(&body);
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let resp = req.send().await.with_context(|| format!("POST {url}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        // Der Agent liefert {"error": "..."}; die Meldung reicht dann.
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
            .unwrap_or(text);
        bail!("{status}: {message}");
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn array<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

/// Ollama: Metadaten eines Modells (/api/show), ohne es zu laden
pub async fn ollama_show(http: &reqwest::Client, base: &str, model: &str) -> Result<Value> {
    let url = format!("{base}/api/show");
    let resp = http
        .post(&url)
        .json(&serde_json::json!({ "model": model }))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    if !resp.status().is_success() {
        bail!("POST {url}: {}", resp.status());
    }
    Ok(resp.json().await?)
}

/// llama-server: /props eines Modells; im Router-Modus über ?model=, sonst die des Servers.
/// Nur für geladene Modelle fragen, der Router lädt sonst womöglich.
pub async fn llama_model_props(http: &reqwest::Client, base: &str, model: &str) -> Result<Value> {
    let url = reqwest::Url::parse_with_params(&format!("{base}/props"), [("model", model)])?;
    get_json(http, url.as_str(), None).await
}

/// vLLM: Eckdaten des Modells einer Instanz laut Agent; None bei älteren Agenten oder wenn der
/// Agent die config.json nicht findet
pub async fn vllm_model_facts(
    http: &reqwest::Client,
    agent: &AgentConfig,
    name: &str,
) -> Result<Option<Value>> {
    Ok(vllm_instances(http, agent)
        .await?
        .into_iter()
        .find(|i| str_field(i, "name") == Some(name))
        .and_then(|i| i.get("model").cloned()))
}

/// Status eines Modells im Router-Modus von llama-server: "loaded", "loading", "unloaded"
fn llama_status(m: &Value) -> &str {
    m.pointer("/status/value")
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// Instanzen laut Agent; Zustand "stopped", "starting", "running", "stopping" oder "failed"
async fn vllm_instances(http: &reqwest::Client, agent: &AgentConfig) -> Result<Vec<Value>> {
    let v = get_json(http, &format!("{}/v1/vllm", agent.url), Some(&agent.token)).await?;
    Ok(v.as_array().cloned().unwrap_or_default())
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

pub async fn list_available(
    http: &reqwest::Client,
    node: &NodeConfig,
    engine: Engine,
) -> Result<Vec<Available>> {
    let base = base(node, engine)?;
    match engine {
        Engine::Ollama => {
            let v = get_json(http, &format!("{base}/api/tags"), None).await?;
            Ok(array(&v, "models")
                .filter_map(|m| {
                    Some(Available {
                        name: str_field(m, "name")?.to_string(),
                        file_mb: m.get("size").and_then(Value::as_u64).map(|b| b / MB),
                        reserved_mb: None,
                        url: None,
                        gpus: Vec::new(),
                        startup_secs: None,
                    })
                })
                .collect())
        }
        Engine::LlamaCpp => {
            let v = get_json(http, &format!("{base}/models"), None).await?;
            Ok(array(&v, "data")
                .filter_map(|m| {
                    Some(Available {
                        name: str_field(m, "id")?.to_string(),
                        file_mb: None,
                        reserved_mb: None,
                        url: None,
                        gpus: Vec::new(),
                        startup_secs: None,
                    })
                })
                .collect())
        }
        Engine::Vllm => {
            let agent = agent(node)?;
            // Die vLLM-Instanzen laufen auf dem Rechner des Agenten.
            let host = reqwest::Url::parse(&agent.url)?
                .host_str()
                .with_context(|| crate::l!("Agent-URL ohne Host", "agent URL without host"))?
                .to_string();
            Ok(vllm_instances(http, agent)
                .await?
                .iter()
                .filter_map(|i| {
                    Some(Available {
                        name: str_field(i, "name")?.to_string(),
                        file_mb: None,
                        reserved_mb: i.get("memory_mb").and_then(Value::as_u64),
                        url: Some(format!("http://{host}:{}", i.get("port")?.as_u64()?)),
                        gpus: instance_gpus(i),
                        startup_secs: i.get("startup_timeout_secs").and_then(Value::as_u64),
                    })
                })
                .collect())
        }
    }
}

/// Karten einer vLLM-Instanz aus der Liste des Agenten; ältere Agenten melden keine
fn instance_gpus(instance: &Value) -> Vec<u32> {
    instance
        .get("gpus")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|g| g.as_u64().and_then(|g| u32::try_from(g).ok()))
                .collect()
        })
        .unwrap_or_default()
}

pub async fn list_loaded(
    http: &reqwest::Client,
    node: &NodeConfig,
    engine: Engine,
) -> Result<Vec<Loaded>> {
    let base = base(node, engine)?;
    match engine {
        Engine::Ollama => {
            let v = get_json(http, &format!("{base}/api/ps"), None).await?;
            Ok(array(&v, "models")
                .filter_map(|m| {
                    // Auf einer dedizierten GPU zählt der Grafikspeicher; läuft ein Modell
                    // ganz auf der CPU, ist size_vram 0.
                    let vram = m.get("size_vram").and_then(Value::as_u64).unwrap_or(0);
                    let size = m.get("size").and_then(Value::as_u64).unwrap_or(0);
                    let bytes = if vram > 0 { vram } else { size };
                    Some(Loaded {
                        name: str_field(m, "name")?.to_string(),
                        mb: (bytes > 0).then_some(bytes / MB),
                        permanent: str_field(m, "expires_at").and_then(is_permanent),
                        phase: Phase::Ready,
                    })
                })
                .collect())
        }
        Engine::LlamaCpp => {
            let v = get_json(http, &format!("{base}/models"), None).await?;
            // Ein Modell, das gerade lädt, belegt schon Speicher
            Ok(array(&v, "data")
                .filter_map(|m| {
                    let phase = match llama_status(m) {
                        "loaded" => Phase::Ready,
                        "loading" => Phase::Starting,
                        _ => return None,
                    };
                    Some(Loaded {
                        name: str_field(m, "id")?.to_string(),
                        mb: None,
                        permanent: None,
                        phase,
                    })
                })
                .collect())
        }
        Engine::Vllm => Ok(vllm_instances(http, agent(node)?)
            .await?
            .iter()
            // Auch eine startende oder stoppende Instanz belegt Speicher.
            .filter_map(|i| {
                let phase = match str_field(i, "state") {
                    Some("running") => Phase::Ready,
                    Some("starting") => Phase::Starting,
                    Some("stopping") => Phase::Stopping,
                    _ => return None,
                };
                Some(Loaded {
                    name: str_field(i, "name")?.to_string(),
                    mb: i.get("memory_mb").and_then(Value::as_u64),
                    permanent: None,
                    phase,
                })
            })
            .collect()),
    }
}

/// Der Fehlertext beim Laden enthält Innenadressen und Engine-Details; er gehört ins Journal.
/// Der zurückgegebene kurze Text erreicht über SchedError::LoadFailed wartende Clients.
fn load_failed(
    node: &NodeConfig,
    engine: &str,
    model: &str,
) -> impl FnOnce(anyhow::Error) -> anyhow::Error {
    let (node, engine, model) = (node.name.clone(), engine.to_string(), model.to_string());
    move |e| {
        tracing::error!(
            "{}",
            crate::l!(
                "{node}: {engine} konnte {model} nicht laden: {e:#}",
                "{node}: {engine} could not load {model}: {e:#}"
            )
        );
        anyhow::anyhow!(crate::l!(
            "{engine} konnte {model} nicht laden (Details im Journal des Proxys)",
            "{engine} could not load {model} (details in the proxy journal)"
        ))
    }
}

pub async fn load(
    http: &reqwest::Client,
    node: &NodeConfig,
    engine: Engine,
    model: &str,
    timeout: Duration,
) -> Result<()> {
    let base = base(node, engine)?;
    match engine {
        Engine::Ollama => {
            // Eine Anfrage ohne Prompt lädt das Modell nur; keep_alive -1 hält es, bis der
            // Proxy es entlädt. Der Client hat ein Gesamt-Timeout: ein hängendes Laden würde
            // sonst die Lade-Sperre des Rechners dauerhaft halten.
            ollama_hold(http, base, model, None)
                .await
                .map_err(load_failed(node, "Ollama", model))
        }
        Engine::LlamaCpp => {
            post_json(
                http,
                &format!("{base}/models/load"),
                None,
                json!({ "model": model }),
            )
            .await
            .map_err(load_failed(node, "llama-server", model))?;
            // Das Laden läuft im Hintergrund weiter; der Router meldet den Fortschritt in /models.
            // Die Schleife hat eine Obergrenze: blieb der Status dauernd auf loading, stand der
            // Rechner sonst für alle weiteren Ladevorgänge still.
            let deadline = tokio::time::Instant::now() + timeout;
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if tokio::time::Instant::now() > deadline {
                    bail!(crate::l!(
                        "llama-server hat {model} nicht innerhalb von {} s geladen",
                        "llama-server did not load {model} within {} s",
                        timeout.as_secs()
                    ));
                }
                let v = get_json(http, &format!("{base}/models"), None)
                    .await
                    .map_err(load_failed(node, "llama-server", model))?;
                let entry = array(&v, "data")
                    .find(|m| str_field(m, "id") == Some(model))
                    .with_context(|| {
                        crate::l!("Modell {model} verschwunden", "model {model} disappeared")
                    })?;
                match llama_status(entry) {
                    "loaded" => return Ok(()),
                    "loading" => continue,
                    _ if entry.pointer("/status/failed").and_then(Value::as_bool) == Some(true) => {
                        bail!(crate::l!(
                            "llama-server konnte {model} nicht laden",
                            "llama-server could not load {model}"
                        ))
                    }
                    other => bail!(crate::l!(
                        "unerwarteter Status von {model}: {other}",
                        "unexpected status of {model}: {other}"
                    )),
                }
            }
        }
        Engine::Vllm => {
            let agent = agent(node)?;
            post_json(
                http,
                &format!("{base}/v1/vllm/start"),
                Some(&agent.token),
                json!({ "name": model }),
            )
            .await
            .map_err(|e| {
                // Was der Agent als Fehler meldet, kann Pfade und Befehle enthalten; das
                // gehört ins Journal, nicht in die Antwort an jeden API-Client.
                tracing::error!(
                    "{}",
                    crate::l!(
                        "{}: vLLM-Instanz {model} ließ sich nicht starten: {e:#}",
                        "{}: vLLM instance {model} could not be started: {e:#}",
                        node.name
                    )
                );
                anyhow::anyhow!(crate::l!(
                    "vLLM-Instanz {model} ließ sich nicht starten (Details im Journal des Agenten)",
                    "vLLM instance {model} could not be started (details in the agent journal)"
                ))
            })?;
            // Der Agent prüft die Bereitschaft der Instanz und bricht einen zu langen Start ab.
            // Der Proxy wartet nicht blind: meldet der Agent dauernd starting (hängender Ticker,
            // abgestürzter Agent), durfte die Lade-Sperre des Rechners nicht unbegrenzt halten.
            // Ein Zuschlag, damit der Agent mit seiner genaueren failed-Meldung zuerst kommt.
            let deadline = tokio::time::Instant::now() + timeout + VLLM_START_MARGIN;
            loop {
                // Der Fehler der Abfrage nennt die Adresse des Agenten; er bleibt im Journal
                let instances = vllm_instances(http, agent)
                    .await
                    .map_err(load_failed(node, "vLLM", model))?;
                let Some(instance) = instances
                    .iter()
                    .find(|i| str_field(i, "name") == Some(model))
                else {
                    tracing::error!(
                        "{}",
                        crate::l!(
                            "{}: vLLM-Instanz {model} beim Agenten verschwunden",
                            "{}: vLLM instance {model} disappeared at the agent",
                            node.name
                        )
                    );
                    bail!(crate::l!(
                        "vLLM-Instanz {model} verschwunden (Details im Journal des Proxys)",
                        "vLLM instance {model} disappeared (details in the proxy journal)"
                    ));
                };
                match str_field(instance, "state") {
                    Some("running") => return Ok(()),
                    Some("starting") => {}
                    Some("failed") => {
                        // Der Fehlertext des Agenten enthält Startbefehl, Pfade und die Ausgabe
                        // von vLLM; er bleibt in den Logs, der Client sieht nur die kurze Meldung.
                        let detail = str_field(instance, "error").unwrap_or("Start gescheitert");
                        tracing::error!(
                            "{}",
                            crate::l!(
                                "{}: vLLM-Instanz {model}: {detail}",
                                "{}: vLLM instance {model}: {detail}",
                                node.name
                            )
                        );
                        bail!(crate::l!(
                            "vLLM-Instanz {model} konnte nicht starten (Details im Journal des Agenten)",
                            "vLLM instance {model} could not start (details in the agent journal)"
                        ));
                    }
                    other => bail!(crate::l!(
                        "vLLM-Instanz {model} im Zustand {other:?}",
                        "vLLM instance {model} in state {other:?}"
                    )),
                }
                if tokio::time::Instant::now() > deadline {
                    bail!(crate::l!(
                        "vLLM-Instanz {model} meldet {} s nicht bereit (Details im Journal des Agenten)",
                        "vLLM instance {model} not ready for {} s (details in the agent journal)",
                        timeout.as_secs()
                    ));
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// Zuschlag auf die Startfrist einer vLLM-Instanz, damit der Agent mit seiner genaueren
/// failed-Meldung zuerst kommt; in den Tests kurz
const VLLM_START_MARGIN: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });

/// Hält ein schon geladenes Ollama-Modell unbefristet (keep_alive -1). Kurzes Zeitlimit: Lädt
/// Ollama das Modell dabei doch neu, wartet der Abgleich nicht darauf.
pub async fn keep_loaded(http: &reqwest::Client, node: &NodeConfig, model: &str) -> Result<()> {
    let base = base(node, Engine::Ollama)?;
    ollama_hold(http, base, model, Some(Duration::from_secs(10))).await
}

/// Lädt ein Ollama-Modell ohne Eingabe und hält es unbefristet (keep_alive -1). Der übliche Weg
/// ist /api/generate ohne Prompt. Embedding-Modelle lehnen ihn mit 400 „does not support
/// generate“ ab; sie lädt stattdessen /api/embed mit leerem Text. Der Umweg kostet nur bei
/// ihnen eine zweite Anfrage.
async fn ollama_hold(
    http: &reqwest::Client,
    base: &str,
    model: &str,
    timeout: Option<Duration>,
) -> Result<()> {
    let post = |path: &str, body: Value| {
        let mut req = http.post(format!("{base}{path}")).json(&body);
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        async move {
            let resp = req.send().await?;
            let status = resp.status();
            if status.is_success() {
                return Ok(Ok(()));
            }
            let text = resp.text().await.unwrap_or_default();
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
                .unwrap_or(text);
            anyhow::Ok(Err((status, message)))
        }
    };
    let mut result = post("/api/generate", json!({ "model": model, "keep_alive": -1 }))
        .await
        .with_context(|| format!("POST {base}/api/generate"))?;
    if let Err((status, message)) = &result
        && *status == reqwest::StatusCode::BAD_REQUEST
        && message.contains("does not support generate")
    {
        result = post(
            "/api/embed",
            json!({ "model": model, "input": "", "keep_alive": -1 }),
        )
        .await
        .with_context(|| format!("POST {base}/api/embed"))?;
    }
    result.map_err(|(status, message)| anyhow::anyhow!("{status}: {message}"))
}

pub async fn unload(
    http: &reqwest::Client,
    node: &NodeConfig,
    engine: Engine,
    model: &str,
) -> Result<()> {
    let base = base(node, engine)?;
    match engine {
        Engine::Ollama => {
            post_json(
                http,
                &format!("{base}/api/generate"),
                None,
                json!({ "model": model, "keep_alive": 0 }),
            )
            .await?;
        }
        Engine::LlamaCpp => {
            post_json(
                http,
                &format!("{base}/models/unload"),
                None,
                json!({ "model": model }),
            )
            .await?;
        }
        Engine::Vllm => {
            // Der Agent antwortet erst, wenn der Prozess beendet ist.
            let agent = agent(node)?;
            post_json(
                http,
                &format!("{base}/v1/vllm/stop"),
                Some(&agent.token),
                json!({ "name": model }),
            )
            .await?;
        }
    }
    // Erst wenn die Engine das Modell nicht mehr meldet, ist der Speicher frei.
    for _ in 0..120 {
        let loaded = list_loaded(http, node, engine).await?;
        if !loaded
            .iter()
            .any(|l| normalize_model(engine, &l.name) == normalize_model(engine, model))
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!(crate::l!(
        "{model} ist nach 60 s noch geladen",
        "{model} is still loaded after 60 s"
    ))
}

/// Gesamter und belegter Speicher des Rechners laut Agent
pub async fn agent_memory(http: &reqwest::Client, agent: &AgentConfig) -> Result<(u64, u64)> {
    let m = agent_memory_detail(http, agent).await?;
    Ok((m.total_mb, m.used_mb))
}

/// Speicher des Rechners laut Agent, mit den Karten einzeln
#[derive(serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct AgentMemory {
    pub total_mb: u64,
    pub used_mb: u64,
    /// Frei laut Agent, falls er es eigens meldet (Mac); sonst total_mb − used_mb
    #[serde(default)]
    pub free_mb: Option<u64>,
    /// Ältere Agenten und Unified Memory melden keine Karten
    #[serde(default)]
    pub gpus: Vec<GpuMemory>,
}

impl AgentMemory {
    /// Frei laut Agent
    pub fn free_mb(&self) -> u64 {
        self.free_mb
            .unwrap_or_else(|| self.total_mb.saturating_sub(self.used_mb))
            .min(self.total_mb)
    }
}

/// Speicher einer Grafikkarte laut Agent
#[derive(serde::Deserialize, serde::Serialize, Debug, Clone, PartialEq, Eq)]
pub struct GpuMemory {
    pub index: u32,
    pub name: String,
    pub total_mb: u64,
    pub used_mb: u64,
}

pub async fn agent_memory_detail(
    http: &reqwest::Client,
    agent: &AgentConfig,
) -> Result<AgentMemory> {
    let v = get_json(
        http,
        &format!("{}/v1/memory", agent.url),
        Some(&agent.token),
    )
    .await?;
    parse_agent_memory(v)
}

fn parse_agent_memory(v: Value) -> Result<AgentMemory> {
    serde_json::from_value(v).with_context(|| {
        crate::l!(
            "Speicher des Agenten: total_mb und used_mb erwartet",
            "agent memory: total_mb and used_mb expected"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_memory_with_and_without_cards() {
        let old =
            parse_agent_memory(json!({ "total_mb": 128000, "used_mb": 3000, "source": "meminfo" }))
                .unwrap();
        assert_eq!(
            (old.total_mb, old.used_mb, old.gpus.len()),
            (128000, 3000, 0)
        );
        let cards = parse_agent_memory(json!({
            "total_mb": 49152, "used_mb": 21504, "source": "nvidia-smi",
            "gpus": [
                { "index": 0, "name": "RTX 3090", "total_mb": 24576, "used_mb": 1024 },
                { "index": 1, "name": "RTX 3090", "total_mb": 24576, "used_mb": 20480 }
            ]
        }))
        .unwrap();
        assert_eq!(cards.gpus[1].used_mb, 20480);
        assert!(parse_agent_memory(json!({ "used_mb": 1 })).is_err());
        // Ein Mac meldet frei eigens: belegt ist nur der gebundene Speicher
        let mac = parse_agent_memory(json!({
            "total_mb": 16384, "used_mb": 3000, "free_mb": 6000, "source": "macos"
        }))
        .unwrap();
        assert_eq!((mac.used_mb, mac.free_mb()), (3000, 6000));
        assert_eq!(old.free_mb(), 125000);
    }
    use crate::config::{AgentConfig, EngineConfig, NodeConfig};
    use axum::{Json, Router, routing::get};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    /// Ein Agent, der die vLLM-Instanz im Zustand failed meldet
    async fn failing_agent(error: &str) -> String {
        let instances = json!([{ "name": "m", "state": "failed", "error": error }]);
        let list = {
            let instances = instances.clone();
            move || {
                let instances = instances.clone();
                async move { Json(instances) }
            }
        };
        let app = Router::new().route("/v1/vllm", get(list)).route(
            "/v1/vllm/start",
            axum::routing::post(|| async { Json(json!({})) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn node(url: String) -> NodeConfig {
        NodeConfig {
            name: "spark".into(),
            memory_total_mb: None,
            memory_reserve_mb: 0,
            agent: Some(AgentConfig {
                url,
                token: "t".into(),
            }),
            ollama: None,
            llamacpp: None,
            model_memory_mb: HashMap::new(),
        }
    }

    #[tokio::test]
    async fn agent_error_text_reaches_no_client() {
        // Der klassische Inhalt des Feldes: Startbefehl, Pfade, vLLM-Ausgabe. Der Client darf
        // davon nichts sehen; die Details stehen nur in den Logs.
        let secret = "docker run --gpus all -v /srv/models/hf:/root/.cache nvcr.io/nvidia/vllm:25.01 --token abc123";
        let url = failing_agent(&format!(
            "nicht bereit nach 900 s:\n=== omega-agent: Start {secret} ==="
        ))
        .await;
        let err = load(
            &reqwest::Client::new(),
            &node(url),
            Engine::Vllm,
            "m",
            Duration::from_secs(5),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            !err.contains("abc123") && !err.contains("/srv/models"),
            "Agent-Log leakt an den Client: {err}"
        );
        assert!(
            err.contains("konnte nicht starten"),
            "der Client braucht eine brauchbare Meldung: {err}"
        );
    }

    #[tokio::test]
    async fn agent_start_failure_text_reaches_no_client() {
        // Auch der Fehler der Start-Route (etwa ein Interner mit IO-Text) darf nicht durchgereicht
        // werden.
        let app = Router::new()
            .route(
                "/v1/vllm/start",
                axum::routing::post(|| async {
                    (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "os error 13: /etc/omega/secrets" })),
                    )
                }),
            )
            .route("/v1/vllm", get(|| async { Json(json!([])) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let err = load(
            &reqwest::Client::new(),
            &node(format!("http://{addr}")),
            Engine::Vllm,
            "m",
            Duration::from_secs(5),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            !err.contains("secrets") && !err.contains("os error"),
            "Agent-Fehler leakt an den Client: {err}"
        );
        assert!(
            err.contains("ließ sich nicht starten"),
            "der Client braucht eine brauchbare Meldung: {err}"
        );
    }

    /// Ein Ollama, das generate nur für das Modell "chat" kann (wie für Embedding-Modelle mit
    /// 400 abgelehnt) und die Pfade der Anfragen mit ihrem Rumpf festhält
    async fn ollama_with_embedding_model() -> (NodeConfig, Arc<Mutex<Vec<(String, Value)>>>) {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let generate = {
            let calls = calls.clone();
            move |Json(body): Json<Value>| async move {
                calls
                    .lock()
                    .unwrap()
                    .push(("generate".into(), body.clone()));
                if body["model"] == "chat" {
                    (axum::http::StatusCode::OK, Json(json!({ "done": true })))
                } else {
                    (
                        axum::http::StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "\"emb\" does not support generate" })),
                    )
                }
            }
        };
        let embed = {
            let calls = calls.clone();
            move |Json(body): Json<Value>| async move {
                calls.lock().unwrap().push(("embed".into(), body));
                Json(json!({ "embeddings": [] }))
            }
        };
        let app = Router::new()
            .route("/api/generate", axum::routing::post(generate))
            .route("/api/embed", axum::routing::post(embed));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut n = node(format!("http://{addr}"));
        n.ollama = Some(EngineConfig {
            url: format!("http://{addr}"),
        });
        (n, calls)
    }

    #[tokio::test]
    async fn ollama_embedding_model_loads_via_embed() {
        // Embedding-Modelle können nicht generieren; das Vorladen über /api/generate scheitert
        // mit 400. Laden und Festhalten müssen dann über /api/embed gehen.
        let (n, calls) = ollama_with_embedding_model().await;
        let http = reqwest::Client::new();
        load(&http, &n, Engine::Ollama, "emb", Duration::from_secs(5))
            .await
            .unwrap();
        keep_loaded(&http, &n, "emb").await.unwrap();
        let calls = calls.lock().unwrap().clone();
        let paths: Vec<&str> = calls.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, ["generate", "embed", "generate", "embed"]);
        assert_eq!(
            calls[1].1,
            json!({ "model": "emb", "input": "", "keep_alive": -1 })
        );
    }

    #[tokio::test]
    async fn ollama_chat_model_loads_without_detour() {
        let (n, calls) = ollama_with_embedding_model().await;
        load(
            &reqwest::Client::new(),
            &n,
            Engine::Ollama,
            "chat",
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        let paths: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect();
        assert_eq!(paths, ["generate"]);
    }

    #[tokio::test]
    async fn hanging_ollama_load_is_cut_off() {
        // Ein Laden, das in der Engine hängt, darf die Lade-Sperre des Rechners nicht halten:
        // der Client des Schedulers hat ein Gesamt-Timeout und bricht die Anfrage ab.
        let app = Router::new().route(
            "/api/generate",
            axum::routing::post(|| async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Json(json!({}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(300))
            .build()
            .unwrap();
        let mut n = node(format!("http://{addr}"));
        n.ollama = Some(EngineConfig {
            url: format!("http://{addr}"),
        });
        let started = std::time::Instant::now();
        let err = load(&http, &n, Engine::Ollama, "m", Duration::from_secs(1))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "Laden wurde nicht begrenzt"
        );
        assert!(
            err.contains("nicht laden"),
            "der Client braucht eine brauchbare Meldung: {err}"
        );
    }

    #[tokio::test]
    async fn engines_that_are_not_configured_are_refused() {
        let mut n = node("http://127.0.0.1:9".into());
        n.agent = None;
        let http = reqwest::Client::new();
        for engine in [Engine::Ollama, Engine::LlamaCpp, Engine::Vllm] {
            let err = load(&http, &n, engine, "m", Duration::from_secs(1))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("nicht konfiguriert"), "{engine:?}: {err}");
        }
    }

    /// Ein llama-server, dessen /models das Modell "m" mit `entry` meldet (ohne `entry` fehlt es)
    async fn llama_server(entry: Option<Value>) -> NodeConfig {
        let data = json!({ "data": entry.into_iter().collect::<Vec<_>>() });
        let app = Router::new()
            .route(
                "/models/load",
                axum::routing::post(|| async { Json(json!({ "success": true })) }),
            )
            .route(
                "/models",
                get(move || {
                    let data = data.clone();
                    async move { Json(data) }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut n = node(format!("http://{addr}"));
        n.llamacpp = Some(EngineConfig {
            url: format!("http://{addr}"),
        });
        n
    }

    #[tokio::test]
    async fn llama_server_load_follows_the_reported_status() {
        let status = |value: &str, failed: bool| {
            Some(json!({ "id": "m", "status": { "value": value, "failed": failed } }))
        };
        let http = reqwest::Client::new();
        let try_load = |n: NodeConfig, timeout: Duration| {
            let http = http.clone();
            async move {
                load(&http, &n, Engine::LlamaCpp, "m", timeout)
                    .await
                    .map_err(|e| e.to_string())
            }
        };
        let long = Duration::from_secs(10);
        // Alle Fälle gleichzeitig, jeder wartet einmal eine halbe Sekunde
        let (loaded, missing, failed, odd, slow) = tokio::join!(
            try_load(llama_server(status("loaded", false)).await, long),
            try_load(llama_server(None).await, long),
            try_load(llama_server(status("unloaded", true)).await, long),
            try_load(llama_server(status("sleeping", false)).await, long),
            try_load(llama_server(status("loading", false)).await, Duration::ZERO),
        );
        assert_eq!(loaded, Ok(()));
        assert!(missing.unwrap_err().contains("verschwunden"));
        assert!(failed.unwrap_err().contains("konnte m nicht laden"));
        assert!(
            odd.unwrap_err()
                .contains("unerwarteter Status von m: sleeping")
        );
        assert!(slow.unwrap_err().contains("nicht innerhalb von 0 s"));
    }

    /// Ein Agent, der den Start annimmt und dann `instances` meldet
    async fn agent_with(instances: Value) -> NodeConfig {
        let app = Router::new()
            .route(
                "/v1/vllm",
                get(move || {
                    let instances = instances.clone();
                    async move { Json(instances) }
                }),
            )
            .route(
                "/v1/vllm/start",
                axum::routing::post(|| async { Json(json!({})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        node(format!("http://{addr}"))
    }

    #[tokio::test]
    async fn vllm_instance_must_appear_in_a_known_state() {
        let http = reqwest::Client::new();
        let timeout = Duration::from_secs(5);
        let running = agent_with(json!([{ "name": "m", "state": "running" }])).await;
        load(&http, &running, Engine::Vllm, "m", timeout)
            .await
            .unwrap();
        let gone = agent_with(json!([{ "name": "anderes", "state": "running" }])).await;
        let err = load(&http, &gone, Engine::Vllm, "m", timeout)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("verschwunden"), "{err}");
        let stopping = agent_with(json!([{ "name": "m", "state": "stopping" }])).await;
        let err = load(&http, &stopping, Engine::Vllm, "m", timeout)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("im Zustand Some(\"stopping\")"), "{err}");
    }
}
