//! Schnittstellen: Ollama an der Wurzel, llama-server unter /llamacpp, vLLM unter /vllm.

use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use chrono::{DateTime, Local};
use futures_util::future::join_all;
use serde_json::{Value, json};

use crate::{
    db::{Caller, Db, Usage},
    engines::Engine,
    engines::normalize_model,
    forward::{Forward, RequestCount, forward},
    quota::{Denial, Quota},
    recording::{Capture, Recorder},
    scheduler::{SchedError, Scheduler},
};

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Db>,
    pub ui: Arc<crate::config::UiConfig>,
    /// Erlaubte Anmeldeverfahren und Registrierung ([auth])
    pub login: Arc<crate::config::AuthConfig>,
    /// Token für /metrics; ohne [metrics] gibt es den Endpunkt nicht
    pub metrics_token: Option<Arc<str>>,
    /// Verzeichnis (LDAP) für Anmeldung und Personensuche, falls eingerichtet
    pub directory: Option<Arc<crate::ldap::Directory>>,
    /// Authenticator-App und Passkeys
    pub auth: Arc<crate::auth::Auth>,
    pub recorder: Arc<Recorder>,
    pub sched: Arc<Scheduler>,
    /// Ohne Gesamt-Timeout, weil Antworten lange streamen können
    pub http: reqwest::Client,
}

pub fn router(state: AppState) -> Router {
    // Inferenz mit API-Keys; die Verwaltungs-API hat ihre eigene Anmeldung mit Sitzungen.
    let proxy = Router::new()
        .route("/omega/status", get(status))
        .route("/llamacpp/{*rest}", any(llamacpp))
        .route("/ollama", any(ollama_prefixed))
        .route("/ollama/{*rest}", any(ollama_prefixed))
        .route("/vllm/{*rest}", any(vllm))
        // OpenAI-API über alle Engines; das Modell wählt die Engine
        .route("/openai-api", any(crate::openai_api::openai_api))
        .route("/openai-api/{*rest}", any(crate::openai_api::openai_api))
        .fallback(ollama)
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        // Prompts mit Bildern und lange Kontexte; den Body liest erst der Handler, also erst
        // nach der Prüfung des Keys
        .layer(DefaultBodyLimit::max(256 * 1024 * 1024))
        // Fehler unter /openai-api, auch die der Key-Prüfung, im Format der OpenAI-API
        .layer(middleware::from_fn(crate::openai_api::openai_errors));
    Router::new()
        // Eigenes Token statt API-Key, deshalb außerhalb der Prüfung der Keys
        .route("/metrics", get(crate::metrics::endpoint))
        .nest("/omega/api", crate::api::router(state.clone()))
        .merge(crate::ui::router())
        .merge(proxy)
        .with_state(state)
}

/// Fehler im Format der Ollama-API
pub fn error_response(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// Lehnt Pfade ab, die die Engine anders erreichen, als die Blockliste sie geprüft hat: reqwest
/// (der url-Krate) entfernt `.`- und `..`-Segmente, auch kodiert als `%2e`, und liest `\` wie
/// `/`. Mit solchen Segmenten ließen sich die gesperrten Verwaltungsendpunkte umgehen.
fn unsafe_path(path: &str) -> bool {
    if path.contains('\\') || path.contains("//") {
        return true;
    }
    // Genau so viel dekodieren wie der url-Krate anwendet, bevor er das Pfadstück in Segmente teilt.
    decoded_path(path)
        .split('/')
        .any(|seg| seg == "." || seg == ".." || seg.contains(['\0', '\r', '\n']))
}

/// Prozent-Eskapes einmal auflösen, so wie es die URL-Parser beim Zerlegen in Segmente tun.
pub(crate) fn decoded_path(input: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Was Clients von Ollama erreichen: Inferenz, Modellinformationen, Listen und Statusabfragen.
/// Eine Erlaubnisliste statt einer Sperrliste, weil neue Versionen laufend Verwaltungs- und
/// Kontorouten mitbringen (Abmelden bei ollama.com, Kontostand, Websuche über das Konto des
/// Servers …), die eine Sperrliste erst kennt, wenn es zu spät ist. `/v1/models/{name}`
/// beantwortet der Proxy selbst, siehe [`ollama_at`].
fn ollama_allowed(path: &str) -> bool {
    matches!(
        path,
        "/" | "/api/version"
            | "/api/tags"
            | "/api/ps"
            | "/api/show"
            | "/api/generate"
            | "/api/chat"
            | "/api/embed"
            | "/api/embeddings"
            | "/v1/models"
            | "/v1/chat/completions"
            | "/v1/completions"
            | "/v1/embeddings"
            | "/v1/responses"
            | "/v1/messages"
    ) || path
        .strip_prefix("/v1/models/")
        .is_some_and(|m| !m.is_empty())
}

fn blocked_ollama(path: &str) -> bool {
    !ollama_allowed(path)
}

/// Methoden, die eine Engine von Clients bekommt. DELETE, PUT und Co. braucht keine Inferenz,
/// und ohne Body und Modellfeld gingen sie ungeprüft an den ersten Rechner.
fn method_allowed(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::POST | Method::OPTIONS
    )
}

/// Ob der Pfad auf Laden, Entladen oder Slots von llama-server zeigt. `/lora`, `/save` und
/// `/load` gehören dazu: Adapter wechseln und Zustand checkpointen verwaltet nicht der Client.
/// `POST /lora-adapters` (Skalen für den ganzen Server) sperrt der Handler, lesen bleibt erlaubt.
fn blocked_llamacpp(path: &str) -> bool {
    path.starts_with("/models/")
        || path.starts_with("/slots")
        || matches!(path, "/lora" | "/save" | "/load")
}

/// Endpunkte, die auch ohne `model`-Feld nichts rechnen. Jede andere POST-Anfrage braucht das
/// Feld: llama-server nimmt ohne es das standardmäßig geladene Modell, und die Anfrage liefe
/// an Kontingent, Modellfreigabe, Zeitplan und Zählung vorbei, weil der Proxy das Modell nicht
/// kennen kann. Eine Erlaubnisliste statt einer Liste der rechnenden Endpunkte erfasst auch
/// solche, die neue Versionen der Engines mitbringen (Rerank, Anthropic-API usw.).
fn model_optional(engine: Engine, path: &str) -> bool {
    match engine {
        Engine::Ollama => false,
        Engine::LlamaCpp => matches!(path, "/tokenize" | "/detokenize" | "/apply-template"),
        Engine::Vllm => matches!(path, "/tokenize" | "/detokenize"),
    }
}

/// Ob der Pfad auf einen Entwickler- oder Verwaltungsendpunkt von vLLM zeigt.
fn blocked_vllm(path: &str) -> bool {
    matches!(
        path,
        "/sleep"
            | "/wake_up"
            | "/is_sleeping"
            | "/reset_prefix_cache"
            | "/reset_mm_cache"
            | "/start_profile"
            | "/stop_profile"
            | "/collective_rpc"
            | "/scale_elastic_ep"
            | "/update_weights"
            | "/load_lora_adapter"
            | "/unload_lora_adapter"
            | "/v1/load_lora_adapter"
            | "/v1/unload_lora_adapter"
            // Mit VLLM_SERVER_DEV_MODE: anhalten, laufende Anfragen abbrechen, Gewichte tauschen
            | "/pause"
            | "/resume"
            | "/is_paused"
            | "/abort_requests"
            | "/reset_encoder_cache"
            | "/release_kv_cache_memory"
            | "/init_weight_transfer_engine"
            | "/start_weight_update"
            | "/finish_weight_update"
            | "/update_weight_version"
    )
}

/// Ob die Engine auf diesem Pfad ihre Verwaltung erreichte. Engines routen nach dem Dekodieren:
/// Ollamas gin über Go's URL.Path, llama.cpp und vLLM ebenso — `%2f` wird dort zum Trenner,
/// `%61pi` zu `api`. Geprüft wird deshalb der ankommende Pfad und die einmal dekodierte Form.
/// Doppelt kodierte Eskapes (`%252e`) dekodieren Engines nicht ein zweites Mal und bleiben
/// wirkungslos.
fn blocked(engine: Engine, path: &str) -> bool {
    let check = |is_blocked: fn(&str) -> bool| is_blocked(path) || is_blocked(&decoded_path(path));
    match engine {
        Engine::Ollama => check(blocked_ollama),
        Engine::LlamaCpp => check(blocked_llamacpp),
        Engine::Vllm => check(blocked_vllm),
    }
}

/// Fehler im Format der OpenAI-API
pub fn openai_error(status: StatusCode, message: &str) -> Response {
    let kind = if status.is_client_error() {
        "invalid_request_error"
    } else {
        "server_error"
    };
    (
        status,
        Json(json!({ "error": { "message": message, "type": kind, "code": status.as_u16() } })),
    )
        .into_response()
}

pub fn engine_error(engine: Engine, status: StatusCode, message: &str) -> Response {
    match engine {
        Engine::Ollama => error_response(status, message),
        Engine::LlamaCpp | Engine::Vllm => openai_error(status, message),
    }
}

async fn auth(State(st): State<AppState>, mut req: Request, next: Next) -> Response {
    // Ollama-Clients prüfen mit "/" und /api/version, ob der Server läuft.
    let path = req.uri().path();
    // Vor jeder Prüfung: Pfade, die erst beim Senden an die Engine normalisiert würden, darf die
    // Blockliste nicht gegen ein anderes Pfadstück als das gesendete abwägen.
    if unsafe_path(path) {
        return error_response(StatusCode::BAD_REQUEST, &crate::tr!("deny.bad_path"));
    }
    if matches!(*req.method(), Method::GET | Method::HEAD)
        && matches!(
            path,
            "/" | "/api/version" | "/ollama" | "/ollama/" | "/ollama/api/version"
        )
    {
        // Statusabfragen brauchen keinen Body; ohne Key darf keine Anfrage ein Modell erreichen
        // (ein Modellfeld im Body ließe sonst laden und verdrängen)
        *req.body_mut() = axum::body::Body::empty();
        return next.run(req).await;
    }

    let key = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    let Some(key) = key else {
        return error_response(StatusCode::UNAUTHORIZED, &crate::tr!("deny.key_missing"));
    };
    match st.db.authenticate(key) {
        Ok(Ok(caller)) => {
            // Meldungen an das Programm des Nutzers in der Sprache des Key-Inhabers
            let lang = match caller.user_id {
                Some(id) => st
                    .db
                    .language(id)
                    .unwrap_or_else(|_| crate::i18n::Lang::install()),
                None => crate::i18n::Lang::install(),
            };
            req.extensions_mut().insert(caller);
            crate::i18n::scope(lang, next.run(req)).await
        }
        Ok(Err(reason)) => error_response(StatusCode::UNAUTHORIZED, &crate::tr!(reason)),
        Err(e) => {
            tracing::error!("{}", crate::l!("Key-Prüfung: {e:#}", "key check: {e:#}"));
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &crate::tr!("err.internal"),
            )
        }
    }
}

