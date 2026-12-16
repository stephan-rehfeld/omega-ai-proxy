//! Start des Agenten als eigener Prozess: Fehler in der Konfiguration, Meldungen beim Start
//! und Beenden mit SIGTERM. nvidia-smi ist ein Skript in einem eigenen Verzeichnis, das nur im
//! PATH des gestarteten Agenten steht; parallele Tests stören sich so nicht.

use std::{
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::{Duration, Instant},
};

use tokio::process::Command;

/// Eigenes Verzeichnis je Test
fn dir(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("omega-agent-start-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Ein Agent auf Deutsch, unabhängig von der Locale des Rechners
fn agent(dir: &Path, config: &str) -> Command {
    let path = dir.join("agent.toml");
    std::fs::write(&path, config).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_omega-agent"));
    cmd.arg("--config")
        .arg(path)
        .env("LANG", "de_DE.UTF-8")
        .env("NO_COLOR", "1")
        .env_remove("LC_ALL")
        .env_remove("LC_MESSAGES")
        .env_remove("OMEGA_AGENT_TOKEN")
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// Ein nvidia-smi, das `script` (Shell) ausführt, vorn im PATH
fn fake_nvidia_smi(cmd: &mut Command, dir: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let file = bin.join("nvidia-smi");
    std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    cmd.env("PATH", format!("{}:{path}", bin.display()));
}

const TWO_GPUS: &str = "printf '0, NVIDIA GeForce RTX 3090, 24576, 1024\\n1, NVIDIA GeForce RTX 3090, 24576, 20480\\n'";

/// Ein Agent, der wegen der Konfiguration gar nicht erst startet
async fn refused(dir: &Path, config: &str) -> String {
    let out = agent(dir, config).output().await.unwrap();
    assert!(!out.status.success());
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Freier Port, im ganzen Testlauf nur einmal vergeben: Das System gibt einen eben freigegebenen
/// Port gern gleich wieder aus, und zwei parallele Tests sprächen dann mit demselben Agenten
fn free_port() -> u16 {
    static USED: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
    let mut used = USED.lock().unwrap();
    loop {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        if !used.contains(&port) {
            used.push(port);
            return port;
        }
    }
}

/// Konfiguration eines Agenten, der auf `port` lauscht
fn config(dir: &Path, port: u16, memory: &str) -> String {
    format!(
        "listen = \"127.0.0.1:{port}\"\ntoken = \"geheim\"\nlog_dir = \"{}\"\n{memory}",
        dir.join("logs").display()
    )
}

/// Startet den Agenten, fragt /v1/memory ab und beendet ihn mit SIGTERM; gibt die Antwort
/// (Status, JSON) und die Ausgabe zurück
async fn run(mut cmd: Command, port: u16) -> ((u16, serde_json::Value), Output) {
    let child = cmd.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_err()
    {
        assert!(Instant::now() < deadline, "Agent lauscht nicht");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let resp = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/v1/memory"))
        .bearer_auth("geheim")
        .send()
        .await
        .unwrap();
    let answer = (resp.status().as_u16(), resp.json().await.unwrap());
    // SAFETY: kill() hat keine Vorbedingungen; der Prozess gehört diesem Test.
    unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGTERM) };
    let out = tokio::time::timeout(Duration::from_secs(15), child.wait_with_output())
        .await
        .expect("Agent endet nicht nach SIGTERM")
        .unwrap();
    (answer, out)
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test]
async fn missing_configuration_names_the_file() {
    let dir = dir("missing");
    let out = Command::new(env!("CARGO_BIN_EXE_omega-agent"))
        .arg("--config")
        .arg(dir.join("gibt-es-nicht.toml"))
        .env("LANG", "de_DE.UTF-8")
        .env_remove("LC_ALL")
        .env_remove("LC_MESSAGES")
        .output()
        .await
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("Konfiguration") && err.contains("gibt-es-nicht.toml lesen"),
        "{err}"
    );
}

#[tokio::test]
async fn invalid_configuration_is_refused() {
    let dir = dir("invalid");
    let err = refused(&dir, "token = \"geheim\"\nport = 9100\n").await;
    assert!(
        err.contains("Konfiguration parsen") && err.contains("port"),
        "{err}"
    );
}

#[tokio::test]
async fn language_from_configuration_overrides_the_system() {
    // Die Locale ist deutsch, die Konfiguration sagt englisch
    let dir = dir("language");
    let err = refused(&dir, "language = \"en\"\n").await;
    assert!(
        err.contains("give token in the configuration or OMEGA_AGENT_TOKEN"),
        "{err}"
    );
}

#[tokio::test]
async fn placeholder_token_is_refused() {
    let dir = dir("placeholder");
    let err = refused(&dir, "token = \"ERSETZEN-durch-ein-zufaelliges-Token\"\n").await;
    assert!(err.contains("token ist nicht gesetzt"), "{err}");
    // Ebenso über die Umgebung
    let out = agent(&dir, "")
        .env("OMEGA_AGENT_TOKEN", "  ")
        .output()
        .await
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("token ist nicht gesetzt"));
}

#[tokio::test]
async fn empty_gpu_selection_is_refused() {
    let dir = dir("empty-gpus");
    let err = refused(&dir, &config(&dir, free_port(), "[memory]\ngpus = []\n")).await;
    assert!(err.contains("[memory] gpus ist leer"), "{err}");
}

#[tokio::test]
async fn reports_memory_of_the_selected_cards_and_stops_on_sigterm() {
    let dir = dir("nvidia");
    let port = free_port();
    let mut cmd = agent(
        &dir,
        // Ohne source sucht der Agent selbst und nimmt nvidia-smi
        &config(&dir, port, "[memory]\ngpus = [1]\n"),
    );
    fake_nvidia_smi(&mut cmd, &dir, TWO_GPUS);
    let ((status, memory), out) = run(cmd, port).await;
    assert_eq!(status, 200);
    assert_eq!(
        (&memory["total_mb"], &memory["used_mb"], &memory["source"]),
        (
            &serde_json::json!(24576),
            &serde_json::json!(20480),
            &serde_json::json!("nvidia-smi")
        )
    );
    assert_eq!(memory["gpus"][0]["index"], 1);
    assert!(out.status.success(), "{out:?}");
    let log = stdout(&out);
    for line in [
        "Speicher aus nvidia-smi: 24576 MB, davon 20480 MB belegt",
        "Karte 1 (NVIDIA GeForce RTX 3090): 24576 MB, davon 20480 MB belegt",
        &format!("Agent lauscht auf 127.0.0.1:{port}"),
        "beende alle vLLM-Instanzen",
    ] {
        assert!(log.contains(line), "{line}: {log}");
    }
    assert!(!log.contains("Karte 0"), "{log}");
}

#[tokio::test]
async fn unreadable_memory_is_only_a_warning() {
    // Der Agent startet trotzdem; der Proxy bekommt den Fehler bei jeder Abfrage. Das Log ist
    // englisch, wie in der Konfiguration eingestellt.
    let dir = dir("nvidia-fails");
    let port = free_port();
    let mut cmd = agent(
        &dir,
        &config(
            &dir,
            port,
            "language = \"en\"\n[memory]\nsource = \"nvidia\"\n",
        ),
    );
    fake_nvidia_smi(
        &mut cmd,
        &dir,
        "echo 'NVIDIA-SMI has failed because it could not communicate' >&2; exit 9",
    );
    let ((status, error), out) = run(cmd, port).await;
    assert_eq!(status, 500);
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("NVIDIA-SMI has failed"),
        "{error}"
    );
    let log = stdout(&out);
    assert!(
        log.contains("memory not readable (Nvidia): nvidia-smi: NVIDIA-SMI has failed"),
        "{log}"
    );
    for line in [
        &format!("agent listening on 127.0.0.1:{port}"),
        "stopping all vLLM instances",
    ] {
        assert!(log.contains(line), "{line}: {log}");
    }
}

