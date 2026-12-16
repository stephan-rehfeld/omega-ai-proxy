//! Eine OpenAI-API über alle Engines unter `/openai-api/v1`. Clients brauchen so nur eine
//! Basis-URL statt einer je Engine.
//!
//! Die Modelle heißen wie in Kontingenten und Zeitplan `engine/modell` (`ollama/qwen3:0.6b`,
//! `llamacpp/qwen3-0.6b`, `vllm/qwen2.5-0.5b`). In Anfragen geht auch der Name ohne Engine,
//! solange ihn nur eine Engine anbietet. Der Proxy wählt damit die Engine, setzt im Body den
//! Namen ein, den die Engine kennt, und gibt die Anfrage an dieselbe Verarbeitung wie die
//! Endpunkte der einzelnen Engines: Kontingent, Zeitplan, uncensored, Laden und Zählen gelten
//! unverändert. Alle drei Engines bieten die OpenAI-Endpunkte unter denselben Pfaden an.

use std::collections::HashMap;

use axum::{
    Extension, Json,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::{
    db::Caller,
    engines::{Engine, normalize_model},
    i18n::Lang,
    modalities::ModelInfo,
    routes::{AppState, Visibility, decoded_path, handle, openai_error},
};

const PREFIX: &str = "/openai-api";

/// Endpunkte mit Modell, die alle Engines unter diesem Pfad anbieten
const INFERENCE: &[&str] = &["/v1/chat/completions", "/v1/completions", "/v1/embeddings"];

/// Größte Fehlerantwort, die [`openai_errors`] umschreibt
const MAX_ERROR_BODY: usize = 64 * 1024;

pub async fn openai_api(
    State(st): State<AppState>,
    Extension(caller): Extension<Caller>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().strip_prefix(PREFIX).unwrap_or("");
    if method == Method::GET {
        // Der Einsatzzweck in der Sprache aus Accept-Language, sonst in der der Installation
        let lang = headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok())
            .and_then(Lang::from_accept_language)
            .unwrap_or_else(Lang::current);
        if path == "/v1/models" {
            return models(&st, &caller, lang);
        }
        if let Some(id) = path.strip_prefix("/v1/models/") {
            return model(&st, &caller, &decoded_path(id), lang);
        }
    }
    if method != Method::POST || !INFERENCE.contains(&path) {
        return openai_error(
            StatusCode::NOT_FOUND,
            &crate::tr!("deny.openai_endpoint", path = path),
        );
    }
    let Ok(Value::Object(mut obj)) = serde_json::from_slice::<Value>(&body) else {
        return openai_error(StatusCode::BAD_REQUEST, &crate::tr!("deny.openai_json"));
    };
    let Some(requested) = obj.get("model").and_then(Value::as_str) else {
        return openai_error(StatusCode::BAD_REQUEST, &crate::tr!("deny.model_missing"));
    };
    let visible = match Visibility::of(&st, &caller) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (engine, name) = match resolve(&st, &visible, requested) {
        Ok(found) => found,
        Err(r) => return r,
    };
    drop(visible);
    obj.insert("model".into(), Value::String(name));
    let body = match serde_json::to_vec(&obj) {
        Ok(b) => Bytes::from(b),
        Err(_) => return openai_error(StatusCode::BAD_REQUEST, &crate::tr!("deny.openai_json")),
    };
    handle(
        st,
        Some(caller),
        engine,
        path.to_string(),
        uri.query(),
        method,
        headers,
        body,
    )
    .await
}

/// Name, wie er in der Liste steht: engine/modell
fn listed(engine: Engine, model: &str) -> String {
    format!("{}/{model}", engine.as_str())
}

/// Ob eine Engine das Modell anbietet, laut dem letzten Abgleich mit den Rechnern
fn offers(st: &AppState, engine: Engine, model: &str) -> bool {
    let wanted = normalize_model(engine, model);
    st.sched
        .catalog_models(engine)
        .iter()
        .any(|m| normalize_model(engine, m) == wanted)
}