/// Technische Informationen und Zustand der Backends sehen nur Administratoren.
async fn status(State(st): State<AppState>, Extension(caller): Extension<Caller>) -> Response {
    if !(caller.is_admin || caller.is_super) {
        return error_response(StatusCode::FORBIDDEN, &crate::tr!("deny.admins_only"));
    }
    Json(st.sched.snapshot()).into_response()
}

async fn vllm(
    State(st): State<AppState>,
    Extension(caller): Extension<Caller>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().strip_prefix("/vllm").unwrap_or("/").to_string();
    // Entwickler- und Verwaltungsendpunkte von vLLM
    if blocked(Engine::Vllm, &path) {
        return openai_error(StatusCode::FORBIDDEN, &crate::tr!("deny.vllm_instances"));
    }
    if method == Method::GET && matches!(path.as_str(), "/models" | "/v1/models") {
        // Gestoppte Instanzen können nicht antworten; die Liste kommt deshalb vom Proxy.
        let visible = match Visibility::of(&st, &caller) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let data: Vec<Value> = st
            .sched
            .catalog_models(Engine::Vllm)
            .into_iter()
            .filter(|id| visible.allows(&st, Engine::Vllm, id))
            .map(|id| json!({ "id": id, "object": "model", "owned_by": "vllm" }))
            .collect();
        return Json(json!({ "object": "list", "data": data })).into_response();
    }
    handle(
        st,
        Some(caller),
        Engine::Vllm,
        path,
        uri.query(),
        method,
        headers,
        body,
    )
    .await
}

async fn ollama(
    State(st): State<AppState>,
    caller: Option<Extension<Caller>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_string();
    // Ein Browser auf der Wurzel bekommt die Oberfläche; Ollama-Clients erwarten hier die API.
    if path == "/"
        && method == Method::GET
        && headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|a| a.contains("text/html"))
    {
        return axum::response::Redirect::temporary("/omega/").into_response();
    }
    ollama_at(st, caller, method, path, uri.query(), headers, body).await
}

/// Die Ollama-API unter /ollama, wie llama.cpp und vLLM unter ihren Pfaden. An der Wurzel bleibt
/// sie für bestehende Anwendungen erhalten.
async fn ollama_prefixed(
    State(st): State<AppState>,
    caller: Option<Extension<Caller>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let rest = uri.path().strip_prefix("/ollama").unwrap_or("");
    let path = if rest.is_empty() {
        "/".to_string()
    } else {
        rest.to_string()
    };
    ollama_at(st, caller, method, path, uri.query(), headers, body).await
}

#[allow(clippy::too_many_arguments)]
async fn ollama_at(
    st: AppState,
    caller: Option<Extension<Caller>>,
    method: Method,
    path: String,
    query: Option<&str>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if blocked(Engine::Ollama, &path) {
        let message = if path.starts_with("/api/blobs")
            || matches!(
                path.as_str(),
                "/api/pull" | "/api/push" | "/api/delete" | "/api/copy" | "/api/create"
            ) {
            crate::tr!("deny.models_admin")
        } else {
            crate::tr!("deny.ollama_endpoint", path = path)
        };
        return error_response(StatusCode::FORBIDDEN, &message);
    }
    if let Some(Extension(caller)) = &caller
        && method == Method::GET
    {
        match path.as_str() {
            "/api/tags" | "/api/ps" => {
                return merged_list(&st, caller, Engine::Ollama, &path, "models").await;
            }
            "/v1/models" => return merged_list(&st, caller, Engine::Ollama, &path, "data").await,
            _ => {}
        }
        // Ein einzelnes Modell wie in der Liste: Ollama selbst nennte jedes installierte, auch
        // verborgene und solche außerhalb des Kontingents
        if let Some(id) = path.strip_prefix("/v1/models/") {
            let visible = match Visibility::of(&st, caller) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let known = st
                .sched
                .catalog_models(Engine::Ollama)
                .iter()
                .any(|m| m == id);
            if known && visible.allows(&st, Engine::Ollama, id) {
                return Json(
                    json!({ "id": id, "object": "model", "created": 0, "owned_by": "library" }),
                )
                .into_response();
            }
            return openai_error(
                StatusCode::NOT_FOUND,
                &crate::tr!("deny.unknown_model", model = id),
            );
        }
    }
    handle(
        st,
        caller.map(|c| c.0),
        Engine::Ollama,
        path,
        query,
        method,
        headers,
        body,
    )
    .await
}

async fn llamacpp(
    State(st): State<AppState>,
    Extension(caller): Extension<Caller>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri
        .path()
        .strip_prefix("/llamacpp")
        .unwrap_or("/")
        .to_string();
    // POST /props ändert Einstellungen des Servers (mit --props), POST /lora-adapters die
    // LoRA-Skalen für alle; lesen bleibt erlaubt
    let routed = decoded_path(&path);
    if blocked(Engine::LlamaCpp, &path)
        || (method == Method::POST
            && ["/props", "/lora-adapters"]
                .iter()
                .any(|p| path == *p || routed == *p))
    {
        return openai_error(StatusCode::FORBIDDEN, &crate::tr!("deny.load_managed"));
    }
    if method == Method::GET && matches!(path.as_str(), "/models" | "/v1/models") {
        return merged_list(&st, &caller, Engine::LlamaCpp, &path, "data").await;
    }
    handle(
        st,
        Some(caller),
        Engine::LlamaCpp,
        path,
        uri.query(),
        method,
        headers,
        body,
    )
    .await
}

/// Uncensored Modelle erreicht nur ein uncensored Key, und ein uncensored Key erreicht nur sie;
/// Super-Keys dürfen alles (siehe [`crate::uncensored`])
fn uncensored_matches(caller: &Caller, model_uncensored: bool) -> bool {
    caller.is_super || caller.uncensored == model_uncensored
}

/// Prüft ein Modell gegen die Art des Keys; die Antwort verrät einem normalen Key nicht, dass es
/// das Modell als uncensored gibt
#[allow(clippy::result_large_err)]
fn check_uncensored(
    st: &AppState,
    caller: &Caller,
    engine: Engine,
    model: &str,
) -> Result<(), Response> {
    if caller.is_super {
        return Ok(());
    }
    let full = format!("{}/{}", engine.as_str(), normalize_model(engine, model));
    let marked = st.db.is_uncensored_model(&full).map_err(|e| {
        tracing::error!("uncensored: {e:#}");
        engine_error(
            engine,
            StatusCode::INTERNAL_SERVER_ERROR,
            &crate::tr!("err.internal"),
        )
    })?;
    if uncensored_matches(caller, marked) {
        return Ok(());
    }
    let message = if caller.uncensored {
        crate::tr!("deny.unc_only", model = model)
    } else {
        crate::tr!("deny.not_for_key", model = model)
    };
    Err(engine_error(engine, StatusCode::FORBIDDEN, &message))
}

/// Was ein Key gerade sehen darf: Modelle, die exklusive Nutzung, Modellzeitfenster und sein
/// Kontingent (Gültigkeit, Nutzungszeiten, Modelle) jetzt zulassen und die zur Art des Keys
/// passen (uncensored oder nicht). Super-Keys sehen alles.
pub(crate) struct Visibility<'a> {
    caller: &'a Caller,
    quota: Option<Quota>,
    /// Die uncensored Modelle als engine/modell
    uncensored: Vec<String>,
}

impl<'a> Visibility<'a> {
    #[allow(clippy::result_large_err)]
    pub(crate) fn of(st: &AppState, caller: &'a Caller) -> Result<Self, Response> {
        let quota = if caller.is_super {
            None
        } else {
            quota_for(st, caller).map_err(|(status, m)| error_response(status, &m))?
        };
        let uncensored = st.db.uncensored_models().map_err(|e| {
            tracing::error!("uncensored: {e:#}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &crate::tr!("err.internal"),
            )
        })?;
        Ok(Self {
            caller,
            quota,
            uncensored,
        })
    }

    pub(crate) fn allows(&self, st: &AppState, engine: Engine, model: &str) -> bool {
        if self.caller.is_super {
            return true;
        }
        let full = format!("{}/{}", engine.as_str(), normalize_model(engine, model));
        uncensored_matches(self.caller, self.uncensored.contains(&full))
            && st.sched.check_access(self.caller, engine, model).is_ok()
            && self
                .quota
                .as_ref()
                .is_none_or(|q| q.check_access(&full, Local::now()).is_ok())
    }
}

/// Modelllisten aller Rechner zu einer zusammenführen und auf die Modelle beschränken, die der
/// Key gerade nutzen darf. Rechner, die beim letzten Abgleich nicht erreichbar waren, werden
/// übersprungen, die übrigen gleichzeitig gefragt.
async fn merged_list(
    st: &AppState,
    caller: &Caller,
    engine: Engine,
    path: &str,
    field: &str,
) -> Response {
    let visible = match Visibility::of(st, caller) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let nodes = st.sched.reachable_nodes_with(engine);
    // Sind alle Rechner mit dieser Engine aus dem Pool genommen, gibt es gerade keine Modelle.
    if nodes.is_empty()
        && st
            .sched
            .nodes_with(engine)
            .into_iter()
            .all(|i| st.sched.is_out_of_pool(i))
    {
        let mut empty = json!({ field: [] });
        if field == "data" {
            empty["object"] = json!("list");
        }
        return Json(empty).into_response();
    }
    let lists = join_all(nodes.into_iter().map(|node| async move {
        let base = st
            .sched
            .engine_url(node, engine)
            .expect("Engine konfiguriert");
        let request = st
            .http
            .get(format!("{base}{path}"))
            .timeout(Duration::from_secs(10));
        match request.send().await {
            Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
            Ok(r) => {
                tracing::warn!("{base}{path}: {}", r.status());
                None
            }
            Err(e) => {
                tracing::warn!("{base}{path}: {e}");
                None
            }
        }
    }))
    .await;

    let mut merged: Option<Value> = None;
    for mut v in lists.into_iter().flatten() {
        match &mut merged {
            None => merged = Some(v),
            Some(m) => {
                let items = v
                    .get_mut(field)
                    .and_then(Value::as_array_mut)
                    .map(std::mem::take);
                if let (Some(target), Some(items)) =
                    (m.get_mut(field).and_then(Value::as_array_mut), items)
                {
                    for item in items {
                        let id = |v: &Value| v.get("name").or(v.get("id")).cloned();
                        if !target.iter().any(|t| id(t) == id(&item)) {
                            target.push(item);
                        }
                    }
                }
            }
        }
    }
    match merged {
        Some(mut v) => {
            if let Some(items) = v.get_mut(field).and_then(Value::as_array_mut) {
                items.retain(|item| {
                    let name = item
                        .get("name")
                        .or(item.get("id"))
                        .or(item.get("model"))
                        .and_then(Value::as_str);
                    name.is_some_and(|n| visible.allows(st, engine, n))
                });
            }
            Json(v).into_response()
        }
        None => engine_error(
            engine,
            StatusCode::BAD_GATEWAY,
            &crate::tr!("deny.backend_down"),
        ),
    }
}