#[tokio::test]
async fn automatic_search_with_selected_cards_names_every_reason() {
    let dir = dir("auto-gpus");
    let port = free_port();
    let mut cmd = agent(&dir, &config(&dir, port, "[memory]\ngpus = [5]\n"));
    cmd.env("RUST_LOG", "omega_agent=debug");
    fake_nvidia_smi(&mut cmd, &dir, TWO_GPUS);
    let ((status, _), out) = run(cmd, port).await;
    assert_eq!(status, 500);
    let log = stdout(&out);
    for part in [
        "nvidia-smi nicht nutzbar: Karten [5] nicht gefunden; vorhanden: 0, 1",
        "amdgpu nicht nutzbar",
        "Speicher nicht lesbar (Auto): [memory] gpus ist gesetzt, aber keine Quelle passt; \
         nvidia-smi: Karten [5] nicht gefunden; vorhanden: 0, 1; amdgpu: ",
    ] {
        assert!(log.contains(part), "{part}: {log}");
    }
}

#[tokio::test]
async fn automatic_search_falls_back_to_unified_memory() {
    // nvidia-smi auf einer DGX Spark: Karten ohne eigenen Speicher. Diesmal ist das System
    // englisch eingestellt.
    let dir = dir("auto-unified");
    let port = free_port();
    let mut cmd = agent(&dir, &config(&dir, port, ""));
    cmd.env("LANG", "en_US.UTF-8")
        .env("RUST_LOG", "omega_agent=debug");
    fake_nvidia_smi(&mut cmd, &dir, "echo '0, NVIDIA GB10, [N/A], [N/A]'");
    let ((status, memory), out) = run(cmd, port).await;
    assert_eq!(status, 200, "{memory}");
    let source = memory["source"].as_str().unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(source, "macos");
    } else {
        // amdgpu nur auf einem Rechner mit großer AMD-Karte
        assert!(source == "meminfo" || source == "amdgpu", "{source}");
    }
    let log = stdout(&out);
    assert!(log.contains(&format!("memory from {source}")), "{log}");
    assert!(
        log.contains("nvidia-smi not usable: nvidia-smi reports no memory: 0, NVIDIA GB10"),
        "{log}"
    );
    assert!(
        source == "amdgpu" || log.contains("amdgpu not usable"),
        "{log}"
    );
}
