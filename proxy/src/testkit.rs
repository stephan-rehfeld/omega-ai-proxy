//! Hilfen für Tests, die den ganzen Proxy im Prozess brauchen: ein Server auf einem freien Port
//! mit Datenbank im Speicher und eine Engine-Attrappe, die Ollama und llama-server nachahmt und
//! mitschreibt, was bei ihr ankommt. So laufen Middleware, Clientadresse und Cookies wie im
//! Betrieb, ohne echte Engines.
//!
//! Nicht jeder Test braucht jeden Helfer; ungenutzte sind hier kein Fehler.
#![allow(dead_code)]

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    routing::any,
};
use serde_json::{Value, json};

use crate::{
    accounts::{Role, User},
    auth::Auth,
    config::Config,
    db::Db,
    recording::{Recorder, Vault},
    routes::AppState,
    scheduler::Scheduler,
};

/// Eine Anfrage, wie sie bei der Engine-Attrappe ankam
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub body: Value,
}

#[derive(Default)]
struct EngineState {
    /// Geladene Modelle (Ollama und llama-server zusammen; die Namen unterscheiden sich)
    loaded: Vec<String>,
    seen: Vec<Seen>,
}

/// Attrappe für Ollama (`smollm2:135m`, `qwen3:0.6b`) und llama-server (`smollm2-135m`) unter
/// einer Adresse. Antworten haben Token-Zahlen wie die echten Engines.
#[derive(Clone)]
pub struct FakeEngine {
    pub url: String,
    state: Arc<Mutex<EngineState>>,
}

pub const OLLAMA_MODELS: &[&str] = &["smollm2:135m", "qwen3:0.6b"];
pub const LLAMA_MODELS: &[&str] = &["smollm2-135m"];

impl FakeEngine {
    pub async fn start() -> Self {
        let state: Arc<Mutex<EngineState>> = Arc::default();
        let app = Router::new()
            .fallback(any(engine))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, state }
    }

    /// Alle Anfragen an diesen Pfad, in der Reihenfolge des Eingangs
    pub fn seen(&self, path: &str) -> Vec<Seen> {
        self.state
            .lock()
            .unwrap()
            .seen
            .iter()
            .filter(|s| s.path == path)
            .cloned()
            .collect()
    }

    pub fn loaded(&self) -> Vec<String> {
        self.state.lock().unwrap().loaded.clone()
    }
}

