//! Belegter Speicher des Rechners. Woher er kommt, stellt `[memory] source` in der
//! Konfiguration ein; ohne Angabe sucht der Agent selbst (siehe [`Source::Auto`]).

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Debug)]
pub struct Memory {
    pub total_mb: u64,
    /// Belegt; der Proxy misst ein Modell als Zunahme dieses Werts beim Laden
    pub used_mb: u64,
    /// Frei, wenn das mehr ist als total_mb − used_mb sagt: auf dem Mac zählt used_mb nur den
    /// fest gebundenen Speicher (dort liegen die Modelle), frei ist aber auch durch den übrigen
    /// Systemspeicher begrenzt. Ohne Angabe gilt total_mb − used_mb.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_mb: Option<u64>,
    pub source: &'static str,
    /// Die Karten einzeln (NVIDIA, AMD); bei Unified Memory leer
    pub gpus: Vec<Gpu>,
}

/// Speicher einer Grafikkarte
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Gpu {
    /// Nummer wie bei nvidia-smi bzw. die Reihenfolge der AMD-Karten
    pub index: u32,
    pub name: String,
    pub total_mb: u64,
    pub used_mb: u64,
}

impl Memory {
    /// Summe über die Karten
    fn of_gpus(gpus: Vec<Gpu>, source: &'static str) -> Memory {
        Memory {
            total_mb: gpus.iter().map(|g| g.total_mb).sum(),
            used_mb: gpus.iter().map(|g| g.used_mb).sum(),
            free_mb: None,
            source,
            gpus,
        }
    }
}

/// Nur die eingestellten Karten (`[memory] gpus`); fehlt eine davon, ist das ein Fehler, damit
/// eine vertauschte Nummer nicht still einen falschen Speicher meldet
fn select(found: Vec<Gpu>, wanted: Option<&[u32]>) -> Result<Vec<Gpu>> {
    let Some(wanted) = wanted else {
        return Ok(found);
    };
    let missing: Vec<u32> = wanted
        .iter()
        .copied()
        .filter(|i| !found.iter().any(|g| g.index == *i))
        .collect();
    if !missing.is_empty() {
        let present: Vec<String> = found.iter().map(|g| g.index.to_string()).collect();
        bail!(crate::l!(
            "Karten {missing:?} nicht gefunden; vorhanden: {}",
            "cards {missing:?} not found; present: {}",
            if present.is_empty() {
                crate::l!("keine", "none")
            } else {
                present.join(", ")
            }
        ));
    }
    Ok(found
        .into_iter()
        .filter(|g| wanted.contains(&g.index))
        .collect())
}

/// Woher der Speicher kommt
#[derive(Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Der Reihe nach: nvidia-smi, AMD-Grafikkarten mit eigenem Speicher, macOS, /proc/meminfo
    #[default]
    Auto,
    /// nvidia-smi; alle GPUs zusammen
    Nvidia,
    /// sysfs des amdgpu-Treibers; alle Karten zusammen, auch APUs mit kleinem eigenen Bereich
    Amd,
    /// Unified Memory eines Macs: die Grenze für die GPU und der belegte Systemspeicher
    Macos,
    /// Systemspeicher aus /proc/meminfo, etwa für Unified Memory (DGX Spark, AMD-APUs) oder CPU
    Meminfo,
}

/// Wo Linux die Grafikkarten führt
const DRM: &str = "/sys/class/drm";

/// Kleinere AMD-Karten übergeht die automatische Suche: Das sind meist APUs, deren eigener
/// Bereich nur ein kleiner Teil des gemeinsamen Speichers ist. Mit `source = "amd"` zählen sie.
const MIN_DISCRETE_MB: u64 = 4096;

const MIB: u64 = 1024 * 1024;

