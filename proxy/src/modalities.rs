//! Was ein Modell als Eingabe versteht (Text, Bild, Video, Audio), was es erzeugt (Text,
//! Embedding, Bild, Audio) und wofür es gedacht ist.
//!
//! Die Engines liefern einen Vorschlag: Ollama über /api/show (`capabilities`), llama-server über
//! /props (`modalities`), solange das Modell geladen ist, und vLLM über den Agenten, der die
//! config.json des Modells liest. Ein Administrator kann Ein- und Ausgabe von Hand festlegen; das
//! gilt dann statt der Erkennung. Der Einsatzzweck ist ein kurzer Freitext je Sprache. Alles
//! zusammen steht in der Tabelle `model_info`, je Modell als engine/modell.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use crate::{
    db::{Db, now},
    engines::{self, Engine, normalize_model},
    i18n::Lang,
    scheduler::Scheduler,
};

/// Was ein Modell als Eingabe verstehen kann, in fester Reihenfolge
pub const INPUTS: [&str; 4] = ["text", "image", "video", "audio"];
/// Was ein Modell erzeugen kann, in fester Reihenfolge
/// "score": Relevanzwerte, wie ein Reranker sie liefert
pub const OUTPUTS: [&str; 5] = ["text", "embedding", "score", "image", "audio"];
/// Längster Einsatzzweck; er steht in einer Zeile neben dem Modell
pub const MAX_PURPOSE: usize = 120;

/// Was eine Engine über ein Modell meldet
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Detection {
    pub input: Vec<String>,
    pub output: Vec<String>,
    /// Was die Engine wörtlich gemeldet hat, etwa "completion, vision"
    pub raw: String,
}

/// Die Erkennung mit Engine und Zeitpunkt, wie sie gespeichert ist
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Detected {
    pub input: Vec<String>,
    pub output: Vec<String>,
    /// Engine, die es gemeldet hat
    pub via: String,
    pub raw: String,
    pub at: i64,
}

/// Was für ein Modell gilt
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ModelInfo {
    /// Eingabe: von Hand festgelegt, sonst erkannt; leer, solange beides fehlt
    pub input: Vec<String>,
    pub output: Vec<String>,
    /// Einsatzzweck je Sprache (Code wie "de"), nur nicht leere
    pub purposes: BTreeMap<String, String>,
    /// Ein- und Ausgabe sind von Hand festgelegt
    pub manual: bool,
    pub detected: Option<Detected>,
}

impl ModelInfo {
    /// Einsatzzweck in der Sprache; fehlt er dort, in der der Installation, sonst in irgendeiner
    pub fn purpose(&self, lang: Lang) -> &str {
        self.purposes
            .get(lang.code())
            .or_else(|| self.purposes.get(Lang::install().code()))
            .or_else(|| self.purposes.values().next())
            .map_or("", String::as_str)
    }
}

/// Einsatzzwecke, wie sie in der Spalte `purpose` stehen: ein JSON-Objekt je Sprache. Ein Text,
/// der kein solches Objekt ist, stammt von einer Version mit nur einer Sprache und gilt als
/// Text in der Sprache der Installation.
fn parse_purposes(stored: &str) -> BTreeMap<String, String> {
    if stored.is_empty() {
        return BTreeMap::new();
    }
    match serde_json::from_str::<BTreeMap<String, String>>(stored) {
        Ok(map) => map.into_iter().filter(|(_, v)| !v.is_empty()).collect(),
        Err(_) => BTreeMap::from([(Lang::install().code().to_string(), stored.to_string())]),
    }
}

fn store_purposes(purposes: &BTreeMap<String, String>) -> String {
    if purposes.is_empty() {
        String::new()
    } else {
        serde_json::to_string(purposes).unwrap_or_default()
    }
}

/// Bringt Modalitäten in die feste Reihenfolge und lässt Unbekanntes und Doppeltes weg
pub fn ordered(list: &[String], allowed: &[&str]) -> Vec<String> {
    allowed
        .iter()
        .filter(|a| list.iter().any(|m| m == *a))
        .map(|a| a.to_string())
        .collect()
}

fn join(list: &[String]) -> String {
    list.join(",")
}

