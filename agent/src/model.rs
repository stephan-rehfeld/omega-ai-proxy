//! Eckdaten des Modells einer vLLM-Instanz, aus denen der Proxy ableitet, was das Modell als
//! Eingabe versteht und was es erzeugt.
//!
//! Der Agent liest dazu die `config.json` des Modells: aus dem Verzeichnis, wenn der Startbefehl
//! einen Pfad nennt, sonst aus dem Cache von Hugging Face (`HF_HUB_CACHE`, `HF_HOME/hub` oder
//! `~/.cache/huggingface/hub`, Umgebung der Instanz vor der des Agenten). Läuft vLLM in einem
//! Container, liegt der Cache oft nur dort; dann bleibt es bei der Angabe im Proxy.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ModelFacts {
    /// `architectures` aus config.json, etwa "Qwen2_5_VLForConditionalGeneration"
    pub architectures: Vec<String>,
    /// Teilkonfigurationen wie "vision_config" oder "audio_config"
    pub sub_configs: Vec<String>,
    /// Läuft die Instanz als Embedding-/Pooling-Modell (--task embed, --runner pooling …)?
    pub pooling: bool,
    /// Die Aufgabe dazu, wie im Startbefehl: "embed", "score" (Reranker), "classify" …
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pooling_task: Option<String>,
}

/// Das Modell, das der Startbefehl lädt: das Argument nach `serve` oder nach `--model`
pub fn model_argument(command: &[String]) -> Option<&str> {
    let mut args = command.iter().map(String::as_str);
    let mut after_serve = None;
    while let Some(arg) = args.next() {
        if let Some(m) = arg.strip_prefix("--model=") {
            return Some(m);
        }
        if arg == "--model" {
            return args.next();
        }
        if arg == "serve" && after_serve.is_none() {
            after_serve = args.clone().next().filter(|a| !a.starts_with('-'));
        }
    }
    after_serve
}

/// Als was der Startbefehl die Instanz startet, wenn als Embedding-, Reranking- oder
/// Pooling-Modell: der Wert von --task, --runner oder --convert, etwa "embed" oder "score"
pub fn pooling_task(command: &[String]) -> Option<String> {
    let mut args = command.iter().map(String::as_str).peekable();
    let mut found = None;
    while let Some(arg) = args.next() {
        let (flag, value) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (arg, None),
        };
        if !matches!(flag, "--task" | "--runner" | "--convert") {
            continue;
        }
        let value = value.or_else(|| args.next()).unwrap_or_default();
        if matches!(
            value,
            "embed" | "embedding" | "pooling" | "score" | "reward" | "classify"
        ) {
            // --runner pooling sagt nur, dass es gepoolt wird; --convert oder --task sagt, wofür
            if value != "pooling" {
                return Some(value.to_string());
            }
            found = Some(value.to_string());
        }
    }
    found
}

/// Verzeichnis des Caches von Hugging Face; Umgebung der Instanz vor der des Agenten
fn hub_dir(env: &HashMap<String, String>) -> Option<PathBuf> {
    let var = |name: &str| {
        env.get(name)
            .cloned()
            .or_else(|| std::env::var(name).ok())
            .filter(|v| !v.is_empty())
    };
    if let Some(dir) = var("HF_HUB_CACHE") {
        return Some(dir.into());
    }
    if let Some(home) = var("HF_HOME") {
        return Some(Path::new(&home).join("hub"));
    }
    var("HOME").map(|home| Path::new(&home).join(".cache/huggingface/hub"))
}

/// Pfad der config.json zu einem Modell (Verzeichnis oder Name bei Hugging Face)
fn config_path(model: &str, env: &HashMap<String, String>) -> Option<PathBuf> {
    let dir = Path::new(model);
    if dir.is_dir() {
        return Some(dir.join("config.json")).filter(|p| p.is_file());
    }
    // Hugging Face legt "org/name" als models--org--name ab, die Dateien je Stand unter snapshots
    let repo = hub_dir(env)?.join(format!("models--{}", model.replace('/', "--")));
    if let Ok(rev) = std::fs::read_to_string(repo.join("refs/main")) {
        let path = repo.join("snapshots").join(rev.trim()).join("config.json");
        if path.is_file() {
            return Some(path);
        }
    }
    std::fs::read_dir(repo.join("snapshots"))
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path().join("config.json"))
        .find(|p| p.is_file())
}

