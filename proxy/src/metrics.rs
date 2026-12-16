//! Metriken für Prometheus unter `/metrics`, im Textformat. Erreichbar nur mit dem Token aus
//! `[metrics]` (nicht mit einem API-Key), ohne `[metrics]` gar nicht.
//!
//! Personen kommen nicht vor: Die Labels sind Rechner, Engine, Modell, Karte und Status, nie
//! Keys, Benutzer oder Kontingente. Zustände (Speicher, geladene Modelle, Warteschlangen) kommen
//! beim Abruf aus dem Scheduler und der Datenbank; Zähler und Histogramme (Anfragen, Token,
//! Dauer, Laden) zählt der Proxy seit seinem Start mit, wie bei Prometheus üblich.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    sync::{LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::Value;

use crate::{db::Usage, routes::AppState};

/// Grenzen der Histogramme in Sekunden
const REQUEST_BUCKETS: &[f64] = &[
    0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0,
];
const LOAD_BUCKETS: &[f64] = &[
    1.0, 2.5, 5.0, 10.0, 20.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0,
];

const MB: u64 = 1024 * 1024;

#[derive(Clone)]
struct Histogram {
    buckets: &'static [f64],
    counts: Vec<u64>,
    sum: f64,
    count: u64,
}

impl Histogram {
    fn new(buckets: &'static [f64]) -> Self {
        Self {
            buckets,
            counts: vec![0; buckets.len()],
            sum: 0.0,
            count: 0,
        }
    }

    fn observe(&mut self, value: f64) {
        for (bound, count) in self.buckets.iter().zip(self.counts.iter_mut()) {
            if value <= *bound {
                *count += 1;
            }
        }
        self.sum += value;
        self.count += 1;
    }
}