fn split(s: &str) -> Vec<String> {
    s.split(',')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// Ollama: `capabilities` aus /api/show, etwa ["completion", "vision", "tools"]
pub fn from_ollama(show: &Value) -> Option<Detection> {
    let caps: Vec<&str> = show
        .get("capabilities")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if caps.is_empty() {
        return None;
    }
    let mut input = vec!["text"];
    if caps.contains(&"vision") {
        input.push("image");
    }
    if caps.contains(&"audio") {
        input.push("audio");
    }
    let mut output = Vec::new();
    if caps.contains(&"completion") {
        output.push("text");
    }
    if caps.contains(&"embedding") {
        output.push("embedding");
    }
    if output.is_empty() {
        return None;
    }
    Some(Detection {
        input: names(&input),
        output: names(&output),
        raw: caps.join(", "),
    })
}

/// llama-server: `modalities` aus /props, etwa {"vision": true, "audio": false}
pub fn from_llama_props(props: &Value) -> Option<Detection> {
    let m = props.get("modalities")?.as_object()?;
    let on = |k: &str| m.get(k).and_then(Value::as_bool).unwrap_or(false);
    let mut input = vec!["text"];
    if on("vision") {
        input.push("image");
    }
    // Neuere Versionen melden auch video
    if on("video") {
        input.push("video");
    }
    if on("audio") {
        input.push("audio");
    }
    let raw = ["vision", "video", "audio"]
        .iter()
        .filter(|k| m.contains_key(**k))
        .map(|k| format!("{k}: {}", on(k)))
        .collect::<Vec<_>>()
        .join(", ");
    Some(Detection {
        input: names(&input),
        output: names(&["text"]),
        raw,
    })
}

/// Architekturen, die vLLM mit Video annimmt
const VIDEO: [&str; 9] = [
    "Qwen2VL",
    "Qwen2_5_VL",
    "Qwen3VL",
    "Qwen2_5Omni",
    "Qwen3Omni",
    "LlavaOnevision",
    "LlavaNextVideo",
    "Glm4v",
    "InternVL",
];
/// Teile von Architekturnamen, die auf Bilder schließen lassen
const VISION: [&str; 12] = [
    "VL",
    "Vision",
    "Llava",
    "Pixtral",
    "Mllama",
    "Idefics",
    "PaliGemma",
    "MiniCPMV",
    "Molmo",
    "Gemma3ForConditionalGeneration",
    "Gemma3n",
    "Mistral3ForConditionalGeneration",
];
/// Teile von Architekturnamen, die auf Audio schließen lassen
const AUDIO: [&str; 7] = [
    "Whisper", "Audio", "Voxtral", "Ultravox", "Omni", "Speech", "Gemma3n",
];

/// vLLM: Eckdaten aus der config.json laut Agent (`architectures`, `sub_configs`, `pooling`,
/// `pooling_task`)
pub fn from_vllm(facts: &Value) -> Option<Detection> {
    let strings = |key: &str| -> Vec<String> {
        facts
            .get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let archs = strings("architectures");
    if archs.is_empty() {
        return None;
    }
    let subs = strings("sub_configs");
    let pooling = facts
        .get("pooling")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // Ältere Agenten melden nur pooling, nicht wofür
    let task = facts.get("pooling_task").and_then(Value::as_str);
    let any = |parts: &[&str]| archs.iter().any(|a| parts.iter().any(|p| a.contains(p)));
    let has_sub = |name: &str| subs.iter().any(|s| s == name);
    // Whisper und Verwandte hören nur zu
    let audio_only = any(&["Whisper"]);
    let mut input = Vec::new();
    if !audio_only {
        input.push("text");
    }
    if has_sub("vision_config") || any(&VISION) {
        input.push("image");
    }
    if any(&VIDEO) {
        input.push("video");
    }
    if has_sub("audio_config") || any(&AUDIO) {
        input.push("audio");
    }
    // Reine Encoder (BertModel, XLMRobertaModel …) liefern Embeddings; Reranker sind meist
    // Cross-Encoder mit einem Kopf zur Klassifikation (…ForSequenceClassification) und liefern
    // Relevanzwerte, ebenso alles, was mit --task score oder classify läuft
    let encoder = archs
        .iter()
        .all(|a| a.ends_with("Model") && !a.contains("For"));
    let classifier = any(&["ForSequenceClassification"]);
    let output = match task {
        Some("score" | "classify" | "reward") => "score",
        Some("embed" | "embedding") => "embedding",
        _ if classifier => "score",
        _ if pooling || encoder => "embedding",
        _ => "text",
    };
    let mut raw = archs.join(", ");
    match task {
        Some(task) => raw.push_str(&format!(", pooling: {task}")),
        None if pooling => raw.push_str(", pooling"),
        None => {}
    }
    Some(Detection {
        input: ordered(&names(&input), &INPUTS),
        output: names(&[output]),
        raw,
    })
}

/// Was von Hand gilt: Eingabe, Ausgabe (je None: die Erkennung) und Einsatzzwecke
type Settings = (Option<String>, Option<String>, BTreeMap<String, String>);

impl Db {
    /// Alles Bekannte je Modell (engine/modell)
    pub fn model_infos(&self) -> Result<HashMap<String, ModelInfo>> {
        let conn = self.read();
        let mut stmt = conn.prepare(
            "SELECT model, detected_in, detected_out, detected_via, detected_raw, detected_at,
                    input, output, purpose FROM model_info",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let detected = match r.get::<_, Option<i64>>(5)? {
                    Some(at) => Some(Detected {
                        input: split(&r.get::<_, String>(1)?),
                        output: split(&r.get::<_, String>(2)?),
                        via: r.get(3)?,
                        raw: r.get(4)?,
                        at,
                    }),
                    None => None,
                };
                let input: Option<String> = r.get(6)?;
                let output: Option<String> = r.get(7)?;
                let manual = input.is_some() || output.is_some();
                let pick = |own: Option<String>, det: Option<&Vec<String>>| match own {
                    Some(s) => split(&s),
                    None => det.cloned().unwrap_or_default(),
                };
                let info = ModelInfo {
                    input: pick(input, detected.as_ref().map(|d| &d.input)),
                    output: pick(output, detected.as_ref().map(|d| &d.output)),
                    purposes: parse_purposes(&r.get::<_, String>(8)?),
                    manual,
                    detected,
                };
                Ok((r.get::<_, String>(0)?, info))
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    pub fn model_info(&self, model: &str) -> Result<ModelInfo> {
        Ok(self.model_infos()?.remove(model).unwrap_or_default())
    }

    /// Speichert, was eine Engine über ein Modell meldet
    pub fn set_detection(&self, model: &str, via: Engine, d: &Detection) -> Result<()> {
        self.conn().execute(
            "INSERT INTO model_info (model, detected_in, detected_out, detected_via, detected_raw, detected_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (model) DO UPDATE SET detected_in = ?2, detected_out = ?3,
                 detected_via = ?4, detected_raw = ?5, detected_at = ?6",
            params![model, join(&d.input), join(&d.output), via.as_str(), d.raw, now()],
        )?;
        Ok(())
    }

    /// Legt Ein- und Ausgabe von Hand fest (None: die Erkennung gilt) und setzt den
    /// Einsatzzweck je Sprache (leere fallen weg). Stimmt die Angabe mit der Erkennung überein,
    /// gilt wieder die Erkennung, damit eine spätere Erkennung durchschlägt. Liefert, ob sich
    /// etwas geändert hat.
    pub fn set_model_info(
        &self,
        actor: &str,
        model: &str,
        input: Option<Vec<String>>,
        output: Option<Vec<String>>,
        purposes: &BTreeMap<String, String>,
    ) -> Result<bool> {
        let purposes: BTreeMap<String, String> = purposes
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let before = self.model_info(model)?;
        let (input, output) = match (&before.detected, input, output) {
            (Some(d), Some(i), Some(o)) if i == d.input && o == d.output => (None, None),
            (_, i, o) => (i, o),
        };
        let stored: Option<Settings> = self
            .read()
            .query_row(
                "SELECT input, output, purpose FROM model_info WHERE model = ?1",
                params![model],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        parse_purposes(&r.get::<_, String>(2)?),
                    ))
                },
            )
            .optional()?;
        let new = (
            input.as_deref().map(join),
            output.as_deref().map(join),
            purposes,
        );
        if stored.as_ref() == Some(&new)
            || (stored.is_none() && new == (None, None, BTreeMap::new()))
        {
            return Ok(false);
        }
        self.conn().execute(
            "INSERT INTO model_info (model, input, output, purpose) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (model) DO UPDATE SET input = ?2, output = ?3, purpose = ?4",
            params![model, new.0, new.1, store_purposes(&new.2)],
        )?;
        let purpose = new
            .2
            .iter()
            .map(|(lang, text)| format!("{lang}: „{text}“"))
            .collect::<Vec<_>>()
            .join(", ");
        let after = self.model_info(model)?;
        let list = |l: &[String]| {
            if l.is_empty() {
                "–".to_string()
            } else {
                l.join(", ")
            }
        };
        let detail = if after.manual {
            crate::l!(
                "{model}: Eingabe {} und Ausgabe {} von Hand, Zweck {purpose}",
                "{model}: input {} and output {} set by hand, purpose {purpose}",
                list(&after.input),
                list(&after.output)
            )
        } else {
            crate::l!(
                "{model}: Eingabe und Ausgabe laut Erkennung, Zweck {purpose}",
                "{model}: input and output as detected, purpose {purpose}"
            )
        };
        self.audit(actor, "model.info", &detail)?;
        Ok(true)
    }
}