/// Eckdaten aus dem Inhalt einer config.json
pub fn facts_from_config(config: &Value, pooling_task: Option<String>) -> ModelFacts {
    let architectures = config
        .get("architectures")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut sub_configs: Vec<String> = config
        .as_object()
        .map(|o| {
            o.iter()
                .filter(|(k, v)| k.ends_with("_config") && v.is_object())
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default();
    sub_configs.sort();
    ModelFacts {
        architectures,
        sub_configs,
        pooling: pooling_task.is_some(),
        pooling_task,
    }
}

/// Eckdaten des Modells, das der Befehl startet; None, solange die config.json nicht zu finden ist
pub fn facts(command: &[String], env: &HashMap<String, String>) -> Option<ModelFacts> {
    let path = config_path(model_argument(command)?, env)?;
    let config: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    Some(facts_from_config(&config, pooling_task(command)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cmd(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn finds_the_model_in_the_command() {
        let serve = cmd(&["vllm", "serve", "Qwen/Qwen2.5-VL-7B", "--port", "{port}"]);
        assert_eq!(model_argument(&serve), Some("Qwen/Qwen2.5-VL-7B"));
        let docker = cmd(&[
            "docker", "run", "img", "vllm", "serve", "org/m", "--host", "x",
        ]);
        assert_eq!(model_argument(&docker), Some("org/m"));
        let old = cmd(&[
            "python",
            "-m",
            "vllm.entrypoints.openai.api_server",
            "--model",
            "a/b",
        ]);
        assert_eq!(model_argument(&old), Some("a/b"));
        assert_eq!(model_argument(&cmd(&["x", "--model=c/d"])), Some("c/d"));
        assert_eq!(
            model_argument(&cmd(&["vllm", "serve", "--port", "1"])),
            None
        );
    }

    #[test]
    fn recognizes_pooling_models() {
        let task = |args: &[&str]| pooling_task(&cmd(args));
        assert_eq!(
            task(&["vllm", "serve", "m", "--task", "embed"]).as_deref(),
            Some("embed")
        );
        assert_eq!(
            task(&["vllm", "serve", "m", "--task=score"]).as_deref(),
            Some("score")
        );
        assert_eq!(
            task(&["vllm", "serve", "m", "--runner=pooling"]).as_deref(),
            Some("pooling")
        );
        // --convert sagt genauer, wofür, egal in welcher Reihenfolge
        assert_eq!(
            task(&[
                "vllm",
                "serve",
                "m",
                "--runner",
                "pooling",
                "--convert",
                "classify"
            ])
            .as_deref(),
            Some("classify")
        );
        assert_eq!(task(&["vllm", "serve", "m", "--task", "generate"]), None);
    }

    #[test]
    fn reads_architectures_and_sub_configs() {
        let config = json!({
            "architectures": ["Qwen2_5_VLForConditionalGeneration"],
            "vision_config": { "depth": 32 },
            "text_config": {},
            "rope_config": 1,
        });
        assert_eq!(
            facts_from_config(&config, None),
            ModelFacts {
                architectures: vec!["Qwen2_5_VLForConditionalGeneration".into()],
                sub_configs: vec!["text_config".into(), "vision_config".into()],
                pooling: false,
                pooling_task: None,
            }
        );
    }

    #[test]
    fn finds_config_in_a_directory_and_in_the_hub_cache() {
        let base = std::env::temp_dir().join(format!("omega-model-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // Modell als Verzeichnis
        let dir = base.join("local");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"architectures":["LlamaForCausalLM"]}"#,
        )
        .unwrap();
        let local = cmd(&["vllm", "serve", dir.to_str().unwrap()]);
        assert_eq!(
            facts(&local, &HashMap::new()).unwrap().architectures,
            ["LlamaForCausalLM"]
        );
        // Modell im Cache von Hugging Face, Stand laut refs/main
        let repo = base.join("hf/hub/models--org--whisper");
        std::fs::create_dir_all(repo.join("snapshots/abc")).unwrap();
        std::fs::create_dir_all(repo.join("refs")).unwrap();
        std::fs::write(repo.join("refs/main"), "abc\n").unwrap();
        std::fs::write(
            repo.join("snapshots/abc/config.json"),
            r#"{"architectures":["WhisperForConditionalGeneration"]}"#,
        )
        .unwrap();
        let env = HashMap::from([(
            "HF_HOME".to_string(),
            base.join("hf").to_str().unwrap().to_string(),
        )]);
        let hub = cmd(&["vllm", "serve", "org/whisper"]);
        assert_eq!(
            facts(&hub, &env).unwrap().architectures,
            ["WhisperForConditionalGeneration"]
        );
        // Noch nicht heruntergeladen
        assert!(facts(&cmd(&["vllm", "serve", "org/fehlt"]), &env).is_none());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