async fn engine(
    State(state): State<Arc<Mutex<EngineState>>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let path = uri.path().to_string();
    let mut s = state.lock().unwrap();
    s.seen.push(Seen {
        method: method.to_string(),
        path: path.clone(),
        query: uri.query().map(str::to_string),
        body: body.clone(),
    });
    let model = body["model"].as_str().unwrap_or("").to_string();
    let ok = |v: Value| (StatusCode::OK, HeaderMap::new(), Json(v));
    match path.as_str() {
        "/api/version" => ok(json!({ "version": "0.12.0" })),
        "/api/tags" => ok(json!({ "models": OLLAMA_MODELS.iter()
            .map(|m| json!({ "name": m, "model": m, "size": 300u64 << 20 }))
            .collect::<Vec<_>>() })),
        "/api/ps" => ok(json!({ "models": s.loaded.iter()
            .filter(|m| OLLAMA_MODELS.contains(&m.as_str()))
            .map(|m| json!({ "name": m, "model": m, "size": 300u64 << 20,
                             "expires_at": "2318-01-01T00:00:00Z" }))
            .collect::<Vec<_>>() })),
        "/api/generate" | "/api/chat" | "/api/embed" => {
            if body["keep_alive"] == json!(0) {
                s.loaded.retain(|m| *m != model);
                return ok(json!({ "model": model, "done": true }));
            }
            if !s.loaded.contains(&model) {
                s.loaded.push(model.clone());
            }
            if body.get("prompt").is_none() && body.get("messages").is_none() {
                return ok(json!({ "model": model, "done": true }));
            }
            ok(json!({ "model": model, "response": "Hallo", "done": true,
                       "message": { "role": "assistant", "content": "Hallo" },
                       "prompt_eval_count": 3, "eval_count": 2 }))
        }
        // qwen3 kann wie das echte Modell Tools und Thinking
        "/api/show" => ok(json!({ "modelfile": "", "details": {}, "capabilities":
            if model.starts_with("qwen3") { json!(["completion", "tools", "thinking"]) } else { json!(["completion"]) } })),
        "/models" | "/v1/models" if model.is_empty() => ok(json!({ "data": LLAMA_MODELS.iter()
            .map(|m| json!({ "id": m, "status": { "value":
                if s.loaded.iter().any(|l| l == m) { "loaded" } else { "unloaded" } } }))
            .collect::<Vec<_>>(), "object": "list" })),
        "/models/load" => {
            if !s.loaded.contains(&model) {
                s.loaded.push(model);
            }
            ok(json!({ "success": true }))
        }
        "/models/unload" => {
            s.loaded.retain(|m| *m != model);
            ok(json!({ "success": true }))
        }
        // Mit ?model= antwortet im Router-Modus das Modell selbst; die Attrappe sieht Bilder
        "/props" => match uri.query().and_then(|q| q.strip_prefix("model=")) {
            Some(m) if s.loaded.iter().any(|l| l == m) => {
                ok(json!({ "modalities": { "vision": true, "audio": false } }))
            }
            Some(_) => (
                StatusCode::BAD_REQUEST,
                HeaderMap::new(),
                Json(json!({ "error": "model is not loaded" })),
            ),
            None => ok(json!({ "role": "router", "models_autoload": false, "models_max": 4 })),
        },
        "/tokenize" => ok(json!({ "tokens": [1, 2, 3] })),
        "/completion" => ok(json!({ "content": "Hallo", "stop": true,
            "tokens_evaluated": 3, "tokens_predicted": 2 })),
        "/v1/chat/completions" | "/v1/completions" => ok(json!({
            "id": "x", "object": "chat.completion", "model": model,
            "choices": [{ "index": 0, "message": { "role": "assistant", "content": "Hallo" },
                          "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5 } })),
        _ => (
            StatusCode::NOT_FOUND,
            HeaderMap::new(),
            Json(json!({ "error": format!("{path} gibt es nicht") })),
        ),
    }
}

/// Ein laufender Proxy für Tests
pub struct TestProxy {
    pub url: String,
    pub state: AppState,
    pub engine: FakeEngine,
    /// Folgt keinen Weiterleitungen, damit Tests sie sehen
    pub http: reqwest::Client,
}

/// Konfiguration mit einem Rechner, dessen Ollama und llama-server die Attrappe ist; `extra`
/// kommt davor, etwa `[auth]`- oder `[ui]`-Abschnitte.
pub fn config_with(engine: &FakeEngine, extra: &str) -> String {
    format!(
        "listen = \"127.0.0.1:0\"\nfirst_admin = \"admin\"\n{extra}\n\n\
         [[nodes]]\nname = \"n1\"\nmemory_total_mb = 4000\n\
         ollama = {{ url = \"{0}\" }}\nllamacpp = {{ url = \"{0}\" }}\n",
        engine.url
    )
}

impl TestProxy {
    /// Proxy mit Engine-Attrappe; `extra` wie bei [`config_with`]
    pub async fn start(extra: &str) -> Self {
        let engine = FakeEngine::start().await;
        Self::with_config(&config_with(&engine, extra), engine).await
    }

    /// Proxy mit eigener Konfiguration (TOML)
    pub async fn with_config(toml: &str, engine: FakeEngine) -> Self {
        let config = Config::parse(toml).unwrap();
        let db = Arc::new(Db::open(":memory:").unwrap());
        if let Some(admin) = &config.first_admin {
            db.ensure_admin(admin).unwrap();
        }
        let key = std::env::temp_dir().join(format!("omega-master-{}", rand::random::<u64>()));
        let vault = Vault::load_or_create(key.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&key);
        let sched =
            Scheduler::new(config.nodes.clone(), config.scheduler.clone(), db.clone()).unwrap();
        sched.reconcile().await;
        let state = AppState {
            sched,
            auth: Arc::new(
                Auth::new(
                    &config.ui,
                    config.auth.allows(crate::config::Method::Passkey),
                )
                .unwrap(),
            ),
            ui: Arc::new(config.ui.clone()),
            login: Arc::new(config.auth.clone()),
            metrics_token: config.metrics.as_ref().map(|m| Arc::from(m.token())),
            directory: None,
            recorder: Arc::new(Recorder {
                cfg: config.recording.clone(),
                vault,
            }),
            db,
            http: reqwest::Client::new(),
        };
        let app = crate::routes::router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap()
        });
        Self {
            url,
            state,
            engine,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }

    pub fn db(&self) -> &Db {
        &self.state.db
    }

    /// Legt ein Konto an (außer es gibt es schon) und gibt es zurück
    pub fn user(&self, name: &str, role: Role) -> User {
        if self.db().user_by_name(name).unwrap().is_none() {
            self.db().create_user("system", name, None, role).unwrap();
        }
        self.db().user_by_name(name).unwrap().unwrap()
    }

    /// Sitzung für die Verwaltungs-API (Bearer-Token, wie von `session create`)
    pub fn session(&self, name: &str, role: Role) -> String {
        let user = self.user(name, role);
        self.db().create_session(&user, 1, "Test").unwrap().1
    }

    /// API-Key ohne Kontingent; mit `super_key` ein Super-Key
    pub fn key(&self, owner: &str, super_key: bool) -> String {
        let user = self.user(owner, Role::Admin);
        self.db()
            .create_key("system", "test", super_key, None, Some(user.id))
            .unwrap()
            .1
    }

    /// Anfrage mit optionalem Bearer-Token und JSON-Body; liefert Status, Kopfzeilen und Body
    /// (als JSON, sonst als String)
    pub async fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut req = self
            .http
            .request(method.parse().unwrap(), format!("{}{path}", self.url));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let r = req.send().await.unwrap();
        let status = r.status();
        let headers = r.headers().clone();
        let bytes = r.bytes().await.unwrap();
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, headers, value)
    }

    /// Anfrage mit genau diesem Pfad, ohne dass ein URL-Parser ihn normalisiert (für `..`,
    /// `//`, `%2e` usw.)
    pub async fn raw(&self, method: &str, path: &str, token: &str, body: &str) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let addr = self.url.trim_start_matches("http://");
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).await.unwrap();
        let text = String::from_utf8_lossy(&out).into_owned();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let body = text
            .split_once("\r\n\r\n")
            .map_or("", |(_, b)| b)
            .to_string();
        (status, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proxy_forwards_to_the_fake_engine() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", false);
        let (status, _, body) = p
            .call(
                "POST",
                "/ollama/api/generate",
                Some(&key),
                Some(json!({ "model": "smollm2:135m", "prompt": "Hi", "stream": false })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["response"], "Hallo");
        assert!(p.engine.loaded().contains(&"smollm2:135m".to_string()));
        let (status, _) = p.raw("GET", "/ollama/api/../api/tags", &key, "").await;
        assert_eq!(status, 400);
    }
}