/// Das Kontingent des Keys, sofern es gilt. Ein Kontingent gilt nur, solange der Inhaber des Keys
/// dazugehört; Keys ohne Inhaber hat der Betreiber dem Kontingent direkt zugeordnet.
fn quota_for(st: &AppState, caller: &Caller) -> Result<Option<Quota>, (StatusCode, String)> {
    let Some(id) = caller.quota_id.filter(|_| !caller.is_super) else {
        return Ok(None);
    };
    let q = match st.db.quota(id) {
        Ok(Some(q)) => q,
        Ok(None) => {
            return Err((StatusCode::FORBIDDEN, crate::tr!("deny.quota_gone")));
        }
        Err(e) => {
            tracing::error!("{}", crate::l!("Kontingent: {e:#}", "quota: {e:#}"));
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                crate::tr!("err.internal"),
            ));
        }
    };
    if let Some(user) = caller.user_id {
        let assigned = match (q.group_id, q.user_id) {
            (Some(g), _) => caller.groups.contains(&g),
            (_, Some(u)) => u == user,
            _ => true,
        };
        if !assigned {
            let m = crate::tr!("deny.quota_unassigned", quota = q.name);
            return Err((StatusCode::FORBIDDEN, m));
        }
    }
    Ok(Some(q))
}

fn denial(engine: Engine, d: Denial) -> Response {
    match d {
        Denial::Forbidden(m) => engine_error(engine, StatusCode::FORBIDDEN, &m),
        Denial::Exhausted(m) => engine_error(engine, StatusCode::TOO_MANY_REQUESTS, &m),
    }
}

/// Prüft das Kontingent und zählt die Anfrage. Liefert den Zeitpunkt, in dessen Zeiträume die
/// Anfrage und später ihre Token gebucht werden.
#[allow(clippy::result_large_err)]
fn admit(
    st: &AppState,
    caller: &Caller,
    engine: Engine,
    model: &str,
) -> Result<DateTime<Local>, Response> {
    let now = Local::now();
    let internal = |e: anyhow::Error| {
        tracing::error!("{}", crate::l!("Kontingent: {e:#}", "quota: {e:#}"));
        engine_error(
            engine,
            StatusCode::INTERNAL_SERVER_ERROR,
            &crate::tr!("err.internal"),
        )
    };
    let quota = quota_for(st, caller).map_err(|(status, m)| engine_error(engine, status, &m))?;
    if let Some(q) = &quota {
        let model = format!("{}/{}", engine.as_str(), normalize_model(engine, model));
        q.check_access(&model, now).map_err(|d| denial(engine, d))?;
    }
    match st
        .db
        .begin_request(caller.key_id, caller.user_id, quota.as_ref(), now)
        .map_err(internal)?
    {
        Ok(()) => Ok(now),
        Err(d) => Err(denial(engine, d)),
    }
}

/// Optionen, mit denen Ollama ein Modell anders lädt (Kontext, Verteilung auf GPU und CPU,
/// Speicherabbildung). Ollama lüde es dann am Scheduler vorbei neu und belegte womöglich mehr
/// Speicher, als der Rechner hat; den Kontext legt OLLAMA_CONTEXT_LENGTH fest.
const OLLAMA_LOAD_OPTIONS: &[&str] = &[
    "num_ctx",
    "num_batch",
    "num_gpu",
    "main_gpu",
    "low_vram",
    "num_thread",
    "use_mmap",
    "use_mlock",
    "numa",
    "vocab_only",
];

/// Entfernt die Ladeoptionen aus `options`; liefert, ob sich etwas geändert hat.
fn strip_load_options(obj: &mut serde_json::Map<String, Value>) -> bool {
    let Some(Value::Object(options)) = obj.get_mut("options") else {
        return false;
    };
    let before = options.len();
    options.retain(|k, _| !OLLAMA_LOAD_OPTIONS.contains(&k.as_str()));
    options.len() != before
}