/// Engine und Modellname für die Engine. Mit Präfix entscheidet das Präfix, ohne der Katalog:
/// Bieten mehrere Engines das Modell an, zählen nur die, die der Key nutzen darf; bleiben
/// mehrere, muss der Client die Engine nennen.
#[allow(clippy::result_large_err)]
fn resolve(
    st: &AppState,
    visible: &Visibility,
    requested: &str,
) -> Result<(Engine, String), Response> {
    if let Some((prefix, rest)) = requested.split_once('/')
        && let Some(engine) = Engine::parse(prefix)
        && !rest.is_empty()
    {
        return Ok((engine, rest.to_string()));
    }
    let mut candidates: Vec<Engine> = Engine::ALL
        .into_iter()
        .filter(|e| offers(st, *e, requested))
        .collect();
    if candidates.len() > 1 {
        let usable: Vec<Engine> = candidates
            .iter()
            .copied()
            .filter(|e| visible.allows(st, *e, requested))
            .collect();
        if !usable.is_empty() {
            candidates = usable;
        }
    }
    match candidates.as_slice() {
        [] => Err(openai_error(
            StatusCode::NOT_FOUND,
            &crate::tr!("deny.openai_model_unknown", model = requested),
        )),
        [engine] => Ok((*engine, requested.to_string())),
        several => {
            let choices = several
                .iter()
                .map(|e| listed(*e, requested))
                .collect::<Vec<_>>()
                .join(", ");
            Err(openai_error(
                StatusCode::BAD_REQUEST,
                &crate::tr!(
                    "deny.openai_model_ambiguous",
                    model = requested,
                    choices = choices
                ),
            ))
        }
    }
}

/// Ein Modell in der Liste. Ein- und Ausgabe stehen wie bei OpenRouter unter `architecture`,
/// der Einsatzzweck als `description`; beides nur, soweit bekannt.
fn entry(engine: Engine, model: &str, infos: &HashMap<String, ModelInfo>, lang: Lang) -> Value {
    let mut v = json!({
        "id": listed(engine, model),
        "object": "model",
        "created": 0,
        "owned_by": engine.as_str(),
    });
    let id = format!("{}/{}", engine.as_str(), normalize_model(engine, model));
    let Some(info) = infos.get(&id) else {
        return v;
    };
    if !info.input.is_empty() {
        // OpenRouter nennt Embeddings in der Mehrzahl
        let output: Vec<&str> = info
            .output
            .iter()
            .map(|o| {
                if o == "embedding" {
                    "embeddings"
                } else {
                    o.as_str()
                }
            })
            .collect();
        v["architecture"] = json!({ "input_modalities": info.input, "output_modalities": output });
    }
    let purpose = info.purpose(lang);
    if !purpose.is_empty() {
        v["description"] = json!(purpose);
    }
    v
}

/// Die Modelle aller Engines, die der Key gerade nutzen darf
fn models(st: &AppState, caller: &Caller, lang: Lang) -> Response {
    let visible = match Visibility::of(st, caller) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let infos = st.db.model_infos().unwrap_or_default();
    let data: Vec<Value> = Engine::ALL
        .into_iter()
        .flat_map(|engine| {
            st.sched
                .catalog_models(engine)
                .into_iter()
                .filter(|m| visible.allows(st, engine, m))
                .map(|m| entry(engine, &m, &infos, lang))
                .collect::<Vec<_>>()
        })
        .collect();
    Json(json!({ "object": "list", "data": data })).into_response()
}

/// Ein Modell, mit oder ohne Engine im Namen
fn model(st: &AppState, caller: &Caller, requested: &str, lang: Lang) -> Response {
    let visible = match Visibility::of(st, caller) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let unknown = || {
        openai_error(
            StatusCode::NOT_FOUND,
            &crate::tr!("deny.openai_model_unknown", model = requested),
        )
    };
    match resolve(st, &visible, requested) {
        Ok((engine, name)) if offers(st, engine, &name) && visible.allows(st, engine, &name) => {
            let listed_name = st
                .sched
                .catalog_models(engine)
                .into_iter()
                .find(|m| normalize_model(engine, m) == normalize_model(engine, &name))
                .unwrap_or(name);
            let infos = st.db.model_infos().unwrap_or_default();
            Json(entry(engine, &listed_name, &infos, lang)).into_response()
        }
        Ok(_) => unknown(),
        Err(r) => r,
    }
}

/// Unter /openai-api kommen alle Fehler im Format der OpenAI-API. Meldungen des Proxys für
/// Ollama und die der Key-Prüfung haben das Format der Ollama-API (`{"error": "…"}`); sie
/// werden umgeschrieben, Kopfzeilen wie Retry-After bleiben. Erfolgreiche Antworten und
/// Streams gehen unberührt durch.
pub async fn openai_errors(req: Request, next: Next) -> Response {
    let ours = req.uri().path() == PREFIX || req.uri().path().starts_with("/openai-api/");
    let response = next.run(req).await;
    if ours {
        as_openai_error(response).await
    } else {
        response
    }
}