/// `gpus`: nur diese Karten (Nummern wie bei nvidia-smi bzw. die Reihenfolge der AMD-Karten);
/// ohne Angabe alle. Gilt nur für NVIDIA und AMD.
pub async fn read(source: Source, gpus: Option<&[u32]>) -> Result<Memory> {
    let unified = || {
        if gpus.is_some() {
            bail!(crate::l!(
                "[memory] gpus gilt nur für NVIDIA- und AMD-Karten, nicht für {source:?}",
                "[memory] gpus applies only to NVIDIA and AMD cards, not to {source:?}"
            ));
        }
        Ok(())
    };
    match source {
        Source::Nvidia => nvidia_smi(gpus).await,
        Source::Amd => amdgpu(Path::new(DRM), 0, gpus),
        Source::Macos => {
            unified()?;
            macos().await
        }
        Source::Meminfo => {
            unified()?;
            meminfo().await
        }
        Source::Auto => auto(gpus).await,
    }
}

/// Dedizierte NVIDIA-GPUs melden ihren Speicher über nvidia-smi. Bei Unified Memory (DGX Spark)
/// liefert nvidia-smi dort nur "[N/A]"; dann geht es weiter. Danach AMD-Karten mit eigenem
/// Speicher, auf einem Mac dessen Unified Memory, sonst der Systemspeicher. Sind Karten
/// ausgewählt, kommen nur NVIDIA und AMD in Frage.
async fn auto(gpus: Option<&[u32]>) -> Result<Memory> {
    let nvidia = match nvidia_smi(gpus).await {
        Ok(m) => return Ok(m),
        Err(e) => e,
    };
    tracing::debug!(
        "{}",
        crate::l!(
            "nvidia-smi nicht nutzbar: {nvidia:#}",
            "nvidia-smi not usable: {nvidia:#}"
        )
    );
    let amd = match amdgpu(Path::new(DRM), MIN_DISCRETE_MB, gpus) {
        Ok(m) => return Ok(m),
        Err(e) => e,
    };
    tracing::debug!(
        "{}",
        crate::l!(
            "amdgpu nicht nutzbar: {amd:#}",
            "amdgpu not usable: {amd:#}"
        )
    );
    if gpus.is_some() {
        // Die Gründe nennen: meist fehlt eine der ausgewählten Karten
        bail!(crate::l!(
            "[memory] gpus ist gesetzt, aber keine Quelle passt; nvidia-smi: {nvidia:#}; amdgpu: {amd:#}",
            "[memory] gpus is set, but no source fits; nvidia-smi: {nvidia:#}; amdgpu: {amd:#}"
        ));
    }
    if cfg!(target_os = "macos") {
        return macos().await;
    }
    meminfo().await
}

async fn nvidia_smi(gpus: Option<&[u32]>) -> Result<Memory> {
    let out = tokio::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,memory.total,memory.used",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .await
        .with_context(|| crate::l!("nvidia-smi starten", "starting nvidia-smi"))?;
    if !out.status.success() {
        bail!("nvidia-smi: {}", String::from_utf8_lossy(&out.stderr));
    }
    let found = parse_nvidia_smi(&String::from_utf8_lossy(&out.stdout))?;
    Ok(Memory::of_gpus(select(found, gpus)?, "nvidia-smi"))
}

/// Eine Zeile je GPU: Nummer, Name, gesamt, belegt
fn parse_nvidia_smi(text: &str) -> Result<Vec<Gpu>> {
    let mut gpus = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let parts: Vec<&str> = line.split(',').map(str::trim).collect();
        // Der Name steht in der Mitte und könnte selbst Kommas enthalten
        let parsed = match parts.as_slice() {
            [index, name @ .., total, used] if !name.is_empty() => {
                match (index.parse(), total.parse(), used.parse()) {
                    (Ok(index), Ok(total_mb), Ok(used_mb)) => Some(Gpu {
                        index,
                        name: name.join(","),
                        total_mb,
                        used_mb,
                    }),
                    _ => None,
                }
            }
            _ => None,
        };
        match parsed {
            Some(g) => gpus.push(g),
            None => bail!(crate::l!(
                "nvidia-smi meldet keinen Speicher: {line}",
                "nvidia-smi reports no memory: {line}"
            )),
        }
    }
    if gpus.is_empty() {
        bail!(crate::l!("keine GPU gefunden", "no GPU found"));
    }
    Ok(gpus)
}