/// Ein Feldname, den Go genau so liest, wie der Proxy ihn prüft: alle Felder der Ollama- und der
/// OpenAI-API sind snake_case
fn canonical_key(key: &str) -> bool {
    key.bytes()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

/// Ob die Query einen Parameter `model` oder `autoload` enthält, auch kodiert oder in anderer
/// Schreibung
fn llamacpp_query_rejected(query: &str) -> bool {
    query.split(['&', ';']).any(|pair| {
        let name = pair.split('=').next().unwrap_or("").replace('+', " ");
        let name = decoded_path(&name).trim().to_ascii_lowercase();
        matches!(name.as_str(), "model" | "autoload")
    })
}

fn is_openai_path(engine: Engine, path: &str) -> bool {
    path.starts_with("/v1/") || (engine != Engine::Ollama && !path.starts_with("/api/"))
}

/// Streaming-Antworten nennen Token-Zahlen nur, wenn der Client sie anfordert — für die
/// Abrechnung darf der Proxy das nicht abschaltbar lassen: bei gestreamten Anfragen im
/// OpenAI-Format steht `include_usage` am Ende immer auf `true`. Eigene Zusatzoptionen des
/// Clients bleiben erhalten; ein Wert, der kein Objekt ist, wird ersetzt, denn Nutzung kann er
/// keine enthalten.
fn force_stream_usage(
    engine: Engine,
    path: &str,
    obj: &mut serde_json::Map<String, Value>,
) -> bool {
    // Die Anthropic-API (/v1/messages) kennt stream_options nicht und meldet die Token selbst
    if !is_openai_path(engine, path) || path.starts_with("/v1/messages") {
        return false;
    }
    // Die bloße Absicht zu streamen genügt: Werte, die eine Engine als wahr liest (1, "true"),
    // dürfen der Erzwingung nicht ausweichen. Strenge Engines weisen solche Werte selbst zurück.
    match obj.get("stream") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => return false,
        _ => {}
    }
    if obj
        .get("stream_options")
        .and_then(|o| o.get("include_usage"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return false;
    }
    let mut opts = match obj.remove("stream_options") {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    opts.insert("include_usage".into(), Value::Bool(true));
    obj.insert("stream_options".into(), Value::Object(opts));
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle(
    st: AppState,
    caller: Option<Caller>,
    engine: Engine,
    path: String,
    query: Option<&str>,
    method: Method,
    headers: HeaderMap,
    mut body: Bytes,
) -> Response {
    if !method_allowed(&method) {
        return engine_error(
            engine,
            StatusCode::METHOD_NOT_ALLOWED,
            &crate::tr!("deny.method", method = method.as_str()),
        );
    }
    // Aufgezeichnet wird die Anfrage, wie der Client sie geschickt hat.
    let original = body.clone();
    let mut json_body = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<Value>(&body).ok()
    };
    // Ollama (Go) ordnet Feldnamen ohne Rücksicht auf Groß- und Kleinschreibung zu, sogar mit
    // Unicode-Faltung: `Options` oder `Model` kämen an allen Prüfungen vorbei.
    if engine == Engine::Ollama
        && let Some(Value::Object(obj)) = &json_body
        && !obj.keys().all(|k| canonical_key(k))
    {
        return error_response(StatusCode::BAD_REQUEST, &crate::tr!("deny.field_case"));
    }
    // llama-server nimmt bei GET das Modell aus der Query und lädt mit ?autoload=true selbst,
    // beides am Scheduler vorbei
    if engine == Engine::LlamaCpp && query.is_some_and(llamacpp_query_rejected) {
        return openai_error(StatusCode::BAD_REQUEST, &crate::tr!("deny.query_model"));
    }
    let model = json_body
        .as_ref()
        .and_then(|v| v.get("model"))
        .and_then(Value::as_str)
        .map(str::to_string);
    // Ohne Modellfeld wären Kontingent, Modellfreigabe, Zeitplan und Zählung umgangen:
    // llama-server rechnet dann auf dem standardmäßig geladenen Modell. Die Ausnahmen gelten in
    // der ankommenden wie in der dekodierten Form; beide erreichen an der Engine denselben Pfad.
    if model.is_none()
        && method == Method::POST
        && !model_optional(engine, &path)
        && !model_optional(engine, &decoded_path(&path))
    {
        return engine_error(
            engine,
            StatusCode::BAD_REQUEST,
            &crate::tr!("deny.model_missing"),
        );
    }

    let mut target = None;
    let mut guard = None;
    let mut waited = None;
    let mut counted = None;
    // Solange die Engine nicht geantwortet hat, bucht dieser Wächter die Anfrage beim
    // Verlassen zurück — auch dann, wenn der Handler mitten im Warten abgebrochen wird.
    let mut count: Option<RequestCount> = None;
    // Super-Keys werden keinem Kontingent belastet.
    let quota_id = caller
        .as_ref()
        .filter(|c| !c.is_super)
        .and_then(|c| c.quota_id);
    let user_id = caller.as_ref().and_then(|c| c.user_id);
    if let Some(model) = &model {
        // /api/show liest nur Metadaten, braucht kein geladenes Modell und zählt nicht.
        let inference = !(engine == Engine::Ollama && path == "/api/show");
        // Super-Keys dürfen notfalls auch gepinnte Modelle verdrängen.
        let override_pins = caller.as_ref().is_some_and(|c| c.is_super);

        // Exklusive Nutzung und Modellzeitfenster, dann das Kontingent; alles, bevor ein Modell
        // geladen wird
        if let Some(caller) = &caller {
            if let Err(response) = check_uncensored(&st, caller, engine, model) {
                return response;
            }
            if let Err(message) = st.sched.check_access(caller, engine, model) {
                return engine_error(engine, StatusCode::FORBIDDEN, &message);
            }
            if inference {
                match admit(&st, caller, engine, model) {
                    Ok(t) => {
                        counted = Some(t);
                        count = Some(RequestCount::new(
                            st.db.clone(),
                            caller.key_id,
                            user_id,
                            quota_id,
                            t,
                        ));
                    }
                    Err(response) => return response,
                }
            } else {
                // Metadaten nur für Modelle, die der Key auch nutzen darf
                match Visibility::of(&st, caller) {
                    Ok(v) if v.allows(&st, engine, model) => {}
                    Ok(_) => {
                        return engine_error(
                            engine,
                            StatusCode::FORBIDDEN,
                            &crate::tr!("deny.not_for_key", model = model),
                        );
                    }
                    Err(response) => return response,
                }
            }
        }
        // Eine Anfrage, die die Engine nicht erreicht, zählt nicht. Auf Fehlerpfaden buchen
        // wir sofort zurück; für Abbrüche sorgt der Wächter beim Verlassen des Handlers.
        let mut refund = || {
            if let Some(c) = count.as_mut() {
                c.refund();
            }
        };

        let key = match st.sched.locate(engine, model, override_pins).await {
            Ok(key) => key,
            Err(e) => {
                refund();
                return engine_error(engine, sched_status(&e), &e.to_string());
            }
        };
        target = st.sched.model_url(&key);
        if inference {
            match st.sched.acquire(key, override_pins).await {
                Ok(g) => {
                    waited = Some(g.waited);
                    guard = Some(g);
                }
                Err(e) => {
                    refund();
                    return engine_error(engine, sched_status(&e), &e.to_string());
                }
            }
        }
    }

    // Wenige, gezielte Änderungen an der Anfrage; alles andere geht unverändert durch. Geprüft
    // wird der Pfad, wie ihn die Engine nach dem Dekodieren sieht.
    if let Some(Value::Object(obj)) = &mut json_body {
        let routed = decoded_path(&path);
        let mut changed = false;
        if engine == Engine::Ollama
            && guard.is_some()
            && (routed.starts_with("/api/") || routed.starts_with("/v1/"))
        {
            // Entladen entscheidet der Proxy, nicht der Client — auch über die OpenAI-kompatiblen
            // Endpunkte, die keep_alive ebenfalls aus dem Body lesen.
            obj.insert("keep_alive".into(), json!(-1));
            changed = true;
        }
        if engine == Engine::Ollama && strip_load_options(obj) {
            changed = true;
        }
        // Slots von llama-server teilen sich alle Keys; welchen eine Anfrage nimmt, entscheidet
        // der Server
        if engine == Engine::LlamaCpp
            && (obj.remove("id_slot").is_some() | obj.remove("slot_id").is_some())
        {
            changed = true;
        }
        if force_stream_usage(engine, &routed, obj) {
            changed = true;
        }
        if changed {
            body = Bytes::from(serde_json::to_vec(obj).expect("JSON serialisierbar"));
        }
    }

    // Ohne Modell geht die Anfrage an den ersten Rechner. vLLM hat keine gemeinsame Adresse.
    if target.is_none() && engine == Engine::Vllm {
        if path == "/health" {
            return StatusCode::OK.into_response();
        }
        return openai_error(StatusCode::BAD_REQUEST, &crate::tr!("deny.model_missing"));
    }
    let target = target.or_else(|| {
        // Lieber ein erreichbarer Rechner im Pool
        let node = st
            .sched
            .reachable_nodes_with(engine)
            .first()
            .or(st.sched.nodes_with(engine).first())
            .copied()?;
        st.sched.engine_url(node, engine).map(str::to_string)
    });
    let Some(base) = target else {
        return engine_error(
            engine,
            StatusCode::NOT_FOUND,
            &crate::tr!("deny.engine_missing"),
        );
    };
    let url = match query {
        Some(q) => format!("{base}{path}?{q}"),
        None => format!("{base}{path}"),
    };
    // Sicherheitshalber noch einmal die URL prüfen, so wie reqwest sie schicken würde: der Pfad
    // muss unverändert ankommen, sonst könnte die Blockliste ein anderes Pfadstück gesehen haben.
    match reqwest::Url::parse(&format!("http://engine{path}")) {
        Ok(parsed) if parsed.path() == path && !unsafe_path(&path) => {}
        _ => {
            tracing::warn!(
                "{}",
                crate::l!(
                    "{url}: Pfad ändert sich beim Parsen",
                    "{url}: path changes when parsed"
                )
            );
            return engine_error(
                engine,
                StatusCode::BAD_REQUEST,
                &crate::tr!("deny.bad_path"),
            );
        }
    }

    // Nur gezählte Anfragen an ein Modell werden aufgezeichnet.
    let capture = match (&caller, counted) {
        (Some(c), Some(at)) => match st.db.reserve_recording(c.key_id) {
            Ok(slot) => slot.map(|(recording_id, seq)| Capture {
                recording_id,
                seq,
                at,
                endpoint: format!("{} {path}", engine.as_str()),
                model: model.clone(),
                request: original.to_vec(),
                response: Vec::new(),
                limit: st.recorder.cfg.max_entry_kb * 1024,
            }),
            Err(e) => {
                tracing::warn!("{}", crate::l!("Aufzeichnung: {e:#}", "recording: {e:#}"));
                None
            }
        },
        _ => None,
    };

    let usage = Usage {
        key_id: caller.as_ref().map(|c| c.key_id).unwrap_or(0),
        user_id,
        engine: engine.as_str(),
        model,
        path: path.clone(),
        quota_id,
        wait_load_ms: waited.map(|w| w.loading.as_millis() as u64),
        wait_queue_ms: waited.map(|w| w.queued.as_millis() as u64),
        counted_at: counted,
        ..Default::default()
    };
    // Unauthentifizierte Statusabfragen ("/", /api/version) werden nicht verbucht.
    let db = st.db.clone();
    let record = caller.is_some();
    let recorder = st.recorder.clone();
    forward(
        &st.http,
        db,
        Forward {
            method,
            url,
            headers,
            body,
            usage,
            guard,
            engine,
            record,
            capture,
            recorder,
            count,
        },
    )
    .await
}

fn sched_status(e: &SchedError) -> StatusCode {
    match e {
        SchedError::UnknownModel(_) => StatusCode::NOT_FOUND,
        SchedError::Timeout(_) | SchedError::CardsFull(..) | SchedError::OutOfPool(_) => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        SchedError::LoadFailed(_) => StatusCode::BAD_GATEWAY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_paths_pass() {
        for path in [
            "/",
            "/api/generate",
            "/api/chat",
            "/api/version",
            "/v1/chat/completions",
            "/v1/models",
            "/completion",
            "/props",
            // Modellnamen dürfen Punkte enthalten, nur keine Segmente "." und ".."
            "/models/qwen2.5-0.5b-instruct",
            "/api/show/gemma3n:e2b",
            "/v1/models/meta-llama/Llama-3-8B",
        ] {
            assert!(!unsafe_path(path), "{path} muss erlaubt sein");
        }
    }

    #[test]
    fn dot_segments_are_rejected() {
        // Die Umgehungen aus der Prüfung: reqwest normalisiert all diese Pfade auf gesperrte
        // Verwaltungsendpunkte, obwohl die Blockliste den ankommenden Pfad prüft.
        for path in [
            "/foo/../api/delete",
            "/foo/./../api/pull",
            "/%2e%2e/%2e%2e/api/pull",
            "/%2E%2E/api/delete",
            "/v1/../models/load",
            "/x/../collective_rpc",
            "/..%2fapi/pull",
            "/%2e/api/push",
            "/a/..",
            "/..",
        ] {
            assert!(unsafe_path(path), "{path} muss abgelehnt werden");
        }
    }

    #[test]
    fn separators_and_control_chars_are_rejected() {
        assert!(unsafe_path("/a//b"), "doppelter Schrägstrich");
        assert!(
            unsafe_path("/foo\\..\\api\\delete"),
            "Rückwärtsschrägstrich liest der url-Krate als Trenner"
        );
        assert!(unsafe_path("/a%00b"), "NUL");
        assert!(unsafe_path("/a%0d%0ab"), "Wagenrücklauf und Zeilenvorschub");
    }

    #[test]
    fn decoded_path_matches_the_url_parser() {
        assert_eq!(decoded_path("/%2e%2e/api/pull"), "/../api/pull");
        assert_eq!(decoded_path("/%2E%2E/x"), "/../x");
        // Einzelne Eskapes bleiben erhalten, die der url-Krate im Pfad lässt
        assert_eq!(decoded_path("/a%20b"), "/a b");
        // Kein Eskape: unverändert, auch bei ungültigen Eskapes
        assert_eq!(decoded_path("/%zz/x"), "/%zz/x");
        assert_eq!(decoded_path("/%41"), "/A");
    }

    #[test]
    fn blocklist_hits_encoded_endpoints() {
        // Engines routen nach dem Dekodieren (gin: URL.Path). Diese Pfade kommen bei reqwest
        // unverändert an, treffen an der Engine aber die gesperrten Endpunkte.
        for path in [
            "/%61pi/delete",
            "/api%2Fpull",
            "/api%2fpull",
            "/%61pi%2Fpull",
            "/%61pi/blobs/sha256:1234",
            "/%61pi/create",
            // Konto bei ollama.com und Cloud-Routen neuerer Versionen
            "/api/me",
            "/api/signout",
            "/api/user/keys/abc",
            "/api/status",
            "/api/balance",
            "/api/usage",
            "/api/experimental/web_search",
            "/api/experimental/web_fetch",
            "/api/show/qwen3:0.6b",
            // Erlaubte Pfade in kodierter Form erreichen die Erlaubnisliste nicht
            "/%61pi/chat",
            "/v1%2fchat/completions",
        ] {
            assert!(blocked(Engine::Ollama, path), "{path} muss gesperrt sein");
        }
        for path in [
            "/%6dodels/load",
            "/models%2Fload",
            "/models%2funload",
            "/%73lots",
            "/slots%2F1",
            "/lora",
            "/save",
            "/load",
            "/%6cora",
        ] {
            assert!(blocked(Engine::LlamaCpp, path), "{path} muss gesperrt sein");
        }
        for path in [
            "/%63ollective_rpc",
            "/upd%61te_weights",
            "/%73leep",
            "/load_lora_adapter",
            "/v1/load_lora_adapter",
            "/v1/unload_lora_adapter",
            "/v1%2fload_lora_adapter",
            "/pause",
            "/abort_requests",
            "/start_weight_update",
            "/%70ause",
        ] {
            assert!(blocked(Engine::Vllm, path), "{path} muss gesperrt sein");
        }
    }

    #[test]
    fn blocklist_leaves_inference_alone() {
        for path in [
            "/api/generate",
            "/api/chat",
            "/api/tags",
            "/api/ps",
            "/api/show",
            "/api/embed",
            "/api/version",
            "/",
            "/v1/chat/completions",
            "/v1/models",
            "/v1/models/qwen3:0.6b",
            "/v1/messages",
        ] {
            assert!(!blocked(Engine::Ollama, path), "{path} muss frei sein");
        }
        for path in [
            "/completion",
            "/embedding",
            "/props",
            "/tokenize",
            "/v1/chat/completions",
        ] {
            assert!(!blocked(Engine::LlamaCpp, path), "{path} muss frei sein");
        }
        for path in [
            "/v1/chat/completions",
            "/v1/completions",
            "/v1/embeddings",
            "/tokenize",
            "/health",
        ] {
            assert!(!blocked(Engine::Vllm, path), "{path} muss frei sein");
        }
        // Doppelt kodiertes trifft die Endpunkte an der Engine nicht (Go dekodiert nur einmal);
        // bei llama.cpp bleibt es deshalb frei. Ollama kennt nur noch die Erlaubnisliste.
        assert!(!blocked(Engine::LlamaCpp, "/%2573lots"));
        assert!(!method_allowed(&Method::DELETE));
        assert!(!method_allowed(&Method::PUT));
        assert!(method_allowed(&Method::POST));
    }

    #[test]
    fn uncensored_models_only_with_uncensored_keys() {
        let caller = |is_super, uncensored| Caller {
            key_id: 1,
            is_super,
            quota_id: None,
            user_id: Some(1),
            is_admin: false,
            groups: Vec::new(),
            uncensored,
        };
        assert!(uncensored_matches(&caller(false, false), false));
        assert!(
            !uncensored_matches(&caller(false, false), true),
            "normaler Key"
        );
        assert!(uncensored_matches(&caller(false, true), true));
        assert!(
            !uncensored_matches(&caller(false, true), false),
            "uncensored Key"
        );
        assert!(uncensored_matches(&caller(true, false), true), "Super-Key");
        assert!(uncensored_matches(&caller(true, false), false));
    }

    #[test]
    fn ollama_keys_must_be_lowercase_ascii() {
        for key in ["model", "options", "keep_alive", "num_ctx", "top_k2"] {
            assert!(canonical_key(key), "{key} muss erlaubt sein");
        }
        // Go liest all diese als options, keep_alive bzw. model
        for key in [
            "Options",
            "OPTIONS",
            "Keep_alive",
            "\u{212a}eep_alive",
            "model\u{17f}",
            "Model",
            "keep-alive",
        ] {
            assert!(!canonical_key(key), "{key} muss abgelehnt werden");
        }
    }

    #[test]
    fn llamacpp_query_may_not_route_or_load() {
        for q in [
            "model=x",
            "autoload=true",
            "a=1&autoload=true",
            "%61utoload=true",
            "AUTOLOAD=1",
            "x=1;model=y",
            "model",
            "+model=x",
        ] {
            assert!(llamacpp_query_rejected(q), "{q} muss abgelehnt werden");
        }
        for q in ["", "fail_on_no_slot=1", "models=x", "a=model"] {
            assert!(!llamacpp_query_rejected(q), "{q} muss erlaubt sein");
        }
    }

    #[test]
    fn only_non_computing_endpoints_go_without_a_model() {
        // Fehlt das Modellfeld, lehnt der Proxy jede POST-Anfrage ab, außer an diesen Pfaden.
        // Rerank und die Anthropic-API von llama-server rechnen auf dem Standardmodell.
        for (engine, path) in [
            (Engine::LlamaCpp, "/tokenize"),
            (Engine::LlamaCpp, "/detokenize"),
            (Engine::LlamaCpp, "/apply-template"),
            (Engine::Vllm, "/tokenize"),
        ] {
            assert!(model_optional(engine, path), "{path} geht ohne Modell");
        }
        for (engine, path) in [
            (Engine::Ollama, "/api/generate"),
            (Engine::Ollama, "/api/show"),
            (Engine::LlamaCpp, "/completion"),
            (Engine::LlamaCpp, "/rerank"),
            (Engine::LlamaCpp, "/v1/rerank"),
            (Engine::LlamaCpp, "/v1/messages"),
            (Engine::LlamaCpp, "/props"),
            (Engine::Vllm, "/v1/chat/completions"),
        ] {
            assert!(!model_optional(engine, path), "{path} braucht ein Modell");
        }
    }

    fn forced(body: Value, engine: Engine, path: &str) -> Value {
        let Value::Object(mut obj) = body else {
            panic!("JSON-Objekt erwartet")
        };
        force_stream_usage(engine, path, &mut obj);
        Value::Object(obj)
    }

    #[test]
    fn stream_usage_cannot_be_switched_off() {
        // Die beiden Umgehungen aus der Prüfung: ohne erzwungene include_usage bliebe die
        // Antwort vollständig an, aber ohne Tokenzahlen, und das Token-Kontingent wäre leer.
        let v = forced(
            json!({"model": "m", "stream": true}),
            Engine::Vllm,
            "/v1/chat/completions",
        );
        assert_eq!(
            v["stream_options"]["include_usage"],
            json!(true),
            "ohne stream_options"
        );
        let v = forced(
            json!({"model": "m", "stream": true, "stream_options": {"include_usage": false}}),
            Engine::Vllm,
            "/v1/chat/completions",
        );
        assert_eq!(
            v["stream_options"]["include_usage"],
            json!(true),
            "include_usage: false"
        );
        let v = forced(
            json!({"stream": true, "stream_options": []}),
            Engine::Vllm,
            "/v1/chat/completions",
        );
        assert_eq!(
            v["stream_options"],
            json!({"include_usage": true}),
            "Nicht-Objekt-Wert"
        );
        // Zufriedenstellende Anfragen bleiben unangetastet, Zusatzoptionen bleiben erhalten
        let v = forced(
            json!({"stream": false}),
            Engine::Vllm,
            "/v1/chat/completions",
        );
        assert!(v.get("stream_options").is_none(), "ohne stream");
        let v = forced(
            json!({"stream": true, "stream_options": {"include_usage": true, "continuous_usage_stats": true}}),
            Engine::Vllm,
            "/v1/chat/completions",
        );
        assert_eq!(
            v["stream_options"],
            json!({"include_usage": true, "continuous_usage_stats": true})
        );
        let v = forced(
            json!({"stream": true, "stream_options": {"continuous_usage_stats": true}}),
            Engine::LlamaCpp,
            "/v1/chat/completions",
        );
        assert_eq!(
            v["stream_options"],
            json!({"continuous_usage_stats": true, "include_usage": true})
        );
        // Die Absicht zu streamen genügt, auch mit Werten, die eine lockere Engine als wahr liest;
        // strenge Engines wie vLLM und llama-server weisen solche body-Werte selbst zurück
        let v = forced(
            json!({"stream": "true"}),
            Engine::Vllm,
            "/v1/chat/completions",
        );
        assert_eq!(
            v["stream_options"]["include_usage"],
            json!(true),
            "stream als Zeichenkette"
        );
        let v = forced(json!({"stream": 1}), Engine::LlamaCpp, "/v1/completions");
        assert_eq!(
            v["stream_options"]["include_usage"],
            json!(true),
            "stream als Zahl"
        );
        // null und fehlend sind keine Streaming-Absicht
        let v = forced(
            json!({"stream": null}),
            Engine::Vllm,
            "/v1/chat/completions",
        );
        assert!(v.get("stream_options").is_none(), "stream: null");
    }

    #[test]
    fn ollama_load_options_are_removed() {
        let mut obj = json!({"model": "m", "options": {"num_ctx": 131072, "num_gpu": 99, "temperature": 0.2}})
            .as_object()
            .unwrap()
            .clone();
        assert!(strip_load_options(&mut obj));
        assert_eq!(
            obj["options"],
            json!({"temperature": 0.2}),
            "Sampling bleibt"
        );
        assert!(!strip_load_options(&mut obj), "nichts mehr zu entfernen");
        let mut none = json!({"model": "m"}).as_object().unwrap().clone();
        assert!(!strip_load_options(&mut none));
    }

    #[test]
    fn anthropic_api_gets_no_stream_options() {
        let v = forced(
            json!({"model": "m", "stream": true}),
            Engine::LlamaCpp,
            "/v1/messages",
        );
        assert!(v.get("stream_options").is_none());
    }

    #[test]
    fn stream_usage_left_alone_where_usage_is_not_included() {
        // Ollamas eigene API meldet Token in jedem letzten Chunk, ohne stream_options
        let v = forced(json!({"stream": true}), Engine::Ollama, "/api/chat");
        assert!(v.get("stream_options").is_none());
        // und Ollamas /v1 braucht sie, wie die anderen OpenAI-Endpunkte
        let v = forced(
            json!({"stream": true}),
            Engine::Ollama,
            "/v1/chat/completions",
        );
        assert_eq!(v["stream_options"]["include_usage"], json!(true));
    }

    // Die Schutzregeln beim Weiterleiten, mit dem ganzen Router und der Engine-Attrappe: Status
    // und was die Engine erreicht (oder eben nicht)

    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::{
        accounts::Role,
        i18n::Lang,
        quota::Limits,
        schedule::TimeSpec,
        testkit::{FakeEngine, Seen, TestProxy, config_with},
    };

    /// Meldung in der Sprache der Installation (die Test-Keys haben keine eigene)
    fn text(key: &str) -> String {
        Lang::install().tr(key, &[])
    }

    fn text_with(key: &str, name: &str, value: &str) -> String {
        Lang::install().tr(key, &[(name, &value as &dyn std::fmt::Display)])
    }

    /// Fehlermeldung im Format der Ollama- oder der OpenAI-API
    fn message(body: &Value) -> &str {
        body["error"]["message"]
            .as_str()
            .or(body["error"].as_str())
            .unwrap_or_else(|| panic!("keine Fehlermeldung: {body}"))
    }

    fn parse(body: &str) -> Value {
        serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.to_string()))
    }

    /// POST-Anfragen an diesen Pfad; der Abgleich des Schedulers fragt nur mit GET
    fn posted(p: &TestProxy, path: &str) -> usize {
        p.engine
            .seen(path)
            .iter()
            .filter(|s| s.method == "POST")
            .count()
    }

    /// Anfragen mit Prompt; das Laden durch den Scheduler schickt keinen
    fn prompted(p: &TestProxy, path: &str) -> Vec<Seen> {
        p.engine
            .seen(path)
            .into_iter()
            .filter(|s| s.body.get("prompt").is_some() || s.body.get("messages").is_some())
            .collect()
    }

    fn plain_quota(models: Option<&[&str]>, requests_per_day: Option<u64>) -> Quota {
        Quota {
            id: 0,
            name: "Kurs".into(),
            time: TimeSpec::default(),
            models: models.map(|m| m.iter().map(|s| s.to_string()).collect()),
            tokens: Limits::default(),
            requests: Limits {
                day: requests_per_day,
                ..Limits::default()
            },
            note: String::new(),
            owner_id: None,
            group_id: None,
            user_id: None,
            shared: false,
            uncensored: false,
            purpose: None,
        }
    }

    /// Key eines Benutzers an einem Kontingent
    fn quota_key(p: &TestProxy, quota: &Quota) -> String {
        let id = p.db().create_quota("system", quota).unwrap();
        let user = p.user("student", Role::User);
        p.db()
            .create_key("system", "kurs", false, Some(id), Some(user.id))
            .unwrap()
            .1
    }

    /// Adresse, an der nichts lauscht
    async fn closed_port() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        url
    }

    /// Ollama mit eigener Modellliste, das sich abschalten lässt: dann antwortet es mit 500 und
    /// Text statt JSON
    struct ListEngine {
        url: String,
        down: Arc<AtomicBool>,
    }

    impl ListEngine {
        async fn start(models: &'static [&'static str]) -> Self {
            let down = Arc::new(AtomicBool::new(false));
            let flag = down.clone();
            let app = Router::new().fallback(any(move |uri: Uri| {
                let flag = flag.clone();
                async move {
                    if flag.load(Ordering::SeqCst) {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "kaputt").into_response();
                    }
                    match uri.path() {
                        "/api/tags" => Json(json!({ "models": models.iter()
                            .map(|m| json!({ "name": m, "model": m, "size": 300u64 << 20 }))
                            .collect::<Vec<_>>() }))
                        .into_response(),
                        "/api/ps" => Json(json!({ "models": [] })).into_response(),
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Self { url, down }
        }
    }

    fn names(list: &Value, field: &str, name: &str) -> Vec<String> {
        let mut v: Vec<String> = list[field]
            .as_array()
            .unwrap_or_else(|| panic!("keine Liste: {list}"))
            .iter()
            .map(|m| m[name].as_str().unwrap().to_string())
            .collect();
        v.sort();
        v
    }

    #[tokio::test]
    async fn ollama_model_management_is_forbidden() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", true);
        for path in [
            "/ollama/api/pull",
            "/ollama/api/push",
            "/ollama/api/delete",
            "/ollama/api/copy",
            "/ollama/api/create",
            "/ollama/api/blobs/sha256:00",
            // auch an der Wurzel, ohne /ollama
            "/api/pull",
            "/api/delete",
        ] {
            let (status, _, body) = p
                .call(
                    "POST",
                    path,
                    Some(&key),
                    Some(json!({ "model": "smollm2:135m" })),
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
            assert_eq!(message(&body), text("deny.models_admin"), "{path}");
        }
        for path in [
            "/api/pull",
            "/api/push",
            "/api/delete",
            "/api/copy",
            "/api/create",
            "/api/blobs/sha256:00",
        ] {
            assert!(p.engine.seen(path).is_empty(), "{path} darf nicht ankommen");
        }
        assert!(p.engine.loaded().is_empty(), "nichts geladen");
    }

    #[tokio::test]
    async fn ollama_endpoints_outside_the_allow_list_are_forbidden() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", true);
        let (status, _, body) = p
            .call("POST", "/ollama/api/signout", Some(&key), Some(json!({})))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            message(&body),
            text_with("deny.ollama_endpoint", "path", "/api/signout")
        );
        // Auch GET, auch an der Wurzel; Konto, Websuche und Metadaten nur über /api/show
        for path in [
            "/api/me",
            "/api/experimental/web_search",
            "/api/show/smollm2:135m",
            "/ollama/api/status",
            "/v1/models/",
        ] {
            let (status, _, body) = p.call("GET", path, Some(&key), None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        }
        // Kodiert: Ollama dekodiert vor dem Routen, %61pi wäre dort /api
        for path in [
            "/ollama/%61pi/pull",
            "/%61pi/delete",
            "/ollama/api%2fpull",
            "/ollama/%61pi/chat",
        ] {
            let (status, body) = p
                .raw("POST", path, &key, r#"{"model":"smollm2:135m"}"#)
                .await;
            assert_eq!(status, 403, "{path}: {body}");
        }
        for path in [
            "/api/signout",
            "/api/me",
            "/api/pull",
            "/api/delete",
            "/api/chat",
        ] {
            assert!(p.engine.seen(path).is_empty(), "{path} darf nicht ankommen");
        }
        assert!(p.engine.loaded().is_empty());
    }

    #[tokio::test]
    async fn paths_that_change_when_normalised_are_rejected() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", true);
        for path in [
            "/ollama/api/../api/pull",
            "/ollama/api/%2e%2e/api/pull",
            "/ollama/api/%2E%2E/api/delete",
            "/ollama//api/tags",
            "/ollama/api\\tags",
            "/foo/../api/pull",
            "/ollama/api/./tags",
            "/llamacpp/v1/../models/load",
            "/llamacpp/x/%2e%2e/slots",
            "/vllm/v1/../sleep",
            "/vllm/x/%2e%2e/collective_rpc",
            "/ollama/api/chat%00",
        ] {
            let (status, body) = p
                .raw("POST", path, &key, r#"{"model":"smollm2:135m"}"#)
                .await;
            assert_eq!(status, 400, "{path}: {body}");
        }
        // Noch vor der Key-Prüfung
        let (status, body) = p.raw("GET", "/ollama/api/../api/tags", "falsch", "").await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(message(&parse(&body)), text("deny.bad_path"));
        for path in [
            "/api/pull",
            "/api/delete",
            "/models/load",
            "/slots",
            "/sleep",
            "/collective_rpc",
            "/api/chat",
        ] {
            assert!(p.engine.seen(path).is_empty(), "{path} darf nicht ankommen");
        }
        // /api/tags fragt nur der Abgleich beim Start ab
        assert_eq!(posted(&p, "/api/tags"), 0);
        assert!(p.engine.seen("/api/tags").len() <= 1);
    }

    #[tokio::test]
    async fn path_that_the_engine_client_would_rewrite_is_not_forwarded() {
        // Der url-Krate kodiert manche Zeichen beim Senden; dann sähe die Engine einen anderen
        // Pfad als die Blockliste. Die letzte Prüfung vor dem Senden fängt das ab.
        let p = TestProxy::start("").await;
        let key = p.key("admin", true);
        for path in ["/llamacpp/props\"{x}\"", "/llamacpp/a{b}"] {
            let (status, body) = p.raw("GET", path, &key, "").await;
            assert_eq!(status, 400, "{path}: {body}");
            assert_eq!(message(&parse(&body)), text("deny.bad_path"), "{path}");
        }
    }

    #[tokio::test]
    async fn llamacpp_load_slot_and_lora_endpoints_are_forbidden() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", true);
        for path in [
            "/llamacpp/models/load",
            "/llamacpp/models/unload",
            "/llamacpp/slots",
            "/llamacpp/slots/0?action=save",
            "/llamacpp/lora",
            "/llamacpp/save",
            "/llamacpp/load",
            "/llamacpp/%73lots",
            "/llamacpp/models%2Fload",
            // Einstellungen und LoRA-Skalen für alle ändern
            "/llamacpp/props",
            "/llamacpp/%70rops",
            "/llamacpp/lora-adapters",
        ] {
            let (status, body) = p
                .raw("POST", path, &key, r#"{"model":"smollm2-135m"}"#)
                .await;
            assert_eq!(status, 403, "{path}: {body}");
            assert_eq!(message(&parse(&body)), text("deny.load_managed"), "{path}");
        }
        // Gesperrt ist es auch lesend
        let (status, _, _) = p.call("GET", "/llamacpp/slots", Some(&key), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for path in [
            "/models/load",
            "/models/unload",
            "/slots",
            "/lora",
            "/props",
            "/lora-adapters",
        ] {
            assert_eq!(posted(&p, path), 0, "{path} darf nicht ankommen");
        }
        assert!(p.engine.seen("/slots").is_empty());
        assert!(p.engine.loaded().is_empty(), "nichts geladen");

        // Lesen bleibt erlaubt und geht an die Engine (GET /props fragt auch der Abgleich)
        let props = p.engine.seen("/props").len();
        let (status, _, body) = p.call("GET", "/llamacpp/props", Some(&key), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["role"], "router");
        p.call("GET", "/llamacpp/lora-adapters", Some(&key), None)
            .await;
        assert_eq!(p.engine.seen("/props").len(), props + 1);
        assert_eq!(p.engine.seen("/lora-adapters").len(), 1);
    }

    #[tokio::test]
    async fn vllm_developer_endpoints_and_requests_without_model() {
        // vLLM ohne Agent: was der Proxy selbst entscheidet, braucht keine Instanz
        let p = TestProxy::start("").await;
        let key = p.key("admin", true);
        for path in [
            "/vllm/sleep",
            "/vllm/collective_rpc",
            "/vllm/v1/load_lora_adapter",
            "/vllm/%73leep",
            "/vllm/v1%2fload_lora_adapter",
            "/vllm/pause",
        ] {
            let (status, body) = p
                .raw("POST", path, &key, r#"{"model":"qwen2.5-0.5b"}"#)
                .await;
            assert_eq!(status, 403, "{path}: {body}");
            assert_eq!(
                message(&parse(&body)),
                text("deny.vllm_instances"),
                "{path}"
            );
        }
        // Ohne Modell keine gemeinsame Adresse, auch nicht für /tokenize
        for path in ["/vllm/v1/chat/completions", "/vllm/tokenize"] {
            let (status, _, body) = p
                .call("POST", path, Some(&key), Some(json!({ "messages": [] })))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
            assert_eq!(message(&body), text("deny.model_missing"));
        }
        let (status, _, _) = p.call("GET", "/vllm/health", Some(&key), None).await;
        assert_eq!(status, StatusCode::OK, "/health beantwortet der Proxy");
        let (status, _, body) = p.call("GET", "/vllm/v1/models", Some(&key), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "object": "list", "data": [] }));
        let (status, _, body) = p
            .call(
                "POST",
                "/vllm/v1/chat/completions",
                Some(&key),
                Some(json!({ "model": "qwen2.5-0.5b", "messages": [] })),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(
            body["error"]["message"].is_string(),
            "OpenAI-Format: {body}"
        );
    }

    #[tokio::test]
    async fn only_inference_methods_are_forwarded() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", true);
        let body = json!({ "model": "smollm2:135m", "messages": [] });
        for method in ["DELETE", "PUT", "PATCH"] {
            let (status, _, v) = p
                .call(method, "/ollama/api/chat", Some(&key), Some(body.clone()))
                .await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}: {v}");
            assert_eq!(
                message(&v),
                text_with("deny.method", "method", method),
                "Ollama-Format"
            );
        }
        let (status, _, v) = p
            .call(
                "DELETE",
                "/llamacpp/completion",
                Some(&key),
                Some(json!({ "model": "smollm2-135m" })),
            )
            .await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert!(v["error"]["message"].is_string(), "OpenAI-Format: {v}");
        assert!(p.engine.seen("/api/chat").is_empty());
        assert!(p.engine.seen("/completion").is_empty());
        assert!(
            p.engine.loaded().is_empty(),
            "abgelehnt, bevor geladen wird"
        );
    }

    #[tokio::test]
    async fn ollama_field_names_must_be_canonical() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", true);
        // Go läse "Model" als model und "Options"/"Keep_alive" als die echten Felder
        for body in [
            json!({ "Model": "qwen3:0.6b", "model": "smollm2:135m", "messages": [] }),
            json!({ "model": "smollm2:135m", "prompt": "Hi", "Options": { "num_ctx": 99999 } }),
            json!({ "model": "smollm2:135m", "prompt": "Hi", "\u{212a}eep_alive": 0 }),
        ] {
            let (status, _, v) = p
                .call("POST", "/ollama/api/chat", Some(&key), Some(body.clone()))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {v}");
            assert_eq!(message(&v), text("deny.field_case"));
        }
        assert!(p.engine.seen("/api/chat").is_empty());
        assert!(p.engine.loaded().is_empty());
    }

    #[tokio::test]
    async fn llamacpp_query_may_not_name_or_autoload_a_model() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", true);
        for path in [
            "/llamacpp/props?model=smollm2-135m",
            "/llamacpp/props?autoload=true",
            "/llamacpp/props?%4dodel=smollm2-135m",
            "/llamacpp/props?a=1&%61utoload=1",
            "/llamacpp/v1/chat/completions?model=smollm2-135m",
        ] {
            let (status, body) = p.raw("GET", path, &key, "").await;
            assert_eq!(status, 400, "{path}: {body}");
            assert_eq!(message(&parse(&body)), text("deny.query_model"), "{path}");
        }
        // Der Abgleich fragt /props ohne Query ab; mit Query kam nichts an
        assert!(p.engine.seen("/props").iter().all(|s| s.query.is_none()));
        assert!(p.engine.seen("/v1/chat/completions").is_empty());
        // Die Modellliste beantwortet der Proxy selbst; die Query erreicht die Engine nicht
        let (status, _, body) = p
            .call("GET", "/llamacpp/v1/models?model=x", Some(&key), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(names(&body, "data", "id"), ["smollm2-135m"]);
        let seen = p.engine.seen("/v1/models");
        assert!(!seen.is_empty() && seen.iter().all(|s| s.query.is_none()));
        // Andere Parameter gehen durch
        let (status, _, _) = p
            .call("GET", "/llamacpp/props?fail_on_no_slot=1", Some(&key), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            p.engine.seen("/props").last().unwrap().query.as_deref(),
            Some("fail_on_no_slot=1")
        );
        assert!(p.engine.loaded().is_empty(), "nichts geladen");
    }

    #[tokio::test]
    async fn post_without_model_is_rejected_except_for_tokenizing() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", true);
        for (path, openai) in [
            ("/ollama/api/chat", false),
            ("/api/generate", false),
            ("/ollama/v1/chat/completions", false),
            ("/llamacpp/completion", true),
            ("/llamacpp/v1/chat/completions", true),
            ("/llamacpp/rerank", true),
        ] {
            let (status, _, v) = p
                .call(
                    "POST",
                    path,
                    Some(&key),
                    Some(json!({ "messages": [{ "role": "user", "content": "hi" }], "prompt": "hi" })),
                )
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {v}");
            assert_eq!(message(&v), text("deny.model_missing"), "{path}");
            assert_eq!(v["error"].is_object(), openai, "{path}: Format {v}");
        }
        // Auch ohne Body: das Modellfeld fehlt
        let (status, _, _) = p
            .call("POST", "/llamacpp/completion", Some(&key), None)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        for path in [
            "/api/chat",
            "/api/generate",
            "/v1/chat/completions",
            "/completion",
            "/rerank",
        ] {
            assert!(prompted(&p, path).is_empty(), "{path} darf nicht ankommen");
        }
        // /tokenize rechnet nichts und geht ohne Modell an die Engine
        let (status, _, v) = p
            .call(
                "POST",
                "/llamacpp/tokenize",
                Some(&key),
                Some(json!({ "content": "Hallo" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["tokens"], json!([1, 2, 3]));
        assert_eq!(
            p.engine.seen("/tokenize")[0].body,
            json!({ "content": "Hallo" })
        );
        assert!(p.engine.loaded().is_empty(), "nichts geladen");
    }

    #[tokio::test]
    async fn ollama_load_options_are_stripped_before_forwarding() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", false);
        let (status, _, v) = p
            .call(
                "POST",
                "/ollama/api/generate",
                Some(&key),
                Some(json!({
                    "model": "smollm2:135m", "prompt": "Hi", "stream": false, "keep_alive": 0,
                    "options": { "num_predict": 2, "num_ctx": 99999, "num_gpu": 0,
                                 "use_mmap": false, "temperature": 0.5 },
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let seen = prompted(&p, "/api/generate");
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0].body["options"],
            json!({ "num_predict": 2, "temperature": 0.5 }),
            "Sampling bleibt, Ladeoptionen nicht"
        );
        assert_eq!(
            seen[0].body["keep_alive"],
            json!(-1),
            "Entladen entscheidet der Proxy"
        );
        assert!(
            p.engine.loaded().contains(&"smollm2:135m".to_string()),
            "keep_alive 0 des Clients entlädt nicht"
        );
        // Auch über die OpenAI-kompatiblen Endpunkte
        let (status, _, v) = p
            .call(
                "POST",
                "/ollama/v1/chat/completions",
                Some(&key),
                Some(
                    json!({ "model": "smollm2:135m", "messages": [], "keep_alive": 0,
                             "options": { "num_ctx": 1 } }),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let seen = p.engine.seen("/v1/chat/completions");
        assert_eq!(seen[0].body["options"], json!({}));
        assert_eq!(seen[0].body["keep_alive"], json!(-1));
    }

    #[tokio::test]
    async fn llamacpp_slot_choice_is_removed_before_forwarding() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", false);
        let (status, _, v) = p
            .call(
                "POST",
                "/llamacpp/completion",
                Some(&key),
                Some(
                    json!({ "model": "smollm2-135m", "prompt": "Hi", "n_predict": 2,
                             "id_slot": 3, "slot_id": 1 }),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let seen = p.engine.seen("/completion");
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0].body,
            json!({ "model": "smollm2-135m", "prompt": "Hi", "n_predict": 2 })
        );
        // Geladen hat der Proxy, nicht die Engine von sich aus
        assert_eq!(p.engine.seen("/models/load").len(), 1);
    }

    #[tokio::test]
    async fn single_ollama_models_are_answered_by_the_proxy() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", false);
        for path in ["/ollama/v1/models/smollm2:135m", "/v1/models/smollm2:135m"] {
            let (status, _, v) = p.call("GET", path, Some(&key), None).await;
            assert_eq!(status, StatusCode::OK, "{path}: {v}");
            assert_eq!(v["id"], "smollm2:135m");
            assert_eq!(v["object"], "model");
        }
        let (status, _, v) = p
            .call("GET", "/ollama/v1/models/gibt-es-nicht", Some(&key), None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            message(&v),
            text_with("deny.unknown_model", "model", "gibt-es-nicht")
        );
        assert!(p.engine.seen("/v1/models/smollm2:135m").is_empty());
        assert!(p.engine.seen("/v1/models/gibt-es-nicht").is_empty());

        // Ein Key mit Kontingent sieht nur die freigegebenen Modelle
        let restricted = quota_key(&p, &plain_quota(Some(&["ollama/smollm2:135m"]), None));
        let (status, _, _) = p
            .call(
                "GET",
                "/ollama/v1/models/smollm2:135m",
                Some(&restricted),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, v) = p
            .call(
                "GET",
                "/ollama/v1/models/qwen3:0.6b",
                Some(&restricted),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "nicht freigegeben: {v}");
    }

    #[tokio::test]
    async fn restricted_key_sees_and_uses_only_its_models() {
        let p = TestProxy::start("").await;
        let key = quota_key(&p, &plain_quota(Some(&["ollama/smollm2:135m"]), None));
        for path in ["/ollama/api/tags", "/api/tags"] {
            let (status, _, v) = p.call("GET", path, Some(&key), None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(names(&v, "models", "name"), ["smollm2:135m"], "{path}");
        }
        let (_, _, v) = p.call("GET", "/ollama/v1/models", Some(&key), None).await;
        assert_eq!(
            v["data"],
            json!([]),
            "die Attrappe nennt unter /v1/models die Modelle von llama-server, nicht freigegeben"
        );
        let (status, _, v) = p.call("GET", "/llamacpp/v1/models", Some(&key), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["data"], json!([]), "llama-server ist nicht freigegeben");

        let (status, _, v) = p
            .call(
                "POST",
                "/ollama/api/generate",
                Some(&key),
                Some(json!({ "model": "qwen3:0.6b", "prompt": "Hi", "stream": false })),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        // Metadaten auch nur für freigegebene Modelle
        let (status, _, _) = p
            .call(
                "POST",
                "/ollama/api/show",
                Some(&key),
                Some(json!({ "model": "qwen3:0.6b" })),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(p.engine.seen("/api/show").is_empty());
        assert!(!p.engine.loaded().contains(&"qwen3:0.6b".to_string()));
        let (status, _, _) = p
            .call(
                "POST",
                "/ollama/api/show",
                Some(&key),
                Some(json!({ "model": "smollm2:135m" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(p.engine.seen("/api/show").len(), 1);
        assert!(p.engine.loaded().is_empty(), "/api/show lädt nichts");
    }

    #[tokio::test]
    async fn exhausted_quota_stops_requests_before_the_engine() {
        let p = TestProxy::start("").await;
        let key = quota_key(&p, &plain_quota(None, Some(1)));
        let body = json!({ "model": "smollm2:135m", "prompt": "Hi", "stream": false });
        let (status, _, v) = p
            .call(
                "POST",
                "/ollama/api/generate",
                Some(&key),
                Some(body.clone()),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let (status, _, v) = p
            .call("POST", "/ollama/api/generate", Some(&key), Some(body))
            .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{v}");
        assert_eq!(prompted(&p, "/api/generate").len(), 1);
    }

    #[tokio::test]
    async fn key_whose_quota_is_gone_is_refused() {
        let p = TestProxy::start("").await;
        let key = quota_key(&p, &plain_quota(None, None));
        // Wie nach dem Entfernen eines Kontingents, an dem der Key noch hängt
        p.db()
            .conn()
            .execute_batch(
                "PRAGMA foreign_keys = OFF;
                 UPDATE api_keys SET quota_id = 9999 WHERE name = 'kurs';
                 PRAGMA foreign_keys = ON;",
            )
            .unwrap();
        let (status, _, v) = p
            .call(
                "POST",
                "/ollama/api/generate",
                Some(&key),
                Some(json!({ "model": "smollm2:135m", "prompt": "Hi" })),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        assert_eq!(message(&v), text("deny.quota_gone"));
        let (status, _, v) = p.call("GET", "/ollama/api/tags", Some(&key), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "auch keine Liste: {v}");
        let (status, _, _) = p
            .call("GET", "/ollama/v1/models/smollm2:135m", Some(&key), None)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(p.engine.seen("/api/generate").is_empty());
        assert!(
            p.engine.seen("/api/tags").len() <= 1,
            "nur der Abgleich beim Start"
        );
    }

    #[tokio::test]
    async fn missing_invalid_or_revoked_keys_are_refused() {
        let p = TestProxy::start("").await;
        let (status, _, v) = p.call("GET", "/ollama/api/tags", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(message(&v), text("deny.key_missing"));
        let (status, _, v) = p
            .call("GET", "/ollama/api/tags", Some("omega-falsch"), None)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(message(&v), text("deny.key_invalid"));
        let user = p.user("admin", Role::Admin);
        let (id, key) = p
            .db()
            .create_key("system", "alt", false, None, Some(user.id))
            .unwrap();
        p.db().revoke_key("system", id).unwrap();
        for path in [
            "/ollama/api/generate",
            "/llamacpp/completion",
            "/vllm/v1/completions",
        ] {
            let (status, _, _) = p
                .call(
                    "POST",
                    path,
                    Some(&key),
                    Some(json!({ "model": "smollm2:135m", "prompt": "Hi" })),
                )
                .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        }
        // Statusabfragen gehen ohne Key, aber nur als GET und ohne Body
        let (status, _, v) = p
            .call(
                "GET",
                "/ollama/api/version",
                None,
                Some(json!({ "model": "qwen3:0.6b", "prompt": "Hi" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(
            p.engine.seen("/api/version")[0].body,
            Value::Null,
            "Body verworfen"
        );
        let (status, _, _) = p
            .call(
                "POST",
                "/api/version",
                None,
                Some(json!({ "model": "qwen3:0.6b" })),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(prompted(&p, "/api/generate").is_empty());
        assert!(p.engine.loaded().is_empty());
    }

    #[tokio::test]
    async fn uncensored_models_are_separated_from_normal_keys() {
        let p = TestProxy::start("").await;
        p.db()
            .set_model_uncensored("system", "ollama/smollm2:135m", true)
            .unwrap();
        let normal = p.key("admin", false);
        let user = p.user("admin", Role::Admin);
        let (_, unc) = p
            .db()
            .create_uncensored_key("system", "unc", None, Some(user.id), None, "Test")
            .unwrap();
        let generate = |model: &str| json!({ "model": model, "prompt": "Hi", "stream": false });

        let (_, _, v) = p.call("GET", "/ollama/api/tags", Some(&normal), None).await;
        assert_eq!(names(&v, "models", "name"), ["qwen3:0.6b"]);
        let (status, _, v) = p
            .call(
                "POST",
                "/ollama/api/generate",
                Some(&normal),
                Some(generate("smollm2:135m")),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            message(&v),
            text_with("deny.not_for_key", "model", "smollm2:135m"),
            "verrät nicht, dass es uncensored ist"
        );

        let (_, _, v) = p.call("GET", "/ollama/api/tags", Some(&unc), None).await;
        assert_eq!(names(&v, "models", "name"), ["smollm2:135m"]);
        let (status, _, v) = p
            .call(
                "POST",
                "/ollama/api/generate",
                Some(&unc),
                Some(generate("qwen3:0.6b")),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            message(&v),
            text_with("deny.unc_only", "model", "qwen3:0.6b")
        );
        assert!(prompted(&p, "/api/generate").is_empty());
        assert!(p.engine.loaded().is_empty());

        let (status, _, v) = p
            .call(
                "POST",
                "/ollama/api/generate",
                Some(&unc),
                Some(generate("smollm2:135m")),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        // Das öffentliche Dashboard zeigt das geladene uncensored Modell nur ohne Namen
        let (_, _, v) = p
            .call("GET", "/omega/api/public/dashboard", None, None)
            .await;
        let models = v["nodes"][0]["models"].as_array().unwrap();
        assert_eq!(models.len(), 1, "{v}");
        assert_eq!(models[0]["model"], Value::Null);
        assert_eq!(models[0]["usage"], "recent");
        assert!(!v.to_string().contains("smollm2"));
        // Super-Keys sehen beides
        let sup = p.key("admin", true);
        let (_, _, v) = p.call("GET", "/ollama/api/tags", Some(&sup), None).await;
        assert_eq!(names(&v, "models", "name"), ["qwen3:0.6b", "smollm2:135m"]);
    }

    #[tokio::test]
    async fn model_lists_are_merged_and_survive_a_failing_node() {
        let engine = FakeEngine::start().await;
        let other = ListEngine::start(&["smollm2:135m", "gemma3:270m"]).await;
        let toml = format!(
            "{}\n[[nodes]]\nname = \"n2\"\nmemory_total_mb = 4000\nollama = {{ url = \"{}\" }}\n",
            config_with(&engine, ""),
            other.url
        );
        let p = TestProxy::with_config(&toml, engine).await;
        let key = p.key("admin", false);
        let (status, _, v) = p.call("GET", "/ollama/api/tags", Some(&key), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            names(&v, "models", "name"),
            ["gemma3:270m", "qwen3:0.6b", "smollm2:135m"],
            "vereinigt, ohne Doppelte"
        );
        // n2 fällt nach dem Abgleich aus und antwortet mit Text statt JSON
        other.down.store(true, Ordering::SeqCst);
        let (status, _, v) = p.call("GET", "/ollama/api/tags", Some(&key), None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(names(&v, "models", "name"), ["qwen3:0.6b", "smollm2:135m"]);
    }

    #[tokio::test]
    async fn model_lists_fail_only_when_every_node_is_down() {
        let engine = FakeEngine::start().await;
        let dead = closed_port().await;
        let toml = format!(
            "listen = \"127.0.0.1:0\"\n\n[[nodes]]\nname = \"n1\"\nmemory_total_mb = 4000\n\
             ollama = {{ url = \"{dead}\" }}\nllamacpp = {{ url = \"{dead}\" }}\n"
        );
        let p = TestProxy::with_config(&toml, engine).await;
        let key = p.key("admin", false);
        let (status, _, v) = p.call("GET", "/ollama/api/tags", Some(&key), None).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(message(&v), text("deny.backend_down"));
        assert!(v["error"].is_string(), "Ollama-Format: {v}");
        let (status, _, v) = p.call("GET", "/llamacpp/v1/models", Some(&key), None).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(v["error"]["message"].is_string(), "OpenAI-Format: {v}");
    }

    #[tokio::test]
    async fn model_lists_are_empty_when_all_nodes_are_out_of_the_pool() {
        let p = TestProxy::start("").await;
        let key = p.key("admin", false);
        p.db().pool_out("system", "n1", "Wartung").unwrap();
        p.state.sched.apply_schedule().await;
        let (status, _, v) = p.call("GET", "/ollama/api/tags", Some(&key), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v, json!({ "models": [] }));
        let (status, _, v) = p.call("GET", "/llamacpp/models", Some(&key), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v, json!({ "data": [], "object": "list" }));
    }

    #[tokio::test]
    async fn status_page_only_for_admins_and_browsers_get_the_ui() {
        let p = TestProxy::start("").await;
        let admin = p.key("admin", false);
        let (status, _, v) = p.call("GET", "/omega/status", Some(&admin), None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let user = p.user("student", Role::User);
        let (_, key) = p
            .db()
            .create_key("system", "s", false, None, Some(user.id))
            .unwrap();
        let (status, _, _) = p.call("GET", "/omega/status", Some(&key), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Ein Browser auf der Wurzel landet bei der Oberfläche, nicht bei Ollama
        let r = p
            .http
            .get(format!("{}/", p.url))
            .header("Accept", "text/html")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(r.headers()["location"], "/omega/");
        assert!(p.engine.seen("/").is_empty());
    }
}