/// Schreibt eine Fehlerantwort im Format der Ollama-API in das der OpenAI-API um
async fn as_openai_error(response: Response) -> Response {
    if response.status().is_success() {
        return response;
    }
    let is_json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if !is_json {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_ERROR_BODY).await else {
        return openai_error(parts.status, &crate::tr!("err.internal"));
    };
    let message = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v.get("error")?.as_str().map(str::to_string));
    match message {
        Some(message) => {
            let (new_parts, new_body) = openai_error(parts.status, &message).into_parts();
            parts.headers.remove(header::CONTENT_LENGTH);
            for (name, value) in &new_parts.headers {
                parts.headers.insert(name, value.clone());
            }
            Response::from_parts(parts, new_body)
        }
        None => Response::from_parts(parts, Body::from(bytes)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_names_carry_the_engine() {
        assert_eq!(listed(Engine::Ollama, "qwen3:0.6b"), "ollama/qwen3:0.6b");
        assert_eq!(
            listed(Engine::LlamaCpp, "qwen3-0.6b"),
            "llamacpp/qwen3-0.6b"
        );
        let e = entry(Engine::Vllm, "qwen2.5-0.5b", &HashMap::new(), Lang::DE);
        assert_eq!(e["id"], "vllm/qwen2.5-0.5b");
        assert_eq!(e["owned_by"], "vllm");
        assert_eq!(e["object"], "model");
        assert!(e.get("architecture").is_none() && e.get("description").is_none());
    }

    #[test]
    fn entries_carry_modalities_and_purpose() {
        let info = ModelInfo {
            input: vec!["text".into(), "image".into()],
            output: vec!["embedding".into()],
            purposes: [("de", "Suche"), ("en", "Search")]
                .into_iter()
                .map(|(l, t)| (l.to_string(), t.to_string()))
                .collect(),
            ..ModelInfo::default()
        };
        let infos = HashMap::from([("ollama/m:latest".to_string(), info)]);
        // Ollama ohne Tag: dasselbe Modell wie m:latest
        let e = entry(Engine::Ollama, "m", &infos, Lang::DE);
        assert_eq!(
            e["architecture"],
            json!({ "input_modalities": ["text", "image"], "output_modalities": ["embeddings"] })
        );
        assert_eq!(e["description"], "Suche");
        assert_eq!(
            entry(Engine::Ollama, "m", &infos, Lang::EN)["description"],
            "Search"
        );
    }

    async fn body(r: Response) -> Value {
        let bytes = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn ollama_style_errors_become_openai_errors() {
        let quota = (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "30")],
            Json(json!({ "error": "Kontingent ausgeschöpft" })),
        )
            .into_response();
        let r = as_openai_error(quota).await;
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(r.headers()[header::RETRY_AFTER], "30");
        let b = body(r).await;
        assert_eq!(b["error"]["message"], "Kontingent ausgeschöpft");
        assert_eq!(b["error"]["type"], "invalid_request_error");
        // Fehler, die schon das Format der OpenAI-API haben, und Erfolge bleiben, wie sie sind
        let engine = openai_error(StatusCode::BAD_REQUEST, "von der Engine");
        assert_eq!(
            body(as_openai_error(engine).await).await["error"]["message"],
            "von der Engine"
        );
        let fine = Json(json!({ "error": "kein Fehler" })).into_response();
        assert_eq!(
            body(as_openai_error(fine).await).await["error"],
            "kein Fehler"
        );
    }

    #[tokio::test]
    async fn errors_that_are_not_ollama_style_json_pass_unchanged() {
        // Text, etwa von einem Gateway: Kopfzeilen und Body bleiben
        let text = (
            StatusCode::BAD_GATEWAY,
            [(header::CONTENT_TYPE, "text/plain")],
            "Bad Gateway",
        )
            .into_response();
        let r = as_openai_error(text).await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "text/plain");
        let bytes = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
        assert_eq!(&bytes[..], b"Bad Gateway");
        // JSON ohne Meldung als Zeichenkette: unverändert, ohne Kopfzeile ganz ohne Umschreiben
        let detail = (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": [{ "msg": "field required" }] })),
        )
            .into_response();
        let r = as_openai_error(detail).await;
        assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body(r).await,
            json!({ "detail": [{ "msg": "field required" }] })
        );
        let untyped = Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(Body::from(r#"{"error":"ohne Content-Type"}"#))
            .unwrap();
        assert_eq!(
            body(as_openai_error(untyped).await).await,
            json!({ "error": "ohne Content-Type" })
        );
    }

    #[tokio::test]
    async fn rewritten_errors_carry_no_stale_content_length() {
        let old = r#"{"error":"zu lang"}"#;
        let r = (
            StatusCode::FORBIDDEN,
            [
                (header::CONTENT_TYPE, "application/json; charset=utf-8"),
                (header::CONTENT_LENGTH, "19"),
            ],
            old,
        )
            .into_response();
        let r = as_openai_error(r).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        let length = r
            .headers()
            .get(header::CONTENT_LENGTH)
            .map(|v| v.to_str().unwrap().parse::<usize>().unwrap());
        let bytes = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
        assert!(length.is_none_or(|l| l == bytes.len()), "{length:?}");
        let b: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(b["error"]["message"], "zu lang");
        assert_eq!(b["error"]["code"], 403);
    }

    #[tokio::test]
    async fn oversized_error_bodies_become_an_internal_error_with_the_same_status() {
        let huge = "x".repeat(MAX_ERROR_BODY + 1);
        let r = (StatusCode::BAD_GATEWAY, Json(json!({ "error": huge }))).into_response();
        let r = as_openai_error(r).await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
        let b = body(r).await;
        assert_eq!(b["error"]["message"], crate::tr!("err.internal"));
        assert_eq!(b["error"]["type"], "server_error");
        assert_eq!(b["error"]["code"], 502);
    }

    // Ab hier der ganze Proxy mit Engine-Attrappen (Ollama: smollm2:135m, qwen3:0.6b;
    // llama-server: smollm2-135m)

    use crate::{
        accounts::Role,
        quota::{Limits, Quota},
        testkit::{FakeEngine, TestProxy, config_with},
    };
    use axum::{Router, routing::get};

    const CHAT: &str = "/openai-api/v1/chat/completions";

    /// Ohne bekannte Größe schätzt der Scheduler 4000 MB je Modell; dann passt neben einem
    /// geladenen Modell kein zweites auf den Rechner der Attrappe, und das erste darf erst nach
    /// `min_resident_secs` (120 s) weichen.
    const SMALL_MODELS: &str = "[scheduler]\ndefault_model_mb = 500\n";

    async fn proxy() -> TestProxy {
        TestProxy::start(SMALL_MODELS).await
    }

    fn chat(model: &str) -> Value {
        json!({ "model": model, "messages": [{ "role": "user", "content": "hi" }] })
    }

    /// Prüft das Fehlerformat der OpenAI-API und gibt die Meldung zurück
    #[track_caller]
    fn openai_message(status: StatusCode, b: &Value, expected: StatusCode) -> String {
        assert_eq!(status, expected, "{b}");
        let e = &b["error"];
        let kind = if expected.is_client_error() {
            "invalid_request_error"
        } else {
            "server_error"
        };
        assert_eq!(e["type"], kind, "{b}");
        assert_eq!(e["code"], expected.as_u16(), "{b}");
        e["message"].as_str().expect("message").to_string()
    }

    /// Modellnamen, mit denen die Engine-Attrappe unter `path` gefragt wurde
    fn models_seen(engine: &FakeEngine, path: &str) -> Vec<String> {
        engine
            .seen(path)
            .iter()
            .map(|s| s.body["model"].as_str().unwrap_or("").to_string())
            .collect()
    }

    fn ids(b: &Value) -> Vec<String> {
        b["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    }

    /// Key eines Benutzers mit Kontingent, das nur `models` freigibt
    fn restricted_key(p: &TestProxy, models: &[&str]) -> (i64, String) {
        let user = p.user("student", Role::User);
        let quota = Quota {
            id: 0,
            name: "nur einige".into(),
            time: Default::default(),
            models: Some(models.iter().map(|m| m.to_string()).collect()),
            tokens: Limits::default(),
            requests: Limits::default(),
            note: String::new(),
            owner_id: None,
            group_id: None,
            user_id: Some(user.id),
            shared: false,
            uncensored: false,
            purpose: None,
        };
        let qid = p.db().create_quota("system", &quota).unwrap();
        p.db()
            .create_key("system", "student", false, Some(qid), Some(user.id))
            .unwrap()
    }

    /// Agent, der eine laufende vLLM-Instanz `model` meldet; sie lauscht auf `port`
    async fn fake_agent(model: &str, port: u16) -> String {
        let instances = json!([{ "name": model, "port": port, "state": "running",
                                 "memory_mb": 1000 }]);
        let app = Router::new()
            .route(
                "/v1/vllm",
                get(move || {
                    let instances = instances.clone();
                    async move { Json(instances) }
                }),
            )
            .route(
                "/v1/memory",
                get(|| async { Json(json!({ "total_mb": 128_000, "used_mb": 2000, "gpus": [] })) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    /// Proxy wie [`TestProxy::start`] und dazu ein zweiter Rechner mit vLLM, das `qwen3:0.6b`
    /// anbietet — dasselbe Modell wie Ollama. Die vLLM-Instanz ist eine eigene Attrappe.
    async fn with_vllm() -> (TestProxy, FakeEngine) {
        let engine = FakeEngine::start().await;
        let vllm = FakeEngine::start().await;
        let port = vllm.url.rsplit(':').next().unwrap().parse().unwrap();
        let agent = fake_agent("qwen3:0.6b", port).await;
        let toml = format!(
            "{}\n[[nodes]]\nname = \"n2\"\nmemory_total_mb = 128000\n\
             agent = {{ url = \"{agent}\", token = \"t\" }}\n",
            config_with(&engine, SMALL_MODELS)
        );
        (TestProxy::with_config(&toml, engine).await, vllm)
    }

    #[tokio::test]
    async fn model_list_names_every_model_with_its_engine() {
        let p = proxy().await;
        let key = p.key("admin", false);
        let (status, _, b) = p
            .call("GET", "/openai-api/v1/models", Some(&key), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        assert_eq!(b["object"], "list");
        assert_eq!(
            ids(&b),
            [
                "ollama/qwen3:0.6b",
                "ollama/smollm2:135m",
                "llamacpp/smollm2-135m"
            ]
        );
        for m in b["data"].as_array().unwrap() {
            assert_eq!(m["object"], "model");
            assert_eq!(
                m["owned_by"].as_str().unwrap(),
                m["id"].as_str().unwrap().split('/').next().unwrap()
            );
        }
    }

    #[tokio::test]
    async fn model_list_of_a_restricted_key_shows_only_released_models() {
        let p = proxy().await;
        let (_, key) = restricted_key(&p, &["llamacpp/smollm2-135m"]);
        let (status, _, b) = p
            .call("GET", "/openai-api/v1/models", Some(&key), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        assert_eq!(ids(&b), ["llamacpp/smollm2-135m"]);
    }

    #[tokio::test]
    async fn single_model_is_found_with_and_without_engine_prefix() {
        let p = proxy().await;
        let key = p.key("admin", false);
        for (path, id) in [
            ("/openai-api/v1/models/smollm2:135m", "ollama/smollm2:135m"),
            (
                "/openai-api/v1/models/ollama/qwen3:0.6b",
                "ollama/qwen3:0.6b",
            ),
            // Ein kodierter Schrägstrich zählt wie ein echter
            (
                "/openai-api/v1/models/ollama%2Fqwen3:0.6b",
                "ollama/qwen3:0.6b",
            ),
            (
                "/openai-api/v1/models/smollm2-135m",
                "llamacpp/smollm2-135m",
            ),
            (
                "/openai-api/v1/models/llamacpp/smollm2-135m",
                "llamacpp/smollm2-135m",
            ),
        ] {
            let (status, _, b) = p.call("GET", path, Some(&key), None).await;
            assert_eq!(status, StatusCode::OK, "{path}: {b}");
            assert_eq!(b["id"], id, "{path}");
            assert_eq!(b["object"], "model");
        }
    }

    #[tokio::test]
    async fn unknown_single_models_are_404() {
        let p = proxy().await;
        let key = p.key("admin", false);
        for (path, model) in [
            ("/openai-api/v1/models/gibt-es-nicht", "gibt-es-nicht"),
            // Das Präfix wählt die Engine, aber die bietet das Modell nicht an
            (
                "/openai-api/v1/models/llamacpp/qwen3:0.6b",
                "llamacpp/qwen3:0.6b",
            ),
            (
                "/openai-api/v1/models/ollama/gibt-es-nicht:1b",
                "ollama/gibt-es-nicht:1b",
            ),
            // Kein Präfix einer Engine: der ganze Name ist das Modell
            ("/openai-api/v1/models/openai/gpt-4", "openai/gpt-4"),
        ] {
            let (status, _, b) = p.call("GET", path, Some(&key), None).await;
            let m = openai_message(status, &b, StatusCode::NOT_FOUND);
            assert_eq!(m, crate::tr!("deny.openai_model_unknown", model = model));
        }
    }

    #[tokio::test]
    async fn models_a_restricted_key_may_not_use_do_not_exist_for_it() {
        let p = proxy().await;
        let (_, key) = restricted_key(&p, &["llamacpp/smollm2-135m"]);
        let (status, _, b) = p
            .call(
                "GET",
                "/openai-api/v1/models/ollama/smollm2:135m",
                Some(&key),
                None,
            )
            .await;
        openai_message(status, &b, StatusCode::NOT_FOUND);
        let (status, _, b) = p
            .call(
                "GET",
                "/openai-api/v1/models/smollm2-135m",
                Some(&key),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        assert_eq!(b["id"], "llamacpp/smollm2-135m");
    }

    #[tokio::test]
    async fn chat_goes_to_the_engine_named_by_prefix_or_catalog() {
        let p = proxy().await;
        let key = p.key("admin", false);
        for model in [
            "ollama/smollm2:135m",
            "smollm2:135m",
            "llamacpp/smollm2-135m",
            "smollm2-135m",
        ] {
            let (status, _, b) = p.call("POST", CHAT, Some(&key), Some(chat(model))).await;
            assert_eq!(status, StatusCode::OK, "{model}: {b}");
            assert_eq!(b["choices"][0]["message"]["content"], "Hallo");
        }
        // Am selben Pfad, mit dem Namen, den die Engine kennt; Ollama lädt über /api/generate,
        // llama-server über /models/load
        assert_eq!(
            models_seen(&p.engine, "/v1/chat/completions"),
            [
                "smollm2:135m",
                "smollm2:135m",
                "smollm2-135m",
                "smollm2-135m"
            ]
        );
        assert!(models_seen(&p.engine, "/api/generate").contains(&"smollm2:135m".to_string()));
        assert_eq!(models_seen(&p.engine, "/models/load"), ["smollm2-135m"]);
    }

    #[tokio::test]
    async fn completions_and_embeddings_keep_their_path_and_query() {
        let p = proxy().await;
        let key = p.key("admin", false);
        let (status, _, b) = p
            .call(
                "POST",
                "/openai-api/v1/completions?trace=1",
                Some(&key),
                Some(json!({ "model": "llamacpp/smollm2-135m", "prompt": "hi" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        let seen = p.engine.seen("/v1/completions");
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].query.as_deref(), Some("trace=1"));
        assert_eq!(seen[0].body["model"], "smollm2-135m");
        assert_eq!(seen[0].body["prompt"], "hi");
        // Die Attrappe kennt /v1/embeddings nicht; ihr Fehler kommt im Format der OpenAI-API
        let (status, _, b) = p
            .call(
                "POST",
                "/openai-api/v1/embeddings",
                Some(&key),
                Some(json!({ "model": "ollama/qwen3:0.6b", "input": "hi" })),
            )
            .await;
        let m = openai_message(status, &b, StatusCode::NOT_FOUND);
        assert_eq!(m, "/v1/embeddings gibt es nicht");
        assert_eq!(models_seen(&p.engine, "/v1/embeddings"), ["qwen3:0.6b"]);
    }

    #[tokio::test]
    async fn unknown_models_are_404_and_reach_no_engine() {
        let p = proxy().await;
        let key = p.key("admin", false);
        for model in ["gibt-es-nicht", "ollama/", "vllm/qwen3:0.6b-ohne-rechner"] {
            let (status, _, b) = p.call("POST", CHAT, Some(&key), Some(chat(model))).await;
            assert!(status.is_client_error(), "{model}: {status} {b}");
            openai_message(status, &b, status);
        }
        let (status, _, b) = p
            .call("POST", CHAT, Some(&key), Some(chat("gibt-es-nicht")))
            .await;
        let m = openai_message(status, &b, StatusCode::NOT_FOUND);
        assert_eq!(
            m,
            crate::tr!("deny.openai_model_unknown", model = "gibt-es-nicht")
        );
        // Mit Präfix entscheidet die Engine; das Modell gibt es dort trotzdem nicht
        let (status, _, b) = p
            .call(
                "POST",
                CHAT,
                Some(&key),
                Some(chat("ollama/gibt-es-nicht:1b")),
            )
            .await;
        assert!(status.is_client_error(), "{status} {b}");
        openai_message(status, &b, status);
        assert!(p.engine.seen("/v1/chat/completions").is_empty());
    }

    #[tokio::test]
    async fn malformed_bodies_are_400() {
        let p = proxy().await;
        let key = p.key("admin", false);
        let json_error = crate::tr!("deny.openai_json");
        for body in ["kein json", "[1, 2]", "\"smollm2:135m\"", ""] {
            let (status, text) = p.raw("POST", CHAT, &key, body).await;
            let b: Value = serde_json::from_str(&text).unwrap();
            let m = openai_message(
                StatusCode::from_u16(status).unwrap(),
                &b,
                StatusCode::BAD_REQUEST,
            );
            assert_eq!(m, json_error, "{body:?}");
        }
        let missing = crate::tr!("deny.model_missing");
        for body in [json!({ "messages": [] }), json!({ "model": 7 })] {
            let (status, _, b) = p.call("POST", CHAT, Some(&key), Some(body)).await;
            let m = openai_message(status, &b, StatusCode::BAD_REQUEST);
            assert_eq!(m, missing);
        }
        assert!(p.engine.seen("/v1/chat/completions").is_empty());
    }

    #[tokio::test]
    async fn only_shared_openai_endpoints_are_reachable() {
        let p = proxy().await;
        let key = p.key("admin", true);
        for (method, path) in [
            ("POST", "/openai-api/v1/audio/speech"),
            ("POST", "/openai-api/api/pull"),
            ("POST", "/openai-api/api/generate"),
            ("DELETE", "/openai-api/api/delete"),
            ("POST", "/openai-api/models/load"),
            ("GET", "/openai-api/v1/chat/completions"),
            ("POST", "/openai-api/v1/models"),
            ("GET", "/openai-api"),
        ] {
            let (status, _, b) = p
                .call(
                    method,
                    path,
                    Some(&key),
                    Some(json!({ "model": "ollama/smollm2:135m" })),
                )
                .await;
            let m = openai_message(status, &b, StatusCode::NOT_FOUND);
            let rest = path.strip_prefix(PREFIX).unwrap();
            assert_eq!(m, crate::tr!("deny.openai_endpoint", path = rest), "{path}");
        }
        // Schon die Key-Prüfung lässt /openai-api/ nicht durch, aber im Format der OpenAI-API
        let (status, _, b) = p.call("GET", "/openai-api/", Some(&key), None).await;
        assert!(status.is_client_error(), "{status} {b}");
        openai_message(status, &b, status);
        // Auch nicht über Umwege im Pfad
        let (status, _) = p
            .raw(
                "POST",
                "/openai-api/v1/chat/completions/../../../api/pull",
                &key,
                r#"{"model":"ollama/smollm2:135m"}"#,
            )
            .await;
        assert!((400..500).contains(&status), "{status}");
        let seen: Vec<_> = [
            "/api/pull",
            "/api/delete",
            "/v1/audio/speech",
            "/models/load",
        ]
        .iter()
        .flat_map(|path| p.engine.seen(path))
        .collect();
        assert!(seen.is_empty(), "{seen:?}");
    }

    #[tokio::test]
    async fn key_check_failures_come_in_openai_format() {
        let p = proxy().await;
        let (status, _, b) = p.call("GET", "/openai-api/v1/models", None, None).await;
        openai_message(status, &b, StatusCode::UNAUTHORIZED);
        let (status, _, b) = p
            .call("POST", CHAT, Some("sk-falsch"), Some(chat("smollm2:135m")))
            .await;
        openai_message(status, &b, StatusCode::UNAUTHORIZED);
        // Außerhalb von /openai-api bleibt das Format der Ollama-API, auch bei ähnlichem Pfad
        for path in ["/ollama/api/tags", "/openai-apix/v1/models"] {
            let (status, _, b) = p.call("GET", path, None, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
            assert!(b["error"].is_string(), "{path}: {b}");
        }
    }

    #[tokio::test]
    async fn refusals_of_the_quota_come_in_openai_format() {
        let p = proxy().await;
        let (_, key) = restricted_key(&p, &["llamacpp/smollm2-135m"]);
        // Ollama-Endpunkte melden Fehler im Format der Ollama-API; hier im Format der OpenAI-API
        let (status, _, b) = p
            .call("POST", CHAT, Some(&key), Some(chat("ollama/smollm2:135m")))
            .await;
        openai_message(status, &b, StatusCode::FORBIDDEN);
        let (status, _, b) = p
            .call("POST", CHAT, Some(&key), Some(chat("smollm2-135m")))
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        assert_eq!(
            models_seen(&p.engine, "/v1/chat/completions"),
            ["smollm2-135m"]
        );
    }

    #[tokio::test]
    async fn requests_are_counted_like_at_the_engine_endpoints() {
        let p = proxy().await;
        let user = p.user("admin", Role::Admin);
        let (key_id, key) = p
            .db()
            .create_key("system", "zählen", false, None, Some(user.id))
            .unwrap();
        for model in ["ollama/qwen3:0.6b", "smollm2-135m"] {
            let (status, _, b) = p.call("POST", CHAT, Some(&key), Some(chat(model))).await;
            assert_eq!(status, StatusCode::OK, "{b}");
        }
        let total = || {
            p.db()
                .usage_of(crate::db::Scope::Key(key_id), chrono::Local::now())
                .unwrap()
                .into_iter()
                .find(|(period, _)| *period == crate::quota::Period::Total)
                .map(|(_, c)| c)
                .unwrap_or_default()
        };
        // Gebucht wird, wenn der Body ganz durch ist; kurz darauf warten
        for _ in 0..100 {
            if total().completion_tokens >= 4 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let c = total();
        assert_eq!(c.requests, 2);
        assert_eq!(c.prompt_tokens, 6);
        assert_eq!(c.completion_tokens, 4);
    }

    #[tokio::test]
    async fn vllm_is_reached_through_its_agent_by_prefix() {
        let (p, vllm) = with_vllm().await;
        let key = p.key("admin", false);
        let (status, _, b) = p
            .call("GET", "/openai-api/v1/models", Some(&key), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        assert!(ids(&b).contains(&"vllm/qwen3:0.6b".to_string()), "{b}");
        let (status, _, b) = p
            .call("POST", CHAT, Some(&key), Some(chat("vllm/qwen3:0.6b")))
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        assert_eq!(models_seen(&vllm, "/v1/chat/completions"), ["qwen3:0.6b"]);
        assert!(p.engine.seen("/v1/chat/completions").is_empty());
    }

    #[tokio::test]
    async fn model_offered_by_two_engines_needs_a_prefix() {
        let (p, vllm) = with_vllm().await;
        let key = p.key("admin", false);
        let expected = crate::tr!(
            "deny.openai_model_ambiguous",
            model = "qwen3:0.6b",
            choices = "ollama/qwen3:0.6b, vllm/qwen3:0.6b"
        );
        let (status, _, b) = p
            .call("POST", CHAT, Some(&key), Some(chat("qwen3:0.6b")))
            .await;
        assert_eq!(
            openai_message(status, &b, StatusCode::BAD_REQUEST),
            expected
        );
        let (status, _, b) = p
            .call("GET", "/openai-api/v1/models/qwen3:0.6b", Some(&key), None)
            .await;
        assert_eq!(
            openai_message(status, &b, StatusCode::BAD_REQUEST),
            expected
        );
        assert!(p.engine.seen("/v1/chat/completions").is_empty());
        assert!(vllm.seen("/v1/chat/completions").is_empty());
        // Mit Präfix geht es
        let (status, _, b) = p
            .call("POST", CHAT, Some(&key), Some(chat("ollama/qwen3:0.6b")))
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        assert_eq!(
            models_seen(&p.engine, "/v1/chat/completions"),
            ["qwen3:0.6b"]
        );
        assert!(vllm.seen("/v1/chat/completions").is_empty());
    }

    #[tokio::test]
    async fn restricted_key_gets_the_engine_it_may_use() {
        let (p, vllm) = with_vllm().await;
        let (_, key) = restricted_key(&p, &["vllm/qwen3:0.6b"]);
        let (status, _, b) = p
            .call("GET", "/openai-api/v1/models", Some(&key), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        assert_eq!(ids(&b), ["vllm/qwen3:0.6b"]);
        let (status, _, b) = p
            .call("GET", "/openai-api/v1/models/qwen3:0.6b", Some(&key), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        assert_eq!(b["id"], "vllm/qwen3:0.6b");
        let (status, _, b) = p
            .call("POST", CHAT, Some(&key), Some(chat("qwen3:0.6b")))
            .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        assert_eq!(models_seen(&vllm, "/v1/chat/completions"), ["qwen3:0.6b"]);
        assert!(p.engine.seen("/v1/chat/completions").is_empty());
    }

    #[tokio::test]
    async fn ambiguity_remains_when_the_key_may_use_neither_engine() {
        let (p, _vllm) = with_vllm().await;
        let (_, key) = restricted_key(&p, &["llamacpp/smollm2-135m"]);
        let (status, _, b) = p
            .call("POST", CHAT, Some(&key), Some(chat("qwen3:0.6b")))
            .await;
        let m = openai_message(status, &b, StatusCode::BAD_REQUEST);
        assert!(
            m.contains("ollama/qwen3:0.6b") && m.contains("vllm/qwen3:0.6b"),
            "{m}"
        );
    }
}