/// AMD-Karten über den amdgpu-Treiber: je Karte `device/mem_info_vram_total` und
/// `mem_info_vram_used` in Bytes, der Name aus `device/product_name`. Die Nummer ist die
/// Reihenfolge der Karten (card0, card1 …), wie ROCm sie meist zählt. Ohne ausgewählte Karten
/// zählen solche mit weniger als `min_total_mb` nicht.
fn amdgpu(drm: &Path, min_total_mb: u64, gpus: Option<&[u32]>) -> Result<Memory> {
    let read_text = |path: &Path| {
        std::fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_string())
    };
    let read = |path: &Path| read_text(path).and_then(|s| s.parse::<u64>().ok());
    let mut cards: Vec<(u32, std::path::PathBuf)> = std::fs::read_dir(drm)
        .with_context(|| crate::l!("{} lesen", "reading {}", drm.display()))?
        .flatten()
        .filter_map(|e| {
            // card0, card1 …, nicht die Anschlüsse wie card0-DP-1
            let n = e
                .file_name()
                .to_str()?
                .strip_prefix("card")?
                .parse::<u32>()
                .ok()?;
            Some((n, e.path().join("device")))
        })
        .collect();
    cards.sort();
    let mut found = Vec::new();
    for (card, device) in cards {
        let (Some(total), Some(used)) = (
            read(&device.join("mem_info_vram_total")),
            read(&device.join("mem_info_vram_used")),
        ) else {
            continue;
        };
        let name = read_text(&device.join("product_name"))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("AMD GPU (card{card})"));
        found.push(Gpu {
            index: found.len() as u32,
            name,
            total_mb: total / MIB,
            used_mb: used / MIB,
        });
    }
    let chosen = match gpus {
        Some(_) => select(found, gpus)?,
        None => found
            .into_iter()
            .filter(|g| {
                let keep = g.total_mb >= min_total_mb;
                if !keep {
                    tracing::debug!(
                        "{}",
                        crate::l!(
                            "{}: nur {} MB eigener Speicher, wohl eine APU",
                            "{}: only {} MB of its own memory, probably an APU",
                            g.name,
                            g.total_mb
                        )
                    );
                }
                keep
            })
            .collect(),
    };
    if chosen.is_empty() {
        bail!(crate::l!(
            "keine AMD-Grafikkarte mit eigenem Speicher (amdgpu)",
            "no AMD graphics card with its own memory (amdgpu)"
        ));
    }
    Ok(Memory::of_gpus(chosen, "amdgpu"))
}

