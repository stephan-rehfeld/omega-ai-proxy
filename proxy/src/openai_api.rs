//! Eine OpenAI-API über alle Engines unter `/openai-api/v1`. Clients brauchen so nur eine
//! Basis-URL statt einer je Engine.
//!
//! Die Modelle heißen wie in Kontingenten und Zeitplan `engine/modell` (`ollama/qwen3:0.6b`,
//! `llamacpp/qwen3-0.6b`, `vllm/qwen2.5-0.5b`). In Anfragen geht auch der Name ohne Engine,
//! solange ihn nur eine Engine anbietet. Der Proxy wählt damit die Engine, setzt im Body den
//! Namen ein, den die Engine kennt, und gibt die Anfrage an dieselbe Verarbeitung wie die
//! Endpunkte der einzelnen Engines: Kontingent, Zeitplan, uncensored, Laden und Zählen gelten
//! unverändert. Alle drei Engines bieten die OpenAI-Endpunkte unter denselben Pfaden an.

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
        if path == "/v1/models" {
            return models(&st, &caller);
        }
        if let Some(id) = path.strip_prefix("/v1/models/") {
            return model(&st, &caller, &decoded_path(id));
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

fn entry(engine: Engine, model: &str) -> Value {
    json!({
        "id": listed(engine, model),
        "object": "model",
        "created": 0,
        "owned_by": engine.as_str(),
    })
}

/// Die Modelle aller Engines, die der Key gerade nutzen darf
fn models(st: &AppState, caller: &Caller) -> Response {
    let visible = match Visibility::of(st, caller) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let data: Vec<Value> = Engine::ALL
        .into_iter()
        .flat_map(|engine| {
            st.sched
                .catalog_models(engine)
                .into_iter()
                .filter(|m| visible.allows(st, engine, m))
                .map(move |m| entry(engine, &m))
                .collect::<Vec<_>>()
        })
        .collect();
    Json(json!({ "object": "list", "data": data })).into_response()
}

/// Ein Modell, mit oder ohne Engine im Namen
fn model(st: &AppState, caller: &Caller, requested: &str) -> Response {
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
            Json(entry(engine, &listed_name)).into_response()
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
        let e = entry(Engine::Vllm, "qwen2.5-0.5b");
        assert_eq!(e["id"], "vllm/qwen2.5-0.5b");
        assert_eq!(e["owned_by"], "vllm");
        assert_eq!(e["object"], "model");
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
}