/// Wann ein Modell zuletzt vergeblich erkannt werden sollte; danach erst nach [`RETRY`] wieder
static TRIED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);
const RETRY: Duration = Duration::from_secs(600);

/// Fragt die Engines nach einem Modell, Rechner für Rechner, bis einer antwortet
async fn detect_one(
    sched: &Scheduler,
    engine: Engine,
    model: &str,
    nodes: &[usize],
) -> Option<Detection> {
    for &node in nodes {
        let found = match engine {
            Engine::Ollama => {
                let Some(base) = sched.engine_url(node, engine) else {
                    continue;
                };
                engines::ollama_show(&sched.http, base, model)
                    .await
                    .ok()
                    .and_then(|v| from_ollama(&v))
            }
            // Nur geladen: der Router lädt ein Modell sonst womöglich für die Frage
            Engine::LlamaCpp => {
                let Some(base) = sched.engine_url(node, engine) else {
                    continue;
                };
                if !sched.is_loaded(node, engine, model) {
                    continue;
                }
                engines::llama_model_props(&sched.http, base, model)
                    .await
                    .ok()
                    .and_then(|v| from_llama_props(&v))
            }
            Engine::Vllm => {
                let Some(agent) = sched.nodes[node].agent.as_ref() else {
                    continue;
                };
                engines::vllm_model_facts(&sched.http, agent, model)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|v| from_vllm(&v))
            }
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Erkennt die Modelle, für die noch nichts bekannt ist; mit `force` alle, auch die schon
/// erkannten und die, deren letzter Versuch kurz zurückliegt. Liefert, wie viele erkannt wurden.
pub async fn detect(sched: &Scheduler, db: &Db, force: bool) -> Result<usize> {
    let known = db.model_infos()?;
    let mut found = 0;
    for (engine, model, nodes) in sched.catalog_entries() {
        let model = normalize_model(engine, &model);
        let id = format!("{}/{model}", engine.as_str());
        if !force {
            if known.get(&id).is_some_and(|i| i.detected.is_some()) {
                continue;
            }
            let tried = TRIED.lock().unwrap().get(&id).copied();
            if tried.is_some_and(|t| t.elapsed() < RETRY) {
                continue;
            }
        }
        let nodes: Vec<usize> = nodes
            .iter()
            .filter_map(|(name, _)| sched.node_index(name))
            .collect();
        // Ein llama.cpp-Modell, das nirgends geladen ist, wird gar nicht gefragt; das ist kein
        // Fehlversuch, also ohne Wartezeit: sobald es geladen ist, kommt es dran
        if engine == Engine::LlamaCpp && !nodes.iter().any(|&n| sched.is_loaded(n, engine, &model))
        {
            continue;
        }
        match detect_one(sched, engine, &model, &nodes).await {
            Some(d) => {
                TRIED.lock().unwrap().remove(&id);
                db.set_detection(&id, engine, &d)?;
                found += 1;
            }
            None => {
                TRIED.lock().unwrap().insert(id, Instant::now());
            }
        }
    }
    Ok(found)
}

/// Erkennt neue Modelle im Hintergrund, einmal in der Minute
pub fn spawn_detector(sched: Arc<Scheduler>, db: Arc<Db>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            if let Err(e) = detect(&sched, &db, false).await {
                tracing::warn!(
                    "{}",
                    crate::l!(
                        "Modalitäten erkennen: {:#}",
                        "detecting modalities: {:#}",
                        e
                    )
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn s(list: &[&str]) -> Vec<String> {
        names(list)
    }

    #[test]
    fn ollama_capabilities() {
        let d = from_ollama(&json!({ "capabilities": ["completion", "vision", "tools"] })).unwrap();
        assert_eq!((d.input, d.output), (s(&["text", "image"]), s(&["text"])));
        assert_eq!(d.raw, "completion, vision, tools");
        let e = from_ollama(&json!({ "capabilities": ["embedding"] })).unwrap();
        assert_eq!((e.input, e.output), (s(&["text"]), s(&["embedding"])));
        // Ältere Ollama-Versionen melden keine capabilities
        assert!(from_ollama(&json!({ "modelfile": "" })).is_none());
        assert!(from_ollama(&json!({ "capabilities": ["tools"] })).is_none());
    }

    #[test]
    fn llama_props_modalities() {
        let d =
            from_llama_props(&json!({ "modalities": { "vision": true, "audio": false } })).unwrap();
        assert_eq!((d.input, d.output), (s(&["text", "image"]), s(&["text"])));
        assert_eq!(d.raw, "vision: true, audio: false");
        // Neuere llama-server melden auch Video
        let v = from_llama_props(
            &json!({ "modalities": { "vision": true, "video": true, "audio": true } }),
        )
        .unwrap();
        assert_eq!(v.input, s(&["text", "image", "video", "audio"]));
        assert_eq!(v.raw, "vision: true, video: true, audio: true");
        assert!(from_llama_props(&json!({ "role": "router" })).is_none());
    }

    #[test]
    fn vllm_architectures() {
        let vl = from_vllm(&json!({
            "architectures": ["Qwen2_5_VLForConditionalGeneration"],
            "sub_configs": ["vision_config"], "pooling": false,
        }))
        .unwrap();
        assert_eq!(vl.input, s(&["text", "image", "video"]));
        assert_eq!(vl.output, s(&["text"]));
        let whisper =
            from_vllm(&json!({ "architectures": ["WhisperForConditionalGeneration"] })).unwrap();
        assert_eq!(
            (whisper.input, whisper.output),
            (s(&["audio"]), s(&["text"]))
        );
        let bert = from_vllm(&json!({ "architectures": ["BertModel"] })).unwrap();
        assert_eq!(bert.output, s(&["embedding"]));
        let pooled =
            from_vllm(&json!({ "architectures": ["Qwen3ForCausalLM"], "pooling": true })).unwrap();
        assert_eq!(
            (pooled.output, pooled.raw.as_str()),
            (s(&["embedding"]), "Qwen3ForCausalLM, pooling")
        );
        // Reranker: an der Architektur oder an --task score
        let reranker =
            from_vllm(&json!({ "architectures": ["XLMRobertaForSequenceClassification"] }))
                .unwrap();
        assert_eq!(
            (reranker.input, reranker.output),
            (s(&["text"]), s(&["score"]))
        );
        let scored = from_vllm(&json!({
            "architectures": ["Qwen3ForCausalLM"], "pooling": true, "pooling_task": "score",
        }))
        .unwrap();
        assert_eq!(
            (scored.output, scored.raw.as_str()),
            (s(&["score"]), "Qwen3ForCausalLM, pooling: score")
        );
        // Ausdrücklich als Embedding gestartet, auch mit Kopf zur Klassifikation
        let embed = from_vllm(&json!({
            "architectures": ["BertForSequenceClassification"], "pooling": true, "pooling_task": "embed",
        }))
        .unwrap();
        assert_eq!(embed.output, s(&["embedding"]));
        let llm = from_vllm(&json!({ "architectures": ["LlamaForCausalLM"] })).unwrap();
        assert_eq!((llm.input, llm.output), (s(&["text"]), s(&["text"])));
        assert!(from_vllm(&json!({})).is_none());
    }

    #[test]
    fn manual_setting_wins_and_falls_back_to_detection() {
        let db = Db::open(":memory:").unwrap();
        let chat = de("Chat");
        let m = "ollama/gemma3:27b";
        let det = Detection {
            input: s(&["text", "image"]),
            output: s(&["text"]),
            raw: "completion, vision".into(),
        };
        db.set_detection(m, Engine::Ollama, &det).unwrap();
        let info = db.model_info(m).unwrap();
        assert_eq!(
            (info.input.clone(), info.manual),
            (s(&["text", "image"]), false)
        );
        assert_eq!(info.detected.unwrap().via, "ollama");

        // Von Hand: nur Text
        assert!(
            db.set_model_info("admin", m, Some(s(&["text"])), Some(s(&["text"])), &chat)
                .unwrap()
        );
        let info = db.model_info(m).unwrap();
        assert_eq!(
            (info.input.clone(), info.manual, info.purpose(Lang::DE)),
            (s(&["text"]), true, "Chat")
        );
        // Dasselbe noch einmal ändert nichts und schreibt nichts ins Audit-Log
        assert!(
            !db.set_model_info("admin", m, Some(s(&["text"])), Some(s(&["text"])), &chat)
                .unwrap()
        );
        // Wie erkannt: die Erkennung gilt wieder
        assert!(
            db.set_model_info(
                "admin",
                m,
                Some(s(&["text", "image"])),
                Some(s(&["text"])),
                &chat
            )
            .unwrap()
        );
        assert!(!db.model_info(m).unwrap().manual);
        // Eine neue Erkennung schlägt durch
        let det2 = Detection {
            input: s(&["text"]),
            output: s(&["text"]),
            raw: "completion".into(),
        };
        db.set_detection(m, Engine::Ollama, &det2).unwrap();
        assert_eq!(db.model_info(m).unwrap().input, s(&["text"]));
        assert_eq!(
            db.audit_log(10)
                .unwrap()
                .iter()
                .filter(|e| e.2 == "model.info")
                .count(),
            2
        );
    }

    #[test]
    fn unknown_model_without_detection() {
        let db = Db::open(":memory:").unwrap();
        assert_eq!(db.model_info("llamacpp/x").unwrap(), ModelInfo::default());
        // Nur ein Zweck, ohne Erkennung
        db.set_model_info("admin", "llamacpp/x", None, None, &de("Coding"))
            .unwrap();
        let info = db.model_info("llamacpp/x").unwrap();
        assert_eq!(
            (info.input.len(), info.manual, info.purpose(Lang::DE)),
            (0, false, "Coding")
        );
    }

    fn de(text: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("de".to_string(), text.to_string())])
    }

    #[test]
    fn purpose_per_language_with_fallback() {
        let db = Db::open(":memory:").unwrap();
        let both = BTreeMap::from([
            ("de".to_string(), "Programmieren".to_string()),
            ("en".to_string(), "Programming".to_string()),
            // Leere Sprachen fallen weg
            ("fr".to_string(), String::new()),
        ]);
        db.set_model_info("admin", "ollama/m:latest", None, None, &both)
            .unwrap();
        let info = db.model_info("ollama/m:latest").unwrap();
        assert_eq!(info.purposes.len(), 2);
        assert_eq!(info.purpose(Lang::DE), "Programmieren");
        assert_eq!(info.purpose(Lang::EN), "Programming");
        // Nur Deutsch: Englisch bekommt den Text der Installation (Deutsch)
        db.set_model_info("admin", "ollama/m:latest", None, None, &de("Nur deutsch"))
            .unwrap();
        let info = db.model_info("ollama/m:latest").unwrap();
        assert_eq!(info.purpose(Lang::EN), "Nur deutsch");
        // Nur Englisch: Deutsch bekommt den einzigen, den es gibt
        let en = BTreeMap::from([("en".to_string(), "Only English".to_string())]);
        db.set_model_info("admin", "ollama/m:latest", None, None, &en)
            .unwrap();
        assert_eq!(
            db.model_info("ollama/m:latest").unwrap().purpose(Lang::DE),
            "Only English"
        );
        // Ein Zweck aus der Version mit nur einer Sprache gilt in der der Installation
        db.conn()
            .execute(
                "UPDATE model_info SET purpose = 'Alter Text' WHERE model = 'ollama/m:latest'",
                [],
            )
            .unwrap();
        let info = db.model_info("ollama/m:latest").unwrap();
        assert_eq!(
            info.purposes,
            BTreeMap::from([(Lang::install().code().to_string(), "Alter Text".to_string())])
        );
    }

    #[test]
    fn order_and_filter() {
        assert_eq!(
            ordered(&s(&["audio", "text", "foo", "text"]), &INPUTS),
            s(&["text", "audio"])
        );
        assert_eq!(
            ordered(&s(&["text", "score"]), &OUTPUTS),
            s(&["text", "score"])
        );
    }
}