/// Labels in fester Reihenfolge, als Schlüssel der Zähler
type Labels = Vec<(&'static str, String)>;

#[derive(Default)]
struct Counters {
    requests: BTreeMap<Labels, u64>,
    aborted: BTreeMap<Labels, u64>,
    tokens: BTreeMap<Labels, u64>,
    duration: BTreeMap<Labels, Histogram>,
    wait: BTreeMap<Labels, Histogram>,
    loads: BTreeMap<Labels, u64>,
    load_duration: BTreeMap<Labels, Histogram>,
    unloads: BTreeMap<Labels, u64>,
}

static COUNTERS: LazyLock<Mutex<Counters>> = LazyLock::new(Mutex::default);

static STARTED: LazyLock<u64> = LazyLock::new(|| {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
});

fn counters() -> std::sync::MutexGuard<'static, Counters> {
    COUNTERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Eine verbuchte Anfrage an eine Engine
pub fn request(usage: &Usage) {
    let model = usage.model.clone().unwrap_or_default();
    let base: Labels = vec![("engine", usage.engine.to_string()), ("model", model)];
    let mut c = counters();
    let mut with_status = base.clone();
    with_status.push(("status", usage.status.to_string()));
    *c.requests.entry(with_status).or_default() += 1;
    if usage.aborted {
        *c.aborted.entry(base.clone()).or_default() += 1;
    }
    for (kind, n) in [
        ("prompt", usage.prompt_tokens),
        ("completion", usage.completion_tokens),
    ] {
        if let Some(n) = n.filter(|n| *n > 0) {
            let mut labels = base.clone();
            labels.push(("kind", kind.to_string()));
            *c.tokens.entry(labels).or_default() += n;
        }
    }
    c.duration
        .entry(base.clone())
        .or_insert_with(|| Histogram::new(REQUEST_BUCKETS))
        .observe(usage.duration_ms as f64 / 1000.0);
    for (reason, ms) in [("load", usage.wait_load_ms), ("queue", usage.wait_queue_ms)] {
        if let Some(ms) = ms {
            let mut labels = base.clone();
            labels.push(("reason", reason.to_string()));
            c.wait
                .entry(labels)
                .or_insert_with(|| Histogram::new(REQUEST_BUCKETS))
                .observe(ms as f64 / 1000.0);
        }
    }
}

/// Ein Modell wurde geladen (`ok`) oder das Laden ist gescheitert
pub fn model_load(node: &str, engine: &str, model: &str, ok: bool, secs: f64) {
    let base: Labels = vec![
        ("node", node.to_string()),
        ("engine", engine.to_string()),
        ("model", model.to_string()),
    ];
    let mut c = counters();
    let mut with_result = base.clone();
    with_result.push(("result", if ok { "ok" } else { "failed" }.to_string()));
    *c.loads.entry(with_result).or_default() += 1;
    if ok {
        c.load_duration
            .entry(base)
            .or_insert_with(|| Histogram::new(LOAD_BUCKETS))
            .observe(secs);
    }
}

pub fn model_unload(node: &str, engine: &str, model: &str) {
    let labels: Labels = vec![
        ("node", node.to_string()),
        ("engine", engine.to_string()),
        ("model", model.to_string()),
    ];
    *counters().unloads.entry(labels).or_default() += 1;
}

/// Label-Werte nach dem Textformat von Prometheus
fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn labels(l: &[(&str, String)]) -> String {
    if l.is_empty() {
        return String::new();
    }
    let inner: Vec<String> = l
        .iter()
        .map(|(k, v)| format!("{k}=\"{}\"", escape(v)))
        .collect();
    format!("{{{}}}", inner.join(","))
}

/// Sammelt den Text für Prometheus
struct Out(String);

impl Out {
    fn header(&mut self, name: &str, kind: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP {name} {help}");
        let _ = writeln!(self.0, "# TYPE {name} {kind}");
    }

    fn sample(&mut self, name: &str, l: &[(&str, String)], value: impl std::fmt::Display) {
        let _ = writeln!(self.0, "{name}{} {value}", labels(l));
    }

    fn histogram(&mut self, name: &str, help: &str, data: &BTreeMap<Labels, Histogram>) {
        self.header(name, "histogram", help);
        for (l, h) in data {
            for (bound, count) in h.buckets.iter().zip(&h.counts) {
                let mut with_le = l.clone();
                with_le.push(("le", bound.to_string()));
                self.sample(&format!("{name}_bucket"), &with_le, count);
            }
            let mut inf = l.clone();
            inf.push(("le", "+Inf".to_string()));
            self.sample(&format!("{name}_bucket"), &inf, h.count);
            self.sample(&format!("{name}_sum"), l, h.sum);
            self.sample(&format!("{name}_count"), l, h.count);
        }
    }

    fn counter(&mut self, name: &str, help: &str, data: &BTreeMap<Labels, u64>) {
        self.header(name, "counter", help);
        for (l, v) in data {
            self.sample(name, l, v);
        }
    }
}

/// Zustand der Rechner aus dem Status des Schedulers
fn nodes(out: &mut Out, snapshot: &Value) {
    let nodes = snapshot["nodes"].as_array().cloned().unwrap_or_default();
    let node = |n: &Value| vec![("node", n["name"].as_str().unwrap_or("").to_string())];

    out.header(
        "omega_node_in_pool",
        "gauge",
        "1, wenn der Rechner im Pool ist (nicht herausgenommen, keine Wartung)",
    );
    for n in &nodes {
        out.sample(
            "omega_node_in_pool",
            &node(n),
            u8::from(n["out_of_pool"].is_null()),
        );
    }
    out.header(
        "omega_node_budget_bytes",
        "gauge",
        "Speicher für Modelle (gesamt abzüglich Reserve); fehlt, solange unbekannt",
    );
    for n in &nodes {
        if let Some(mb) = n["budget_mb"].as_u64() {
            out.sample("omega_node_budget_bytes", &node(n), mb * MB);
        }
    }
    out.header(
        "omega_node_planned_bytes",
        "gauge",
        "Speicher der geladenen und ladenden Modelle laut Buchhaltung des Proxys",
    );
    for n in &nodes {
        out.sample(
            "omega_node_planned_bytes",
            &node(n),
            n["used_mb"].as_u64().unwrap_or(0) * MB,
        );
    }
    out.header(
        "omega_node_free_bytes",
        "gauge",
        "Tatsächlich freier Speicher laut Agent; fehlt ohne Agent",
    );
    for n in &nodes {
        if let Some(mb) = n["free_mb"].as_u64() {
            out.sample("omega_node_free_bytes", &node(n), mb * MB);
        }
    }
    let gpus = |n: &Value| n["gpus"].as_array().cloned().unwrap_or_default();
    let gpu_labels = |n: &Value, g: &Value| {
        let mut l = node(n);
        l.push(("gpu", g["index"].to_string()));
        l.push(("name", g["name"].as_str().unwrap_or("").to_string()));
        l
    };
    out.header(
        "omega_gpu_memory_total_bytes",
        "gauge",
        "Speicher einer Karte laut Agent",
    );
    for n in &nodes {
        for g in gpus(n) {
            out.sample(
                "omega_gpu_memory_total_bytes",
                &gpu_labels(n, &g),
                g["total_mb"].as_u64().unwrap_or(0) * MB,
            );
        }
    }
    out.header(
        "omega_gpu_memory_used_bytes",
        "gauge",
        "Belegter Speicher einer Karte laut Agent",
    );
    for n in &nodes {
        for g in gpus(n) {
            out.sample(
                "omega_gpu_memory_used_bytes",
                &gpu_labels(n, &g),
                g["used_mb"].as_u64().unwrap_or(0) * MB,
            );
        }
    }

    let models: Vec<(Value, Value)> = nodes
        .iter()
        .flat_map(|n| {
            n["models"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(move |m| (n.clone(), m))
        })
        .collect();
    let model_labels = |n: &Value, m: &Value| {
        let mut l = node(n);
        l.push(("engine", m["engine"].as_str().unwrap_or("").to_string()));
        l.push(("model", m["model"].as_str().unwrap_or("").to_string()));
        l
    };
    out.header(
        "omega_model_loaded",
        "gauge",
        "Modell auf dem Rechner, mit Zustand (loaded, loading, unloading)",
    );
    for (n, m) in &models {
        let mut l = model_labels(n, m);
        l.push(("state", m["state"].as_str().unwrap_or("").to_string()));
        out.sample("omega_model_loaded", &l, 1);
    }
    for (name, field, help) in [
        (
            "omega_model_memory_bytes",
            "mb",
            "Speicher des Modells laut Buchhaltung des Proxys",
        ),
        (
            "omega_model_in_flight",
            "in_flight",
            "Laufende Anfragen an das Modell",
        ),
        (
            "omega_model_waiting",
            "waiting",
            "Anfragen, die auf das Modell warten",
        ),
    ] {
        out.header(name, "gauge", help);
        for (n, m) in &models {
            let v = m[field].as_u64().unwrap_or(0);
            out.sample(
                name,
                &model_labels(n, m),
                if field == "mb" { v * MB } else { v },
            );
        }
    }
    out.header(
        "omega_model_pinned",
        "gauge",
        "1, wenn das Modell laut Zeitplan gepinnt ist",
    );
    for (n, m) in &models {
        out.sample(
            "omega_model_pinned",
            &model_labels(n, m),
            u8::from(m["pinned"].as_bool() == Some(true)),
        );
    }
}

/// Alles, was gerade gilt, als Text für Prometheus
fn render(st: &AppState) -> String {
    let mut out = Out(String::new());
    out.header("omega_build_info", "gauge", "Version des Proxys");
    out.sample(
        "omega_build_info",
        &[("version", env!("CARGO_PKG_VERSION").to_string())],
        1,
    );
    out.header(
        "omega_start_time_seconds",
        "gauge",
        "Start des Proxys (Unix-Zeit)",
    );
    out.sample("omega_start_time_seconds", &[], *STARTED);

    nodes(&mut out, &st.sched.snapshot());

    match st.db.operations_counts() {
        Ok(c) => {
            out.header(
                "omega_users",
                "gauge",
                "Konten, die sich anmelden dürfen (aktiv, nicht gesperrt)",
            );
            out.sample("omega_users", &[], c.users);
            out.header("omega_api_keys", "gauge", "Nicht widerrufene API-Keys");
            out.sample("omega_api_keys", &[], c.keys);
            out.header(
                "omega_mail_outbox",
                "gauge",
                "Mails im Postausgang: pending (noch zu senden), failed (aufgegeben)",
            );
            out.sample(
                "omega_mail_outbox",
                &[("state", "pending".into())],
                c.mail_pending,
            );
            out.sample(
                "omega_mail_outbox",
                &[("state", "failed".into())],
                c.mail_failed,
            );
        }
        Err(e) => tracing::warn!(
            "{}",
            crate::l!(
                "Metriken: Datenbank nicht lesbar: {e:#}",
                "metrics: database not readable: {e:#}"
            )
        ),
    }

    let c = counters();
    out.counter(
        "omega_requests_total",
        "Anfragen an Modelle seit dem Start, nach Status der Antwort",
        &c.requests,
    );
    out.counter(
        "omega_requests_aborted_total",
        "Anfragen, deren Antwort der Client nicht vollständig erhielt",
        &c.aborted,
    );
    out.counter(
        "omega_tokens_total",
        "Token seit dem Start: prompt (Eingabe), completion (Ausgabe)",
        &c.tokens,
    );
    out.histogram(
        "omega_request_duration_seconds",
        "Dauer der Anfragen samt Warten und Streamen",
        &c.duration,
    );
    out.histogram(
        "omega_request_wait_seconds",
        "Wartezeit im Scheduler: load (Laden des Modells), queue (andere Anfragen)",
        &c.wait,
    );
    out.counter(
        "omega_model_loads_total",
        "Ladevorgänge seit dem Start, nach Ergebnis",
        &c.loads,
    );
    out.histogram(
        "omega_model_load_duration_seconds",
        "Dauer erfolgreicher Ladevorgänge",
        &c.load_duration,
    );
    out.counter(
        "omega_model_unloads_total",
        "Entladene Modelle seit dem Start",
        &c.unloads,
    );
    out.0
}

/// Vergleich mit gleicher Laufzeit, damit die Antwortzeit das Token nicht verrät
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

pub async fn endpoint(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let Some(token) = st.metrics_token.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if !same(given, token) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "Token aus [metrics] als Authorization: Bearer <token> mitschicken\n",
        )
            .into_response();
    }
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        render(&st),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_counts_cumulatively() {
        let mut h = Histogram::new(&[1.0, 5.0]);
        for v in [0.5, 3.0, 7.0] {
            h.observe(v);
        }
        assert_eq!(h.counts, [1, 2]);
        assert_eq!((h.count, h.sum), (3, 10.5));
        let mut data = BTreeMap::new();
        data.insert(vec![("model", "a".to_string())], h);
        let mut out = Out(String::new());
        out.histogram("x_seconds", "Hilfe", &data);
        assert!(out.0.contains("x_seconds_bucket{model=\"a\",le=\"1\"} 1\n"));
        assert!(out.0.contains("x_seconds_bucket{model=\"a\",le=\"5\"} 2\n"));
        assert!(
            out.0
                .contains("x_seconds_bucket{model=\"a\",le=\"+Inf\"} 3\n")
        );
        assert!(out.0.contains("x_seconds_count{model=\"a\"} 3\n"));
        assert!(out.0.contains("# TYPE x_seconds histogram\n"));
    }

    #[test]
    fn label_values_are_escaped() {
        assert_eq!(
            labels(&[("model", "a\"b\\c\nd".to_string())]),
            "{model=\"a\\\"b\\\\c\\nd\"}"
        );
        assert_eq!(labels(&[]), "");
    }

    #[test]
    fn node_state_from_the_snapshot() {
        let snapshot = serde_json::json!({ "nodes": [{
            "name": "gpu1", "out_of_pool": null, "budget_mb": 46000, "used_mb": 1000, "free_mb": 30000,
            "gpus": [{ "index": 1, "name": "RTX 3090", "total_mb": 24576, "used_mb": 18432 }],
            "models": [{ "engine": "ollama", "model": "qwen3:0.6b", "state": "loaded", "mb": 1000,
                         "in_flight": 2, "waiting": 1, "pinned": true }]
        }, { "name": "gpu2", "out_of_pool": { "reason": "Wartung" }, "budget_mb": null,
              "used_mb": 0, "free_mb": null, "gpus": [], "models": [] }]});
        let mut out = Out(String::new());
        nodes(&mut out, &snapshot);
        let text = out.0;
        for line in [
            "omega_node_in_pool{node=\"gpu1\"} 1",
            "omega_node_in_pool{node=\"gpu2\"} 0",
            "omega_node_budget_bytes{node=\"gpu1\"} 48234496000",
            "omega_gpu_memory_used_bytes{node=\"gpu1\",gpu=\"1\",name=\"RTX 3090\"} 19327352832",
            "omega_model_loaded{node=\"gpu1\",engine=\"ollama\",model=\"qwen3:0.6b\",state=\"loaded\"} 1",
            "omega_model_in_flight{node=\"gpu1\",engine=\"ollama\",model=\"qwen3:0.6b\"} 2",
            "omega_model_pinned{node=\"gpu1\",engine=\"ollama\",model=\"qwen3:0.6b\"} 1",
        ] {
            assert!(text.contains(&format!("{line}\n")), "fehlt: {line}\n{text}");
        }
        // Unbekanntes fehlt, statt als 0 zu erscheinen
        assert!(!text.contains("omega_node_budget_bytes{node=\"gpu2\"}"));
        assert!(!text.contains("omega_node_free_bytes{node=\"gpu2\"}"));
    }

    #[test]
    fn tokens_compare_in_constant_time_shape() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "ab"));
    }

    fn state(token: Option<&str>) -> AppState {
        use std::sync::Arc;
        let config = crate::config::Config::parse(
            "listen = \"127.0.0.1:8000\"\n[[nodes]]\nname = \"n\"\nmemory_total_mb = 1000\n",
        )
        .unwrap();
        let db = Arc::new(crate::db::Db::open(":memory:").unwrap());
        let key = std::env::temp_dir().join(format!("omega-master-{}", rand::random::<u64>()));
        let vault = crate::recording::Vault::load_or_create(key.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&key);
        AppState {
            sched: crate::scheduler::Scheduler::new(config.nodes, config.scheduler, db.clone())
                .unwrap(),
            db,
            auth: Arc::new(crate::auth::Auth::new(&config.ui, false).unwrap()),
            ui: Arc::new(config.ui),
            login: Arc::new(config.auth),
            metrics_token: token.map(Arc::from),
            directory: None,
            recorder: Arc::new(crate::recording::Recorder {
                cfg: config.recording,
                vault,
            }),
            http: reqwest::Client::new(),
        }
    }

    #[tokio::test]
    async fn endpoint_needs_metrics_config_and_the_token() {
        let bearer = |t: &str| {
            let mut h = HeaderMap::new();
            h.insert(
                header::AUTHORIZATION,
                format!("Bearer {t}").parse().unwrap(),
            );
            h
        };
        // Ohne [metrics] gibt es den Endpunkt nicht
        let off = endpoint(State(state(None)), bearer("x")).await;
        assert_eq!(off.status(), StatusCode::NOT_FOUND);
        let token = "0123456789abcdef0123";
        let st = state(Some(token));
        let none = endpoint(State(st.clone()), HeaderMap::new()).await;
        assert_eq!(none.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(none.headers()[header::WWW_AUTHENTICATE], "Bearer");
        let wrong = endpoint(State(st.clone()), bearer("0123456789abcdef0124")).await;
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
        let ok = endpoint(State(st), bearer(token)).await;
        assert_eq!(ok.status(), StatusCode::OK);
        let body = axum::body::to_bytes(ok.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("omega_users 0"), "{text}");
        assert!(text.contains("omega_api_keys 0"), "{text}");
    }
}