async fn command(program: &str, args: &[&str]) -> Result<String> {
    let out = tokio::process::Command::new(program)
        .args(args)
        .output()
        .await
        .with_context(|| crate::l!("{program} starten", "starting {program}"))?;
    if !out.status.success() {
        bail!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Mac mit Unified Memory: Gesamt ist, was die GPU belegen darf (`iogpu.wired_limit_mb`, sonst
/// die Vorgabe von macOS). Frei ist das Kleinere aus dem, was davon nach dem fest gebundenen
/// Speicher bleibt (geladene Modelle sind fest gebunden, dazu der Kern), und dem verfügbaren
/// Systemspeicher, den sich Modelle mit den Programmen teilen.
async fn macos() -> Result<Memory> {
    let memsize = command("sysctl", &["-n", "hw.memsize"])
        .await?
        .trim()
        .parse::<u64>()
        .with_context(|| crate::l!("hw.memsize ist keine Zahl", "hw.memsize is not a number"))?;
    // Fehlt der Schlüssel (ältere Versionen, Intel-Macs), gilt die Vorgabe
    let limit = command("sysctl", &["-n", "iogpu.wired_limit_mb"])
        .await
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok());
    let vm_stat = command("vm_stat", &[]).await?;
    parse_macos(memsize, limit, &vm_stat)
}

/// `memsize` in Bytes; `wired_limit_mb` 0 oder fehlend heißt: Vorgabe von macOS, also etwa
/// zwei Drittel des Speichers, ab 36 GB drei Viertel
fn parse_macos(memsize: u64, wired_limit_mb: Option<u64>, vm_stat: &str) -> Result<Memory> {
    let page = vm_stat
        .split("page size of ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse::<u64>().ok())
        .with_context(|| {
            crate::l!(
                "vm_stat nennt keine Seitengröße",
                "vm_stat gives no page size"
            )
        })?;
    let pages = |name: &str| -> Result<u64> {
        vm_stat
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|rest| rest.trim().trim_end_matches('.').parse::<u64>().ok())
            .with_context(|| crate::l!("vm_stat: {name} fehlt", "vm_stat: {name} missing"))
    };
    // Verfügbar wie MemAvailable unter Linux: freie, inaktive und spekulativ gelesene Seiten
    let available_mb =
        (pages("Pages free:")? + pages("Pages inactive:")? + pages("Pages speculative:")?) * page
            / MIB;
    let wired_mb = pages("Pages wired down:")? * page / MIB;
    let memsize_mb = memsize / MIB;
    let gpu_mb = match wired_limit_mb.filter(|l| *l > 0) {
        Some(limit) => limit,
        None if memsize_mb > 36 * 1024 => memsize_mb * 3 / 4,
        None => memsize_mb * 2 / 3,
    }
    .min(memsize_mb);
    let free_mb = gpu_mb.saturating_sub(wired_mb).min(available_mb);
    // Belegt ist der fest gebundene Speicher: Dort legt Metal die Modelle ab, und andere
    // Programme verändern ihn kaum. Der verfügbare Systemspeicher schwankt mit jedem Programm,
    // das startet oder endet; als Belegt verfälschte er die Messung der Modelle beim Laden.
    Ok(Memory {
        total_mb: gpu_mb,
        used_mb: wired_mb.min(gpu_mb),
        free_mb: Some(free_mb),
        source: "macos",
        gpus: Vec::new(),
    })
}

async fn meminfo() -> Result<Memory> {
    let text = tokio::fs::read_to_string("/proc/meminfo")
        .await
        .with_context(|| crate::l!("/proc/meminfo lesen", "reading /proc/meminfo"))?;
    parse_meminfo(&text)
}

fn parse_meminfo(text: &str) -> Result<Memory> {
    let field = |name: &str| -> Option<u64> {
        text.lines()
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
    };
    let total =
        field("MemTotal:").with_context(|| crate::l!("MemTotal fehlt", "MemTotal missing"))?;
    let available = field("MemAvailable:")
        .with_context(|| crate::l!("MemAvailable fehlt", "MemAvailable missing"))?;
    Ok(Memory {
        total_mb: total / 1024,
        used_mb: total.saturating_sub(available) / 1024,
        free_mb: None,
        source: "meminfo",
        gpus: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NVIDIA: &str =
        "0, NVIDIA GeForce RTX 3090, 24576, 1024\n1, NVIDIA GeForce RTX 3090, 24576, 20480\n";

    #[test]
    fn nvidia_smi_reports_each_gpu_and_the_sum() {
        let gpus = parse_nvidia_smi(NVIDIA).unwrap();
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[1].index, 1);
        assert_eq!(gpus[1].name, "NVIDIA GeForce RTX 3090");
        let m = Memory::of_gpus(gpus, "nvidia-smi");
        assert_eq!(
            (m.total_mb, m.used_mb, m.source),
            (49152, 21504, "nvidia-smi")
        );
        // Ein Komma im Namen stört nicht
        let odd = parse_nvidia_smi("3, Tesla, Rev B, 16384, 0\n").unwrap();
        assert_eq!((odd[0].index, odd[0].name.as_str()), (3, "Tesla,Rev B"));
    }

    #[test]
    fn nvidia_smi_without_numbers_falls_back() {
        // DGX Spark mit Unified Memory
        assert!(parse_nvidia_smi("0, NVIDIA GB10, [N/A], [N/A]\n").is_err());
        assert!(parse_nvidia_smi("").is_err());
    }

    #[test]
    fn selected_gpus_only_and_all_must_exist() {
        let gpus = parse_nvidia_smi(NVIDIA).unwrap();
        let one = select(gpus.clone(), Some(&[1])).unwrap();
        assert_eq!(one.iter().map(|g| g.index).collect::<Vec<_>>(), [1]);
        assert_eq!(select(gpus.clone(), None).unwrap().len(), 2);
        let err = format!("{:#}", select(gpus, Some(&[1, 2])).unwrap_err());
        assert!(err.contains("[2]") && err.contains("0, 1"), "{err}");
    }

    #[test]
    fn meminfo_counts_available_as_free() {
        let text = "MemTotal:       131072000 kB\nMemFree:         1000000 kB\n\
                    MemAvailable:   100000000 kB\nBuffers:          12345 kB\n";
        let m = parse_meminfo(text).unwrap();
        assert_eq!(
            (m.total_mb, m.used_mb, m.source),
            (128000, 30343, "meminfo")
        );
    }

    #[test]
    fn meminfo_needs_both_fields() {
        assert!(parse_meminfo("MemTotal: 1024 kB\n").is_err());
        assert!(parse_meminfo("MemAvailable: 1024 kB\n").is_err());
    }

    /// Ein nachgebautes /sys/class/drm
    fn drm(cards: &[(&str, Option<(u64, u64)>)]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("omega-drm-{}", rand_suffix()));
        for (name, vram) in cards {
            let device = root.join(name).join("device");
            std::fs::create_dir_all(&device).unwrap();
            if *name == "card1" {
                std::fs::write(device.join("product_name"), "Radeon RX 7900 XTX\n").unwrap();
            }
            if let Some((total, used)) = vram {
                std::fs::write(
                    device.join("mem_info_vram_total"),
                    format!("{}\n", total * MIB),
                )
                .unwrap();
                std::fs::write(
                    device.join("mem_info_vram_used"),
                    format!("{}\n", used * MIB),
                )
                .unwrap();
            }
        }
        root
    }

    /// Eindeutig je Aufruf: Die Uhr allein reicht nicht, auf macOS ist sie nur auf Mikrosekunden
    /// genau, und parallel laufende Tests bekämen sonst dasselbe Verzeichnis
    fn rand_suffix() -> String {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        format!(
            "{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    #[test]
    fn amdgpu_sums_cards_and_skips_connectors_and_other_drivers() {
        let root = drm(&[
            ("card0", Some((24576, 1024))),
            ("card0-DP-1", Some((99999, 99999))),
            ("card1", Some((16384, 4096))),
            ("card2", None), // anderer Treiber, etwa die Intel-iGPU
            ("renderD128", Some((99999, 99999))),
        ]);
        let m = amdgpu(&root, MIN_DISCRETE_MB, None).unwrap();
        assert_eq!((m.total_mb, m.used_mb, m.source), (40960, 5120, "amdgpu"));
        let names: Vec<(u32, &str)> = m.gpus.iter().map(|g| (g.index, g.name.as_str())).collect();
        assert_eq!(names, [(0, "AMD GPU (card0)"), (1, "Radeon RX 7900 XTX")]);
        // Ausgewählt nur die zweite
        let m = amdgpu(&root, MIN_DISCRETE_MB, Some(&[1])).unwrap();
        assert_eq!((m.total_mb, m.used_mb), (16384, 4096));
        assert!(amdgpu(&root, MIN_DISCRETE_MB, Some(&[2])).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn amdgpu_orders_cards_by_number() {
        let root = drm(&[("card10", Some((8192, 0))), ("card2", Some((16384, 0)))]);
        let m = amdgpu(&root, 0, None).unwrap();
        let order: Vec<u64> = m.gpus.iter().map(|g| g.total_mb).collect();
        assert_eq!(order, [16384, 8192]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn amdgpu_leaves_apus_to_meminfo_unless_asked() {
        // APU mit 512 MB eigenem Bereich: automatisch nicht, mit source = "amd" schon
        let root = drm(&[("card0", Some((512, 100)))]);
        assert!(amdgpu(&root, MIN_DISCRETE_MB, None).is_err());
        let m = amdgpu(&root, 0, None).unwrap();
        assert_eq!((m.total_mb, m.used_mb), (512, 100));
        // Ausdrücklich ausgewählt zählt sie auch bei der Suche
        assert!(amdgpu(&root, MIN_DISCRETE_MB, Some(&[0])).is_ok());
        let _ = std::fs::remove_dir_all(root);
        let none = drm(&[("card0", None)]);
        assert!(amdgpu(&none, 0, None).is_err());
        let _ = std::fs::remove_dir_all(none);
    }

    const VM_STAT: &str = "Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                                    88197.
Pages active:                                 456987.
Pages inactive:                               441034.
Pages speculative:                             16970.
Pages throttled:                                   0.
Pages wired down:                             180795.
Pages purgeable:                                2474.
";

    #[test]
    fn macos_uses_the_gpu_limit_and_wired_memory() {
        let gib = 1024 * MIB;
        let available_mb = (88197 + 441034 + 16970) * 16384 / MIB; // 8534
        let wired_mb = 180795 * 16384 / MIB; // 2824
        // 24 GB ohne eigene Grenze: zwei Drittel für die GPU; frei ist, was das System noch hat,
        // weil das weniger ist als die Grenze nach dem fest gebundenen Speicher
        // Belegt ist der fest gebundene Speicher (dort liegen die Modelle), frei auch durch den
        // übrigen Systemspeicher begrenzt
        let m = parse_macos(24 * gib, Some(0), VM_STAT).unwrap();
        assert_eq!(
            (m.total_mb, m.used_mb, m.free_mb, m.source),
            (16384, wired_mb, Some(available_mb), "macos")
        );
        // Bei kleiner Grenze bestimmt sie, was frei ist
        let m = parse_macos(24 * gib, Some(8192), VM_STAT).unwrap();
        assert_eq!(
            (m.total_mb, m.used_mb, m.free_mb),
            (8192, wired_mb, Some(8192 - wired_mb))
        );
        // 64 GB: drei Viertel; mit iogpu.wired_limit_mb die eingestellte Grenze
        assert_eq!(
            parse_macos(64 * gib, None, VM_STAT).unwrap().total_mb,
            49152
        );
        assert_eq!(
            parse_macos(64 * gib, Some(57344), VM_STAT)
                .unwrap()
                .total_mb,
            57344
        );
        // Mehr als der Speicher geht nicht
        assert_eq!(
            parse_macos(24 * gib, Some(999_999), VM_STAT)
                .unwrap()
                .total_mb,
            24576
        );
        assert!(parse_macos(24 * gib, None, "Pages free: 1.\n").is_err());
    }

    #[tokio::test]
    async fn gpu_selection_does_not_fit_unified_memory() {
        for source in [Source::Macos, Source::Meminfo] {
            let err = format!("{:#}", read(source, Some(&[0])).await.unwrap_err());
            assert!(
                err.contains("nur für NVIDIA- und AMD") || err.contains("only to NVIDIA and AMD"),
                "{err}"
            );
        }
    }

    #[test]
    fn source_names_in_the_configuration() {
        #[derive(Deserialize)]
        struct C {
            source: Source,
        }
        for (text, source) in [
            ("auto", Source::Auto),
            ("nvidia", Source::Nvidia),
            ("amd", Source::Amd),
            ("macos", Source::Macos),
            ("meminfo", Source::Meminfo),
        ] {
            let c: C = toml::from_str(&format!("source = \"{text}\"")).unwrap();
            assert_eq!(c.source, source);
        }
        assert!(toml::from_str::<C>("source = \"intel\"").is_err());
    }

    #[test]
    fn nvidia_smi_line_with_too_few_fields_is_an_error() {
        let err = format!("{:#}", parse_nvidia_smi("0, 24576\n").unwrap_err());
        assert!(err.contains("0, 24576"), "{err}");
        // Auch wenn andere Zeilen stimmen: lieber gar nichts als eine falsche Summe
        assert!(parse_nvidia_smi("0, RTX, 24576, 0\n1\n").is_err());
    }

    #[test]
    fn selection_without_any_card_says_so() {
        let err = format!("{:#}", select(Vec::new(), Some(&[0])).unwrap_err());
        assert!(err.contains("[0]"), "{err}");
        assert!(err.contains("keine") || err.contains("none"), "{err}");
    }

    #[test]
    fn apu_skipped_by_the_search_is_logged() {
        let logs = crate::test_log::capture();
        let root = drm(&[("card1", Some((512, 100)))]);
        assert!(amdgpu(&root, MIN_DISCRETE_MB, None).is_err());
        let _ = std::fs::remove_dir_all(root);
        let text = logs.text();
        assert!(
            text.contains("Radeon RX 7900 XTX: nur 512 MB")
                || text.contains("Radeon RX 7900 XTX: only 512 MB"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn command_returns_stdout_or_stderr_as_error() {
        assert_eq!(
            command("sh", &["-c", "echo 42"]).await.unwrap().trim(),
            "42"
        );
        let err = format!(
            "{:#}",
            command("sh", &["-c", "echo kaputt >&2; exit 1"])
                .await
                .unwrap_err()
        );
        assert_eq!(err, "sh: kaputt");
        let err = format!("{:#}", command("/gibt/es/nicht", &[]).await.unwrap_err());
        assert!(err.contains("/gibt/es/nicht"), "{err}");
    }

    #[tokio::test]
    async fn amd_source_reads_the_drm_directory() {
        match read(Source::Amd, None).await {
            Ok(m) => assert_eq!(m.source, "amdgpu"),
            // Ohne amdgpu-Treiber (etwa auf dem Mac) nennt der Fehler, was fehlt
            Err(e) => {
                let err = format!("{e:#}");
                assert!(err.contains(DRM) || err.contains("amdgpu"), "{err}");
            }
        }
    }

    /// Die echte Quelle des Rechners, auf dem der Test läuft
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_reads_this_mac() {
        let m = read(Source::Macos, None).await.unwrap();
        assert_eq!(m.source, "macos");
        assert!(m.total_mb > 0 && m.used_mb <= m.total_mb, "{m:?}");
        assert!(m.free_mb.is_some_and(|f| f <= m.total_mb), "{m:?}");
        assert!(m.gpus.is_empty());
    }

    #[tokio::test]
    async fn meminfo_reads_proc_meminfo() {
        let m = read(Source::Meminfo, None).await;
        if cfg!(target_os = "linux") {
            let m = m.unwrap();
            assert_eq!(m.source, "meminfo");
            assert!(m.total_mb > 0 && m.used_mb <= m.total_mb, "{m:?}");
        } else {
            let err = format!("{:#}", m.unwrap_err());
            assert!(err.contains("/proc/meminfo"), "{err}");
        }
    }
}
