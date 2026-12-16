//! Entscheidet, welche Modelle auf welchem Rechner im Speicher liegen.
//!
//! Die Engines wissen nichts voneinander. Jede Anfrage holt sich deshalb vor dem Durchreichen
//! über [`Scheduler::acquire`] einen [`Guard`] für ihr Modell. Ist das Modell nicht geladen,
//! wartet die Anfrage, bis der Scheduler Platz geschaffen und es geladen hat.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fmt,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use anyhow::Result;
use futures_util::future::{join, join_all};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::{
    config::{NodeConfig, SchedulerConfig},
    db::{Caller, Db},
    engines::{self, Available, Engine, Phase, normalize_model},
    schedule::{Entry, Kind},
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModelKey {
    pub node: usize,
    pub engine: Engine,
    /// Normalisierter Modellname, siehe [`normalize_model`]
    pub model: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    Loading,
    Loaded,
    Unloading,
}

/// Warum ein Rechner nicht im Pool ist
#[derive(Clone, Debug)]
struct OutOfPool {
    reason: String,
    /// Von Hand herausgenommen (sonst Wartung laut Zeitplan)
    manual: bool,
    since: Option<i64>,
    by: Option<String>,
    /// Ende der Wartung laut Zeitplan
    until: Option<i64>,
}

/// Ein angebotenes Modell: Engine, Name und je Rechner der erwartete Speicher in MB
pub type CatalogEntry = (Engine, String, Vec<(String, u64)>);

struct Slot {
    state: SlotState,
    mb: u64,
    /// Größe, die Ollama selbst zuletzt gemeldet hat. Ändert sie sich, hat Ollama das Modell
    /// mit anderen Einstellungen (z. B. num_ctx) neu geladen.
    reported_mb: Option<u64>,
    in_flight: u32,
    loaded_at: Instant,
    last_used: Instant,
    /// Vom Abgleich übernommen, während die Engine das Modell noch startete oder schon
    /// beendete; der Abgleich führt den Zustand nach, bis das Modell bereit oder weg ist
    adopted: bool,
}

/// Belegter Speicher laut Agent
#[derive(Clone)]
struct Memory {
    /// Frei laut Agent (siehe [`engines::AgentMemory::free_mb`])
    free_mb: u64,
    /// Gesamt laut Agent; daran zeigt sich ein Modell, das nie passt
    total_mb: u64,
    /// Die Karten einzeln, für die Anzeige; leer bei Unified Memory und älteren Agenten
    gpus: Vec<engines::GpuMemory>,
    at: Instant,
}

/// Ältere Angaben des Agenten gelten nicht mehr für die Planung.
const MEMORY_MAX_AGE: Duration = Duration::from_secs(30);
/// Ein unbekanntes Modell löst höchstens so oft einen Abgleich aus
const LOCATE_RECONCILE_PAUSE: Duration = Duration::from_secs(10);
/// So oft in Folge darf die Liste der geladenen Modelle scheitern, bevor der Abgleich die
/// Modelle der Engine für entladen hält; ein einzelner Fehler ist eher eine langsame Antwort
const LIST_FAILURES_BEFORE_CLEAR: u32 = 3;
/// Abstand der Nachfragen beim Agenten, solange vor dem Laden zu wenig Speicher frei ist; in
/// den Tests kurz
const FREE_MEMORY_RETRY: Duration = Duration::from_millis(if cfg!(test) { 25 } else { 500 });

#[derive(Default)]
struct Inner {
    slots: HashMap<ModelKey, Slot>,
    /// Anzahl wartender Anfragen je Modell
    waiting: HashMap<ModelKey, u32>,
    /// Angebotene Modelle je Rechner und Engine
    catalog: HashMap<(usize, Engine), HashMap<String, Available>>,
    /// Zurzeit gepinnte Modelle; sie werden nie verdrängt
    pinned: HashSet<ModelKey>,
    /// Frühester nächster Ladeversuch für ein gepinntes Modell
    pin_retry: HashMap<ModelKey, Instant>,
    /// Gepinnte Modelle mit einem laufenden Ladeversuch
    pin_loading: HashSet<ModelKey>,
    /// Änderungen an den Slots je Rechner und Engine. Der Abgleich verwirft eine Liste der
    /// Engine, wenn sich in der Zwischenzeit etwas geändert hat: sonst legte er ein gerade
    /// entladenes Modell wieder an oder entfernte ein gerade geladenes.
    changes: HashMap<(usize, Engine), u64>,
    /// Gescheiterte Abfragen der geladenen Modelle in Folge, je Rechner und Engine
    list_failures: HashMap<(usize, Engine), u32>,
    /// Speicher für Modelle je Rechner; None, solange der Agent nicht geantwortet hat
    budget_mb: Vec<Option<u64>>,
    /// Zuletzt vom Agenten gemeldeter Speicher je Rechner
    memory: HashMap<usize, Memory>,
    /// Engines, die beim letzten Abgleich nicht erreichbar waren
    unreachable: HashSet<(usize, Engine)>,
    /// Einstellungen der Engines, die nicht zum Proxy passen, je Rechner und Engine
    issues: HashMap<(usize, Engine), Vec<String>>,
    /// Probleme, die der Proxy korrigiert hat; sie bleiben bis zum Neustart sichtbar, weil die
    /// Ursache in der Einstellung der Engine liegt
    corrected: HashMap<(usize, Engine), Vec<String>>,
    /// Was die Engines von sich aus getan haben (Rechner, Zeitpunkt, Meldung); die neuesten zuletzt
    events: VecDeque<(usize, i64, String)>,
    /// Zeitplan, zuletzt aus der Datenbank gelesen
    schedule: Vec<Entry>,
    /// Rechner außerhalb des Pools: keine neuen Anfragen, nichts wird geladen
    out_of_pool: HashMap<usize, OutOfPool>,
    /// Pins auf Rechnern außerhalb des Pools; sie ruhen
    suspended: HashSet<ModelKey>,
    /// Gemessener Speicher je Rechner (Name), Engine und Modell, wie in der Datenbank. Liegt
    /// hier, damit die Planung unter der Sperre nicht auf die Datenbank wartet.
    measured: HashMap<(String, Engine, String), u64>,
}

impl Inner {
    /// Vermerkt eine Änderung an den Slots der Engine, siehe `changes`
    fn touch(&mut self, key: &ModelKey) {
        *self.changes.entry((key.node, key.engine)).or_default() += 1;
    }

    fn changes(&self, node: usize, engine: Engine) -> u64 {
        self.changes.get(&(node, engine)).copied().unwrap_or(0)
    }

    /// Vermerkt, was eine Engine von sich aus getan hat; behalten werden die letzten 100
    fn push_event(&mut self, node: usize, message: String) {
        self.events.push_back((node, crate::db::now(), message));
        while self.events.len() > 100 {
            self.events.pop_front();
        }
    }
}

pub struct Scheduler {
    inner: Mutex<Inner>,
    notify: Notify,
    pub http: reqwest::Client,
    /// Laden und Entladen mit Gesamt-Timeout: ein hängender Aufruf darf die Lade-Sperre des
    /// Rechners nicht auf Dauer halten. Der Streaming-Client `http` darf kein Gesamt-Timeout haben.
    load_http: reqwest::Client,
    pub nodes: Vec<NodeConfig>,
    cfg: SchedulerConfig,
    db: Arc<Db>,
    /// Je Rechner wird höchstens ein Modell gleichzeitig geladen, damit die Messung stimmt.
    load_locks: Vec<tokio::sync::Mutex<()>>,
    /// Wann der Agent eines Rechners zuletzt nach dem Speicher gefragt wurde. Mehrere wartende
    /// Anfragen befragen denselben Rechner sonst jede Sekunde einzeln.
    memory_queried: Mutex<HashMap<usize, Instant>>,
    /// Wann `locate` zuletzt einen Abgleich angestoßen hat. Gehalten, solange er läuft:
    /// gleichzeitige Anfragen an ein neues Modell warten auf dessen Ergebnis.
    locate_reconciled: tokio::sync::Mutex<Option<Instant>>,
    /// Gehalten, solange ein Abgleich läuft. Zwei gleichzeitige Abgleiche merkten sich denselben
    /// Stand von `changes`; der mit der älteren Liste nähme zurück, was der andere eingetragen hat.
    reconciling: tokio::sync::Mutex<()>,
}

#[derive(Debug)]
pub enum SchedError {
    UnknownModel(String),
    Timeout(String),
    /// Frist abgelaufen, weil den Karten einer vLLM-Instanz Speicher fehlt: Modell und je Karte
    /// die fehlenden MB
    CardsFull(String, BTreeMap<u32, u64>),
    LoadFailed(String),
    /// Nur Rechner außerhalb des Pools bieten das Modell an
    OutOfPool(String),
}

impl fmt::Display for SchedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SchedError::UnknownModel(m) => {
                f.write_str(&crate::tr!("deny.unknown_model", model = m))
            }
            SchedError::Timeout(m) => f.write_str(&crate::tr!("deny.load_timeout", model = m)),
            SchedError::CardsFull(m, missing) => {
                let cards = missing
                    .iter()
                    .map(|(card, mb)| crate::tr!("deny.card_missing", card = card, mb = mb))
                    .collect::<Vec<_>>()
                    .join(", ");
                f.write_str(&crate::tr!("deny.cards_full", model = m, cards = cards))
            }
            SchedError::LoadFailed(e) => f.write_str(&crate::tr!("deny.load_failed", error = e)),
            SchedError::OutOfPool(m) => write!(f, "{m}"),
        }
    }
}

enum Action {
    Load,
    Unload(Vec<ModelKey>),
    Wait,
}

impl Scheduler {
    /// Fragt noch keinen Rechner; das erledigt [`Scheduler::reconcile`]. So startet der Proxy
    /// auch, wenn ein Rechner nicht erreichbar ist.
    pub fn new(nodes: Vec<NodeConfig>, cfg: SchedulerConfig, db: Arc<Db>) -> Result<Arc<Self>> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            // Nur die konfigurierten Rechner: kein Proxy aus der Umgebung, keine Weiterleitung woandershin
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let load_http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(cfg.load_timeout_secs.max(1)))
            .build()?;
        let budget_mb = nodes
            .iter()
            .map(|node| {
                let budget = node.memory_total_mb?.saturating_sub(node.memory_reserve_mb);
                tracing::info!(
                    "{}",
                    crate::l!(
                        "{}: {budget} MB für Modelle verfügbar",
                        "{}: {budget} MB available for models",
                        node.name
                    )
                );
                Some(budget)
            })
            .collect();
        let measured = db
            .model_memories()?
            .into_iter()
            .filter_map(|(node, engine, model, mb)| {
                Some(((node, Engine::parse(&engine)?, model), mb))
            })
            .collect();
        Ok(Arc::new(Self {
            inner: Mutex::new(Inner {
                budget_mb,
                measured,
                ..Default::default()
            }),
            notify: Notify::new(),
            http,
            load_http,
            load_locks: nodes.iter().map(|_| tokio::sync::Mutex::new(())).collect(),
            memory_queried: Mutex::new(HashMap::new()),
            locate_reconciled: tokio::sync::Mutex::new(None),
            reconciling: tokio::sync::Mutex::new(()),
            nodes,
            cfg,
            db,
        }))
    }

    /// Fragt den Agenten nach dem Speicher des Rechners, solange er noch unbekannt ist.
    async fn refresh_budget(&self, node: usize) {
        let config = &self.nodes[node];
        let Some(agent) = &config.agent else { return };
        if self.lock().budget_mb[node].is_some() {
            return;
        }
        match engines::agent_memory(&self.http, agent).await {
            Ok((total, _)) => {
                let budget = total.saturating_sub(config.memory_reserve_mb);
                tracing::info!(
                    "{}",
                    crate::l!(
                        "{}: {budget} MB für Modelle verfügbar",
                        "{}: {budget} MB available for models",
                        config.name
                    )
                );
                self.lock().budget_mb[node] = Some(budget);
            }
            Err(e) => tracing::warn!(
                "{}",
                crate::l!(
                    "{}: Agent nicht erreichbar, Speicher unbekannt: {e:#}",
                    "{}: agent not reachable, memory unknown: {e:#}",
                    config.name
                )
            ),
        }
    }

    /// Fragt den Agenten, wie viel Speicher tatsächlich belegt ist. Die Buchhaltung des Proxys
    /// kennt nur die Modelle und unterschätzt sie, wenn eine Engine mehr belegt, als sie meldet.
    async fn refresh_memory(&self, node: usize) {
        let Some(agent) = &self.nodes[node].agent else {
            return;
        };
        // Drossel: Dutzende wartende Anfragen dürfen den Agenten nicht mit Dutzenden Abfragen
        // pro Sekunde bombardieren; der Wert ist ohnehin nur Sekunden genau interessant
        {
            let mut last = self
                .memory_queried
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if last
                .get(&node)
                .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
            {
                return;
            }
            last.insert(node, Instant::now());
        }
        match engines::agent_memory_detail(&self.http, agent).await {
            Ok(m) => {
                self.lock().memory.insert(
                    node,
                    Memory {
                        free_mb: m.free_mb(),
                        total_mb: m.total_mb,
                        gpus: m.gpus,
                        at: Instant::now(),
                    },
                );
            }
            Err(e) => tracing::debug!(
                "{}",
                crate::l!(
                    "{}: Speicher beim Agenten nicht abrufbar: {e:#}",
                    "{}: memory not available from the agent: {e:#}",
                    self.nodes[node].name
                )
            ),
        }
    }

    /// Frei laut Agent abzüglich dessen, was gerade lädt und deshalb noch nicht belegt ist
    fn real_free_mb(inner: &Inner, node: usize) -> Option<u64> {
        let m = inner
            .memory
            .get(&node)
            .filter(|m| m.at.elapsed() < MEMORY_MAX_AGE)?;
        let loading: u64 = inner
            .slots
            .iter()
            .filter(|(k, s)| k.node == node && s.state == SlotState::Loading)
            .map(|(_, s)| s.mb)
            .sum();
        Some(m.free_mb.saturating_sub(loading))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn engine_url(&self, node: usize, engine: Engine) -> Option<&str> {
        engines::base_url(&self.nodes[node], engine)
    }

    /// Adresse, an die Anfragen für das Modell gehen. vLLM hat eine Instanz je Modell.
    pub fn model_url(&self, key: &ModelKey) -> Option<String> {
        match key.engine {
            Engine::Vllm => self
                .lock()
                .catalog
                .get(&(key.node, key.engine))?
                .get(&key.model)?
                .url
                .clone(),
            _ => self.engine_url(key.node, key.engine).map(str::to_string),
        }
    }

    /// Alle angebotenen Modelle mit den Rechnern, die sie anbieten, und dem erwarteten
    /// Speicherbedarf auf jedem davon (Vorgabe, Messung oder Schätzung, siehe `estimate_mb`)
    pub fn catalog_entries(&self) -> Vec<CatalogEntry> {
        let inner = self.lock();
        let mut entries: Vec<CatalogEntry> = Vec::new();
        for ((node, engine), models) in &inner.catalog {
            for model in models.keys() {
                let key = ModelKey {
                    node: *node,
                    engine: *engine,
                    model: model.clone(),
                };
                let at = (
                    self.nodes[*node].name.clone(),
                    self.estimate_mb(&inner, &key),
                );
                match entries
                    .iter_mut()
                    .find(|(e, m, _)| e == engine && m == model)
                {
                    Some((_, _, nodes)) => nodes.push(at),
                    None => entries.push((*engine, model.clone(), vec![at])),
                }
            }
        }
        for (_, _, nodes) in &mut entries {
            nodes.sort();
        }
        entries.sort_by(|a, b| (a.0.as_str(), &a.1).cmp(&(b.0.as_str(), &b.1)));
        entries
    }

    /// Alle angebotenen Modelle einer Engine
    pub fn catalog_models(&self, engine: Engine) -> Vec<String> {
        let inner = self.lock();
        let mut models: Vec<String> = inner
            .catalog
            .iter()
            .filter(|((node, e), _)| *e == engine && !inner.out_of_pool.contains_key(node))
            .flat_map(|(_, c)| c.keys().cloned())
            .collect();
        models.sort();
        models.dedup();
        models
    }

    pub fn nodes_with(&self, engine: Engine) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&i| self.engine_url(i, engine).is_some())
            .collect()
    }

    pub fn is_out_of_pool(&self, node: usize) -> bool {
        self.lock().out_of_pool.contains_key(&node)
    }

    /// Rechner im Pool mit der Engine ohne die, die beim letzten Abgleich nicht erreichbar waren
    pub fn reachable_nodes_with(&self, engine: Engine) -> Vec<usize> {
        let inner = self.lock();
        self.nodes_with(engine)
            .into_iter()
            .filter(|&i| {
                !inner.unreachable.contains(&(i, engine)) && !inner.out_of_pool.contains_key(&i)
            })
            .collect()
    }

    /// Wählt unter den Rechnern, die das Modell anbieten: zuerst einen, auf dem es schon
    /// geladen ist oder gerade lädt, dann den mit dem meisten freien Speicher, zuletzt den,
    /// auf dem am meisten ungenutzter Speicher verdrängt werden kann.
    fn choose_node(&self, engine: Engine, model: &str, override_pins: bool) -> Option<usize> {
        let inner = self.lock();
        let key = |node| ModelKey {
            node,
            engine,
            model: model.to_string(),
        };
        let candidates: Vec<usize> = self
            .nodes_with(engine)
            .into_iter()
            .filter(|&i| {
                inner
                    .catalog
                    .get(&(i, engine))
                    .is_some_and(|c| c.contains_key(model))
            })
            .filter(|i| !inner.out_of_pool.contains_key(i))
            // Ohne bekannten Speicher lässt sich nicht planen.
            .filter(|&i| inner.budget_mb[i].is_some())
            .collect();

        let present = candidates
            .iter()
            .filter_map(|&i| inner.slots.get(&key(i)).map(|s| (i, s)))
            .filter(|(_, s)| s.state != SlotState::Unloading)
            // Ein geladenes Modell auf einem Rechner bedient sofort; ein Ladevorgang auf einem
            // anderen (in_flight 0!) darf Anfragen nicht hinter sich einreihen
            .min_by_key(|(_, s)| (s.state != SlotState::Loaded, s.in_flight));
        if let Some((node, _)) = present {
            return Some(node);
        }

        let mut best: Option<((bool, i64), usize)> = None;
        for &i in &candidates {
            let slots = inner.slots.iter().filter(|(k, _)| k.node == i);
            let used: u64 = slots.clone().map(|(_, s)| s.mb).sum();
            let evictable: u64 = slots
                .filter(|(k, s)| {
                    s.state == SlotState::Loaded
                        && s.in_flight == 0
                        && (override_pins || !inner.pinned.contains(k))
                })
                .map(|(_, s)| s.mb)
                .sum();
            let free = inner.budget_mb[i].unwrap_or(0) as i64 - used as i64;
            let fits = free >= self.estimate_mb(&inner, &key(i)) as i64;
            let score = if fits {
                (true, free)
            } else {
                (false, free + evictable as i64)
            };
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, i));
            }
        }
        best.map(|(_, i)| i)
    }

    /// Sucht den Rechner für das Modell. Ein neu installiertes Modell wird über einen
    /// erneuten Abgleich gefunden.
    ///
    /// Mit `override_pins` (Super-Keys) zählen auch gepinnte Modelle als verdrängbar.
    pub async fn locate(
        &self,
        engine: Engine,
        model: &str,
        override_pins: bool,
    ) -> Result<ModelKey, SchedError> {
        let model = normalize_model(engine, model);
        let node = match self.choose_node(engine, &model, override_pins) {
            Some(node) => node,
            None => {
                // Gedrosselt: ein Client mit Tippfehler im Modellnamen löste sonst mit jeder
                // Anfrage einen vollen Abgleich aller Rechner aus
                let mut last = self.locate_reconciled.lock().await;
                if last.is_none_or(|t| t.elapsed() >= LOCATE_RECONCILE_PAUSE)
                    && self.choose_node(engine, &model, override_pins).is_none()
                {
                    self.reconcile().await;
                    *last = Some(Instant::now());
                }
                drop(last);
                match self.choose_node(engine, &model, override_pins) {
                    Some(node) => node,
                    None => return Err(self.unavailable(engine, &model)),
                }
            }
        };
        Ok(ModelKey {
            node,
            engine,
            model,
        })
    }

    /// Fehler für ein Modell ohne Rechner: unbekannt, oder nur außerhalb des Pools angeboten
    fn unavailable(&self, engine: Engine, model: &str) -> SchedError {
        let inner = self.lock();
        let mut out: Vec<String> = inner
            .out_of_pool
            .iter()
            .filter(|(i, _)| {
                inner
                    .catalog
                    .get(&(**i, engine))
                    .is_some_and(|c| c.contains_key(model))
            })
            .map(|(i, o)| format!("{} ({})", self.nodes[*i].name, o.reason))
            .collect();
        if out.is_empty() {
            return SchedError::UnknownModel(model.to_string());
        }
        out.sort();
        SchedError::OutOfPool(crate::tr!(
            "deny.out_of_pool_all",
            model = model,
            nodes = out.join(", ")
        ))
    }

    fn override_mb(&self, key: &ModelKey) -> Option<u64> {
        self.nodes[key.node]
            .model_memory_mb
            .get(&format!("{}/{}", key.engine.as_str(), key.model))
            .copied()
    }

    /// Fest vorgegebener Speicher: vom Administrator oder von vLLM reserviert
    fn fixed_mb(&self, inner: &Inner, key: &ModelKey) -> Option<u64> {
        self.override_mb(key).or_else(|| {
            inner
                .catalog
                .get(&(key.node, key.engine))?
                .get(&key.model)?
                .reserved_mb
        })
    }

    /// Speicherbedarf: feste Vorgabe, sonst Messung, sonst Schätzung
    fn estimate_mb(&self, inner: &Inner, key: &ModelKey) -> u64 {
        if let Some(mb) = self.fixed_mb(inner, key) {
            return mb;
        }
        let node = &self.nodes[key.node].name;
        if let Some(mb) = inner
            .measured
            .get(&(node.clone(), key.engine, key.model.clone()))
        {
            return *mb;
        }
        // Gleiche Rechner brauchen gleich viel; eine Messung auf einem anderen ist besser als
        // eine Schätzung.
        if let Some(mb) = inner
            .measured
            .iter()
            .filter(|((_, e, m), _)| *e == key.engine && *m == key.model)
            .map(|(_, mb)| *mb)
            .max()
        {
            return mb;
        }
        inner
            .catalog
            .get(&(key.node, key.engine))
            .and_then(|c| c.get(&key.model)?.file_mb)
            .map(|file_mb| (file_mb as f64 * self.cfg.size_factor) as u64)
            .unwrap_or(self.cfg.default_model_mb)
    }

    /// Wartet, bis das Modell geladen ist, und reserviert es für eine Anfrage.
    /// Mit `override_pins` (Super-Keys) dürfen auch gepinnte Modelle verdrängt werden, aber erst,
    /// wenn ungepinnte nicht reichen.
    pub async fn acquire(
        self: &Arc<Self>,
        key: ModelKey,
        override_pins: bool,
    ) -> Result<Guard, SchedError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(self.cfg.max_wait_secs);
        let _waiting = WaitingGuard::new(self.clone(), key.clone());
        let mut waited = Waited::default();
        loop {
            let round = Instant::now();
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let loaded = self
                .lock()
                .slots
                .get(&key)
                .is_some_and(|s| s.state == SlotState::Loaded);
            if !loaded {
                self.refresh_memory(key.node).await;
            }
            // Ob diese Runde auf das Laden des Modells wartet oder darauf, dass andere Anfragen
            // Platz machen
            let (action, loading) = {
                let mut inner = self.lock();
                if let Some(out) = inner.out_of_pool.get(&key.node) {
                    return Err(SchedError::OutOfPool(crate::tr!(
                        "deny.out_of_pool",
                        model = key.model,
                        node = self.nodes[key.node].name,
                        reason = out.reason
                    )));
                }
                match inner.slots.get_mut(&key) {
                    Some(slot) if slot.state == SlotState::Loaded => {
                        slot.in_flight += 1;
                        slot.last_used = Instant::now();
                        return Ok(Guard {
                            sched: self.clone(),
                            key,
                            waited,
                        });
                    }
                    // Eine andere Anfrage lädt das Modell gerade, oder es wird verdrängt
                    Some(slot) => (Action::Wait, slot.state == SlotState::Loading),
                    None => {
                        let action = self.plan(&mut inner, &key, override_pins);
                        let loading = !matches!(action, Action::Wait);
                        (action, loading)
                    }
                }
            };

            match action {
                Action::Load => {
                    let (sched, k) = (self.clone(), key.clone());
                    // Eigene Task, damit ein Abbruch der Anfrage das Laden nicht mittendrin abbricht
                    tokio::spawn(async move { sched.load_model(k).await })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()))
                        .map_err(SchedError::LoadFailed)?;
                }
                Action::Unload(victims) => {
                    let (sched, k) = (self.clone(), key.clone());
                    tokio::spawn(async move {
                        let mut freed = true;
                        for victim in victims {
                            freed &= sched.unload_model(victim).await;
                        }
                        if freed {
                            return sched.load_model(k).await;
                        }
                        // Reservierung aufgeben und neu planen
                        {
                            let mut inner = sched.lock();
                            inner.slots.remove(&k);
                            inner.touch(&k);
                        }
                        sched.notify.notify_waiters();
                        Ok(())
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
                    .map_err(SchedError::LoadFailed)?;
                }
                Action::Wait => {
                    tokio::select! {
                        _ = notified => {}
                        // Auch ohne Nachricht neu prüfen: die Mindestverweildauer läuft ab.
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                        _ = tokio::time::sleep_until(deadline) => {}
                    }
                }
            }
            if loading {
                waited.loading += round.elapsed();
            } else {
                waited.queued += round.elapsed();
            }
            // Ein Modell, das gerade für diese Anfrage fertig geladen wurde, bekommt sie auch
            // nach Ablauf der Frist; sonst scheiterte die erste Anfrage an jedes Modell, das
            // länger als max_wait_secs lädt
            let ready = self
                .lock()
                .slots
                .get(&key)
                .is_some_and(|s| s.state == SlotState::Loaded);
            if tokio::time::Instant::now() >= deadline && !ready {
                // Lag es an den Karten der Instanz, sagt die Meldung, welcher wie viel fehlt. Passt
                // das Modell selbst auf einen leeren Rechner nie, liegt es an der Speicherangabe;
                // das gehört ins Audit-Log, nicht nur in die Antwort an den Client
                let (missing, never) = {
                    let inner = self.lock();
                    let need = inner
                        .slots
                        .get(&key)
                        .map_or_else(|| self.estimate_mb(&inner, &key), |s| s.mb);
                    (
                        self.card_missing(&inner, &key, need),
                        self.never_fits(&inner, &key, need),
                    )
                };
                if let Some(reason) = never {
                    let detail = crate::l!(
                        "{} ({}) auf {}: {reason}; Anfrage nach {} s Wartezeit abgelehnt. Speicherangabe des Modells prüfen (memory_mb in agent.toml bzw. model_memory_mb)",
                        "{} ({}) on {}: {reason}; request rejected after waiting {} s. Check the memory setting of the model (memory_mb in agent.toml or model_memory_mb)",
                        key.model,
                        key.engine.as_str(),
                        self.nodes[key.node].name,
                        self.cfg.max_wait_secs
                    );
                    tracing::warn!("{detail}");
                    self.audit("model.too_large", &detail);
                }
                if !missing.is_empty() {
                    return Err(SchedError::CardsFull(key.model.clone(), missing));
                }
                return Err(SchedError::Timeout(key.model.clone()));
            }
        }
    }

    /// Entscheidet, ob das Modell sofort geladen werden kann oder erst andere weichen müssen.
    /// In beiden Fällen wird der Platz sofort für das Modell reserviert, damit ihn keine andere
    /// wartende Anfrage belegt, während die Verdrängten entladen werden.
    /// Karten einer vLLM-Instanz laut Agent; leer bei anderen Engines und ohne Angabe
    fn instance_gpus(&self, inner: &Inner, key: &ModelKey) -> Vec<u32> {
        if key.engine != Engine::Vllm {
            return Vec::new();
        }
        inner
            .catalog
            .get(&(key.node, key.engine))
            .and_then(|c| c.get(&key.model))
            .map(|a| a.gpus.clone())
            .unwrap_or_default()
    }

    /// Andere Instanzen, die gerade auf bestimmten Karten laden: Der Agent zählt ihren Speicher
    /// noch nicht
    fn loading_on_cards(&self, inner: &Inner, key: &ModelKey) -> Vec<(Vec<u32>, u64)> {
        inner
            .slots
            .iter()
            .filter(|(k, s)| k.node == key.node && *k != key && s.state == SlotState::Loading)
            .filter_map(|(k, s)| {
                let cards = self.instance_gpus(inner, k);
                (!cards.is_empty()).then_some((cards, s.mb))
            })
            .collect()
    }

    /// Was einer vLLM-Instanz mit eigenen Karten je Karte fehlt, laut der letzten Meldung des
    /// Agenten; leer, wenn es nichts zu prüfen gibt oder alles passt
    fn card_missing(&self, inner: &Inner, key: &ModelKey, need: u64) -> BTreeMap<u32, u64> {
        let cards = self.instance_gpus(inner, key);
        if cards.is_empty() {
            return BTreeMap::new();
        }
        let Some(m) = inner
            .memory
            .get(&key.node)
            .filter(|m| m.at.elapsed() < MEMORY_MAX_AGE)
        else {
            return BTreeMap::new();
        };
        card_shortfall(&cards, need, &m.gpus, &self.loading_on_cards(inner, key))
    }

    /// Warum das Modell auch auf einem leeren Rechner nie geladen würde, laut der letzten Meldung
    /// des Agenten: Sein Bedarf samt `min_free_mb` übersteigt den Speicher des Rechners, oder sein
    /// Teil je Karte eine seiner Karten. `None`, wenn es passen kann oder der Agent nichts meldet.
    fn never_fits(&self, inner: &Inner, key: &ModelKey, need: u64) -> Option<String> {
        let m = inner.memory.get(&key.node)?;
        let cards = self.instance_gpus(inner, key);
        if !cards.is_empty() {
            let share = need.div_ceil(cards.len() as u64);
            let small: Vec<String> = cards
                .iter()
                .filter_map(|card| m.gpus.iter().find(|g| g.index == *card))
                .filter(|g| g.total_mb < share)
                .map(|g| crate::l!("Karte {} ({} MB)", "card {} ({} MB)", g.index, g.total_mb))
                .collect();
            if !small.is_empty() {
                return Some(crate::l!(
                    "braucht {share} MB je Karte, zu klein: {}",
                    "needs {share} MB per card, too small: {}",
                    small.join(", ")
                ));
            }
        }
        let min_free = self.cfg.min_free_mb;
        (need + min_free > m.total_mb).then(|| {
            crate::l!(
                "braucht {need} MB und lässt min_free_mb {min_free} MB frei, der Rechner hat aber nur {} MB",
                "needs {need} MB and leaves min_free_mb {min_free} MB free, but the machine has only {} MB",
                m.total_mb
            )
        })
    }

    fn plan(&self, inner: &mut Inner, key: &ModelKey, override_pins: bool) -> Action {
        let need = self.estimate_mb(inner, key);
        // Ohne bekannten Speicher wird nichts geladen, auch kein gepinntes Modell.
        let Some(budget) = inner.budget_mb[key.node] else {
            return Action::Wait;
        };
        let used: u64 = inner
            .slots
            .iter()
            .filter(|(k, _)| k.node == key.node)
            .map(|(_, s)| s.mb)
            .sum();

        let reserve = |inner: &mut Inner| {
            let now = Instant::now();
            inner.slots.insert(
                key.clone(),
                Slot {
                    state: SlotState::Loading,
                    mb: need,
                    reported_mb: None,
                    in_flight: 0,
                    loaded_at: now,
                    last_used: now,
                    adopted: false,
                },
            );
            inner.touch(key);
        };

        let real_free = Self::real_free_mb(inner, key.node);
        let missing = missing_mb(used, need, budget, real_free, self.cfg.min_free_mb);
        // vLLM-Instanzen mit eigenen Karten brauchen ihren Teil auf jeder dieser Karten
        let card_missing = self.card_missing(inner, key, need);
        if missing == 0 && card_missing.is_empty() {
            reserve(inner);
            return Action::Load;
        }

        // Verdrängt werden nur ungenutzte Modelle nach ihrer Mindestverweildauer; zuerst
        // solche ohne Wartende, dann die am längsten nicht genutzten.
        let min_resident = Duration::from_secs(self.cfg.min_resident_secs);
        let mut candidates: Vec<_> = inner
            .slots
            .iter()
            .filter(|(k, s)| {
                k.node == key.node
                    && s.state == SlotState::Loaded
                    && s.in_flight == 0
                    && s.loaded_at.elapsed() >= min_resident
                    && (override_pins || !inner.pinned.contains(k))
            })
            .map(|(k, s)| {
                let cards = self.instance_gpus(inner, k);
                // Fehlt Platz auf bestimmten Karten, zuerst die, die sicher dort liegen
                let elsewhere =
                    !card_missing.is_empty() && !cards.iter().any(|c| card_missing.contains_key(c));
                let order = (
                    inner.pinned.contains(k),
                    inner.waiting.get(k).copied().unwrap_or(0) > 0,
                    elsewhere,
                    s.last_used,
                );
                let victim = Victim {
                    mb: s.mb,
                    cards: (!cards.is_empty()).then_some(cards),
                };
                (order, k.clone(), victim)
            })
            .collect();
        // Gepinnte zuletzt, dann solche mit Wartenden, dann die am längsten ungenutzten
        candidates.sort_by_key(|(order, _, _)| *order);

        let pool: Vec<Victim> = candidates.iter().map(|(_, _, v)| v.clone()).collect();
        let Some(picked) = pick_victims(&pool, missing, card_missing) else {
            return Action::Wait;
        };
        let victims: Vec<ModelKey> = picked
            .into_iter()
            .map(|i| candidates[i].1.clone())
            .collect();
        if victims.is_empty() {
            return Action::Wait;
        }
        for v in &victims {
            if let Some(slot) = inner.slots.get_mut(v) {
                slot.state = SlotState::Unloading;
            }
            inner.touch(v);
        }
        reserve(inner);
        Action::Unload(victims)
    }

    /// Obergrenze für einen Ladevorgang; ein hängendes Laden hielt sonst die Lade-Sperre des
    /// Rechners und damit alle weiteren Ladevorgänge dort fest. Eine vLLM-Instanz darf so lange
    /// starten, wie der Agent ihr erlaubt (der erste Start kompiliert oft länger als
    /// load_timeout_secs): Gäbe der Proxy vorher auf, liefe der Start weiter, während schon das
    /// nächste Modell lädt, und beide zusammen brauchten mehr Speicher, als da ist.
    fn load_timeout(&self, inner: &Inner, key: &ModelKey) -> Duration {
        let agent = inner
            .catalog
            .get(&(key.node, key.engine))
            .and_then(|c| c.get(&key.model)?.startup_secs)
            .filter(|_| key.engine == Engine::Vllm);
        Duration::from_secs(agent.unwrap_or(self.cfg.load_timeout_secs).max(1))
    }

    /// Wartet, solange auf dem Rechner ein Modell lädt, das der Proxy nicht selbst lädt (z. B.
    /// eine Instanz, die beim Neustart des Proxys schon startete). Für solche Ladevorgänge hält
    /// niemand die Lade-Sperre; ein zweites Modell daneben könnte den Speicher sprengen. Der
    /// Abgleich klärt sie: bereit, verschwunden oder nach ihrer Frist aufgegeben.
    async fn await_adopted_loads(&self, key: &ModelKey) -> anyhow::Result<()> {
        let mut deadline = None;
        loop {
            let (others, longest) = {
                let inner = self.lock();
                let others: Vec<&ModelKey> = inner
                    .slots
                    .iter()
                    .filter(|(k, s)| {
                        k.node == key.node
                            && *k != key
                            && s.adopted
                            && s.state == SlotState::Loading
                    })
                    .map(|(k, _)| k)
                    .collect();
                let longest = others
                    .iter()
                    .map(|k| self.load_timeout(&inner, k))
                    .max()
                    .unwrap_or_default();
                let names: Vec<String> = others
                    .iter()
                    .map(|k| format!("{} ({})", k.model, k.engine.as_str()))
                    .collect();
                (names, longest)
            };
            if others.is_empty() {
                return Ok(());
            }
            let deadline = *deadline.get_or_insert_with(|| {
                tracing::info!(
                    "{}",
                    crate::l!(
                        "{}: {} wartet, bis {} fertig geladen ist",
                        "{}: {} waits until {} has finished loading",
                        self.nodes[key.node].name,
                        key.model,
                        others.join(", ")
                    )
                );
                // Zuschlag für den Abgleich, der den Slot danach erst auflöst
                Instant::now() + longest + Duration::from_secs(self.cfg.reconcile_secs.max(1) + 30)
            });
            if Instant::now() > deadline {
                anyhow::bail!(crate::l!(
                    "auf dem Rechner lädt noch {}; nicht gleichzeitig geladen",
                    "{} is still loading on the machine; not loaded at the same time",
                    others.join(", ")
                ));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    async fn load_model(self: Arc<Self>, key: ModelKey) -> Result<(), String> {
        let _lock = self.load_locks[key.node].lock().await;
        let node = &self.nodes[key.node];
        let agent_memory = || async {
            match &node.agent {
                Some(a) => engines::agent_memory_detail(&self.load_http, a).await.ok(),
                None => None,
            }
        };
        // Erst wenn auf dem Rechner sonst nichts mehr lädt, zählt die Messung des freien Speichers
        let ready = self.await_adopted_loads(&key).await;
        let (need, cards, loading, timeout) = {
            let inner = self.lock();
            let need = inner.slots.get(&key).map_or(0, |s| s.mb);
            (
                need,
                self.instance_gpus(&inner, &key),
                self.loading_on_cards(&inner, &key),
                self.load_timeout(&inner, &key),
            )
        };
        // Je Karte, was fehlt (nur bei vLLM-Instanzen mit eigenen Karten)
        let short = |m: &engines::AgentMemory| card_shortfall(&cards, need, &m.gpus, &loading);
        let too_full = |m: Option<&engines::AgentMemory>| {
            m.is_some_and(|m| m.free_mb() < need + self.cfg.min_free_mb || !short(m).is_empty())
        };

        tracing::info!(
            "{}",
            crate::l!(
                "{}: lade {} ({})",
                "{}: loading {} ({})",
                node.name,
                key.model,
                key.engine.as_str()
            )
        );
        // Letzte Prüfung vor dem Laden: Verdrängte geben ihren Speicher erst nach und nach frei,
        // und die Buchhaltung kann danebenliegen. Lieber eine Fehlermeldung als ein Rechner,
        // der wegen vollen Speichers stehen bleibt.
        let mut before = agent_memory().await;
        for _ in 0..20 {
            if ready.is_err() || !too_full(before.as_ref()) {
                break;
            }
            tokio::time::sleep(FREE_MEMORY_RETRY).await;
            before = agent_memory().await;
        }
        let started = Instant::now();
        // Ob die Engine den Auftrag bekommen hat; dann kann sie noch laden, wenn der Proxy aufgibt
        let mut engine_asked = false;
        let result = match &before {
            _ if ready.is_err() => ready,
            Some(m) if !short(m).is_empty() => {
                let share = need.div_ceil(cards.len().max(1) as u64);
                let detail: Vec<String> = short(m)
                    .iter()
                    .map(|(card, missing)| {
                        crate::l!(
                            "Karte {card}: {} MB frei",
                            "card {card}: {} MB free",
                            share.saturating_sub(*missing)
                        )
                    })
                    .collect();
                Err(anyhow::anyhow!(crate::l!(
                    "zu wenig freier Speicher auf den Karten der Instanz: {}; nötig {share} MB je Karte",
                    "not enough free memory on the instance cards: {}; {share} MB per card needed",
                    detail.join(", ")
                )))
            }
            Some(m) if too_full(Some(m)) => Err(anyhow::anyhow!(crate::l!(
                "zu wenig freier Speicher: {} MB frei, {need} MB nötig und {} MB Reserve",
                "not enough free memory: {} MB free, {need} MB needed plus {} MB reserve",
                m.free_mb(),
                self.cfg.min_free_mb
            ))),
            _ => {
                engine_asked = true;
                engines::load(&self.load_http, node, key.engine, &key.model, timeout).await
            }
        };
        let secs = started.elapsed().as_secs_f64();

        if let Err(e) = result {
            tracing::warn!(
                "{}",
                crate::l!(
                    "{}: Laden von {} gescheitert: {e:#}",
                    "{}: loading {} failed: {e:#}",
                    node.name,
                    key.model
                )
            );
            // Frist abgelaufen oder Verbindung abgebrochen: Die Engine lädt womöglich weiter.
            // Erst abbrechen und dann die Sperre freigeben, sonst lädt das nächste Modell, während
            // dieses noch Speicher belegt; vLLM und Ollama wissen nichts voneinander.
            if engine_asked {
                match engines::unload(&self.load_http, node, key.engine, &key.model).await {
                    Ok(()) => tracing::info!(
                        "{}",
                        crate::l!(
                            "{}: Laden von {} abgebrochen",
                            "{}: loading {} aborted",
                            node.name,
                            key.model
                        )
                    ),
                    // Der Abgleich übernimmt ein weiter ladendes Modell; neue Ladevorgänge
                    // warten dann darauf (await_adopted_loads)
                    Err(abort) => tracing::error!(
                        "{}",
                        crate::l!(
                            "{}: Laden von {} ließ sich nicht abbrechen: {abort:#}",
                            "{}: loading {} could not be aborted: {abort:#}",
                            node.name,
                            key.model
                        )
                    ),
                }
            }
            {
                let mut inner = self.lock();
                inner.slots.remove(&key);
                inner.touch(&key);
            }
            self.notify.notify_waiters();
            crate::metrics::model_load(&node.name, key.engine.as_str(), &key.model, false, secs);
            self.audit(
                "model.load_failed",
                &crate::l!(
                    "{} ({}) auf {} nicht geladen: {e:#}",
                    "{} ({}) not loaded on {}: {e:#}",
                    key.model,
                    key.engine.as_str(),
                    node.name
                ),
            );
            return Err(format!("{e:#}"));
        }

        // Die Differenz beim Agenten zählt alles, was das Laden belegt hat. Ollama meldet weniger,
        // als sein Runner tatsächlich belegt; seine Angabe zählt nur ohne Agenten.
        let mut reported = None;
        if key.engine == Engine::Ollama
            && let Ok(loaded) = engines::list_loaded(&self.http, node, key.engine).await
        {
            reported = loaded
                .into_iter()
                .find(|l| normalize_model(key.engine, &l.name) == key.model)
                .and_then(|l| l.mb);
        }
        let mut measured = match (before.map(|m| m.used_mb), agent_memory().await) {
            (Some(before), Some(after)) => {
                Some(after.used_mb.saturating_sub(before)).filter(|&mb| mb > 0)
            }
            _ => None,
        };
        if measured.is_none() {
            measured = reported;
        }
        if let Some(mb) = measured {
            if let Err(e) =
                self.db
                    .set_model_memory(&node.name, key.engine.as_str(), &key.model, mb)
            {
                tracing::warn!(
                    "{}",
                    crate::l!(
                        "Messung nicht gespeichert: {e:#}",
                        "measurement not stored: {e:#}"
                    )
                );
            }
            self.lock()
                .measured
                .insert((node.name.clone(), key.engine, key.model.clone()), mb);
        }

        let mb = {
            let mut inner = self.lock();
            let slot = inner
                .slots
                .get_mut(&key)
                .expect("Slot existiert während des Ladens");
            slot.state = SlotState::Loaded;
            slot.loaded_at = Instant::now();
            slot.last_used = slot.loaded_at;
            slot.reported_mb = reported;
            inner.touch(&key);
            let fixed = self.fixed_mb(&inner, &key);
            let slot = inner
                .slots
                .get_mut(&key)
                .expect("Slot existiert während des Ladens");
            if let Some(mb) = fixed.or(measured) {
                slot.mb = mb;
            }
            slot.mb
        };
        self.notify.notify_waiters();
        tracing::info!(
            "{}",
            crate::l!(
                "{}: {} geladen in {secs:.1} s, {mb} MB",
                "{}: {} loaded in {secs:.1} s, {mb} MB",
                node.name,
                key.model
            )
        );
        crate::metrics::model_load(&node.name, key.engine.as_str(), &key.model, true, secs);
        self.audit(
            "model.load",
            &crate::l!(
                "{} ({}) auf {} geladen in {secs:.1} s, {mb} MB{}",
                "{} ({}) loaded on {} in {secs:.1} s, {mb} MB{}",
                key.model,
                key.engine.as_str(),
                node.name,
                if measured.is_some() {
                    crate::l!(" gemessen", " measured")
                } else {
                    String::new()
                }
            ),
        );
        Ok(())
    }

    /// Entlädt ein Modell; liefert, ob das gelungen ist.
    async fn unload_model(&self, key: ModelKey) -> bool {
        let node = &self.nodes[key.node];
        tracing::info!(
            "{}",
            crate::l!(
                "{}: entlade {} ({})",
                "{}: unloading {} ({})",
                node.name,
                key.model,
                key.engine.as_str()
            )
        );
        let result = match engines::unload(&self.load_http, node, key.engine, &key.model).await {
            Ok(()) => Ok(()),
            // Der Fehler kann nach dem eigentlichen Stopp entstehen (etwa beim Nachfragen); was
            // zählt, ist, ob die Engine das Modell noch hält
            Err(e) => match engines::list_loaded(&self.load_http, node, key.engine).await {
                Ok(loaded)
                    if !loaded
                        .iter()
                        .any(|l| normalize_model(key.engine, &l.name) == key.model) =>
                {
                    tracing::info!(
                        "{}",
                        crate::l!(
                            "{}: {} trotz Fehler entladen ({e:#})",
                            "{}: {} unloaded despite an error ({e:#})",
                            node.name,
                            key.model
                        )
                    );
                    Ok(())
                }
                _ => Err(e),
            },
        };
        let ok = match result {
            Ok(()) => {
                {
                    let mut inner = self.lock();
                    inner.slots.remove(&key);
                    inner.touch(&key);
                }
                crate::metrics::model_unload(&node.name, key.engine.as_str(), &key.model);
                self.audit(
                    "model.unload",
                    &crate::l!(
                        "{} ({}) auf {} entladen",
                        "{} ({}) unloaded on {}",
                        key.model,
                        key.engine.as_str(),
                        node.name
                    ),
                );
                true
            }
            Err(e) => {
                tracing::warn!(
                    "{}",
                    crate::l!(
                        "{}: Entladen von {} gescheitert: {e:#}",
                        "{}: unloading {} failed: {e:#}",
                        node.name,
                        key.model
                    )
                );
                {
                    let mut inner = self.lock();
                    if let Some(slot) = inner.slots.get_mut(&key) {
                        slot.state = SlotState::Loaded;
                    }
                    inner.touch(&key);
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                false
            }
        };
        self.notify.notify_waiters();
        ok
    }

    /// Gleicht Speicher, Katalog und Buchhaltung mit dem tatsächlichen Zustand der Rechner ab,
    /// z. B. wenn eine Engine abgestürzt ist oder ein Modell selbst entladen hat. Alle Rechner
    /// und Engines werden gleichzeitig gefragt, damit ein nicht erreichbarer die anderen nicht
    /// aufhält.
    pub async fn reconcile(&self) {
        let _running = self.reconciling.lock().await;
        let budgets = (0..self.nodes.len()).map(|node| async move {
            self.refresh_budget(node).await;
            self.refresh_memory(node).await;
        });
        let engines = (0..self.nodes.len())
            .flat_map(|node| Engine::ALL.map(|engine| (node, engine)))
            .filter(|&(node, engine)| self.engine_url(node, engine).is_some())
            .map(|(node, engine)| self.reconcile_engine(node, engine));
        join(join_all(budgets), join_all(engines)).await;
        self.notify.notify_waiters();
    }

    async fn reconcile_engine(&self, node: usize, engine: Engine) {
        let config = &self.nodes[node];
        let name = &config.name;

        match engines::list_available(&self.http, config, engine).await {
            Ok(models) => {
                let catalog = models
                    .into_iter()
                    .map(|m| (normalize_model(engine, &m.name), m))
                    .collect();
                let mut inner = self.lock();
                inner.catalog.insert((node, engine), catalog);
                inner.unreachable.remove(&(node, engine));
            }
            Err(e) => {
                // Anfragen gehen dann an andere Rechner, die das Modell anbieten.
                tracing::warn!(
                    "{}",
                    crate::l!(
                        "{name}/{}: Modellliste nicht abrufbar: {e:#}",
                        "{name}/{}: model list not available: {e:#}",
                        engine.as_str()
                    )
                );
                let mut inner = self.lock();
                inner.catalog.remove(&(node, engine));
                inner.unreachable.insert((node, engine));
            }
        }

        let issues = self.check_settings(node, engine).await;
        self.lock().issues.insert((node, engine), issues);

        let changes = self.lock().changes(node, engine);
        let loaded = match engines::list_loaded(&self.http, config, engine).await {
            Ok(loaded) => {
                self.lock().list_failures.remove(&(node, engine));
                loaded
            }
            Err(e) => {
                tracing::warn!(
                    "{}",
                    crate::l!(
                        "{name}/{}: geladene Modelle nicht abrufbar: {e:#}",
                        "{name}/{}: loaded models not available: {e:#}",
                        engine.as_str()
                    )
                );
                // Eine nicht erreichbare Engine belegt nach einem Absturz keinen Speicher mehr.
                // Antwortet sie nur einmal zu langsam, sind ihre Modelle aber noch da.
                let mut inner = self.lock();
                let failures = inner.list_failures.entry((node, engine)).or_default();
                *failures += 1;
                let crashed = *failures >= LIST_FAILURES_BEFORE_CLEAR
                    || inner.unreachable.contains(&(node, engine));
                if crashed && inner.changes(node, engine) == changes {
                    inner.slots.retain(|k, s| {
                        !(k.node == node
                            && k.engine == engine
                            && (s.state == SlotState::Loaded || s.adopted)
                            && s.in_flight == 0)
                    });
                }
                return;
            }
        };
        // Ollama hält ein Modell nur befristet, wenn OLLAMA_KEEP_ALIVE nicht -1 ist und eine
        // Anfrage ohne keep_alive kam (z. B. über die OpenAI-API). Der Proxy setzt es zurück.
        let mut temporary: Vec<String> = loaded
            .iter()
            .filter(|l| l.permanent == Some(false))
            .map(|l| normalize_model(engine, &l.name))
            .collect();
        if !temporary.is_empty() {
            // Nicht während eines Ladevorgangs auf dem Rechner: das verfälschte dessen Messung.
            // Die nächste Runde holt es nach.
            match self.load_locks[node].try_lock() {
                Ok(_lock) => {
                    let mut reset = Vec::new();
                    for model in temporary {
                        match engines::keep_loaded(&self.http, config, &model).await {
                            Ok(()) => reset.push(model),
                            Err(e) => tracing::warn!(
                                "{}",
                                crate::l!(
                                    "{name}: keep_alive für {model} nicht zurückgesetzt: {e:#}",
                                    "{name}: keep_alive for {model} not reset: {e:#}"
                                )
                            ),
                        }
                    }
                    temporary = reset;
                }
                Err(_) => temporary.clear(),
            }
        }
        if !temporary.is_empty() {
            let message = crate::l!(
                "Ollama hielt {} nur befristet geladen (korrigiert); OLLAMA_KEEP_ALIVE=-1 setzen",
                "Ollama kept {} loaded only temporarily (corrected); set OLLAMA_KEEP_ALIVE=-1",
                temporary.join(", ")
            );
            tracing::warn!("{name}: {message}");
            let mut inner = self.lock();
            let corrected = inner.corrected.entry((node, engine)).or_default();
            if !corrected.contains(&message) {
                corrected.push(message.clone());
            }
            inner.push_event(node, message);
        }

        let loaded: HashMap<String, (Option<u64>, Phase)> = loaded
            .into_iter()
            .map(|l| (normalize_model(engine, &l.name), (l.mb, l.phase)))
            .collect();

        let mut inner = self.lock();
        // Seit der Abfrage geladen oder entladen: die Liste ist veraltet, die nächste Runde
        // gleicht ab
        if inner.changes(node, engine) != changes {
            tracing::debug!(
                "{}",
                crate::l!(
                    "{name}/{}: Slots während des Abgleichs geändert, Liste verworfen",
                    "{name}/{}: slots changed during reconciliation, list discarded",
                    engine.as_str()
                )
            );
            return;
        }
        let mut gone_models = Vec::new();
        inner.slots.retain(|k, s| {
            let gone = k.node == node
                && k.engine == engine
                && (s.state == SlotState::Loaded || s.adopted)
                && s.in_flight == 0
                && !loaded.contains_key(&k.model);
            if gone {
                gone_models.push(k.model.clone());
            }
            !gone
        });
        // Entlädt eine Engine von sich aus, ist ihre Grenze zu klein oder sie wurde neu gestartet.
        for model in gone_models {
            let hint = match engine {
                Engine::Ollama => crate::l!(
                    "OLLAMA_MAX_LOADED_MODELS zu klein oder Ollama neu gestartet?",
                    "OLLAMA_MAX_LOADED_MODELS too small or Ollama restarted?"
                ),
                Engine::LlamaCpp => crate::l!(
                    "--models-max zu klein oder llama-server neu gestartet?",
                    "--models-max too small or llama-server restarted?"
                ),
                Engine::Vllm => crate::l!("Instanz beendet", "instance ended"),
            };
            let message = crate::l!(
                "{} hat {model} selbst entladen ({hint})",
                "{} unloaded {model} by itself ({hint})",
                engine.as_str()
            );
            tracing::warn!("{name}: {message}");
            inner.push_event(node, message);
        }
        let mut remeasured = Vec::new();
        let mut stuck = Vec::new();
        for (model, (reported, phase)) in loaded {
            let key = ModelKey {
                node,
                engine,
                model,
            };
            let fixed = self.fixed_mb(&inner, &key);
            let timeout = self.load_timeout(&inner, &key);
            if let Some(slot) = inner.slots.get_mut(&key) {
                if slot.adopted {
                    // Übernommen, während die Engine noch startete oder beendete: erst ein
                    // bereites Modell bekommt Anfragen
                    match phase {
                        Phase::Ready if slot.state == SlotState::Loading => {
                            tracing::info!(
                                "{}",
                                crate::l!(
                                    "{name}: {} ist jetzt bereit",
                                    "{name}: {} is ready now",
                                    key.model
                                )
                            );
                            slot.state = SlotState::Loaded;
                            slot.adopted = false;
                        }
                        Phase::Stopping => slot.state = SlotState::Unloading,
                        // Ohne eigenen Ladevorgang hat der Slot keine Frist; startet die Engine
                        // nicht fertig, warteten Anfragen sonst ewig auf ihn
                        Phase::Starting
                            if slot.state == SlotState::Loading
                                && slot.loaded_at.elapsed() > timeout =>
                        {
                            stuck.push((key.clone(), timeout));
                        }
                        _ => {}
                    }
                    continue;
                }
                if slot.state != SlotState::Loaded {
                    continue;
                }
                // Bringt eine Anfrage andere Einstellungen mit (z. B. num_ctx), lädt Ollama das
                // Modell neu, ohne dass der Proxy es erfährt. Ollamas Angabe ist zu niedrig, das
                // Verhältnis zur Messung bleibt aber ungefähr gleich. Die Umrechnung gilt nur für
                // diesen Slot: Gespeichert würde sie beim nächsten Übernehmen mit einer anderen
                // Angabe von Ollama gepaart und schaukelte sich bei jedem Wechsel weiter auf.
                match (slot.reported_mb, reported) {
                    (Some(old), Some(new)) if old.abs_diff(new) > old / 50 => {
                        slot.reported_mb = Some(new);
                        if fixed.is_none() {
                            let before = slot.mb;
                            slot.mb = rescale_mb(before, old, new);
                            remeasured.push((key.model.clone(), before, slot.mb));
                        }
                    }
                    (None, Some(_)) => slot.reported_mb = reported,
                    _ => {}
                }
                continue;
            }
            // Ein startendes oder stoppendes Modell belegt Speicher, bekommt aber noch bzw. keine
            // Anfragen mehr
            let state = match phase {
                Phase::Ready => SlotState::Loaded,
                Phase::Starting => SlotState::Loading,
                Phase::Stopping => SlotState::Unloading,
            };
            tracing::info!(
                "{}",
                crate::l!(
                    "{name}: {} ist bereits geladen ({phase:?})",
                    "{name}: {} is already loaded ({phase:?})",
                    key.model
                )
            );
            // Ollamas Angabe ist eher zu niedrig; eine frühere Messung ist meist besser.
            let mb =
                fixed.unwrap_or_else(|| reported.unwrap_or(0).max(self.estimate_mb(&inner, &key)));
            let now = Instant::now();
            inner.slots.insert(
                key,
                Slot {
                    state,
                    mb,
                    reported_mb: reported,
                    in_flight: 0,
                    loaded_at: now,
                    last_used: now,
                    adopted: phase != Phase::Ready,
                },
            );
        }
        for (key, timeout) in stuck {
            inner.slots.remove(&key);
            let message = crate::l!(
                "{} startet {} seit über {} s, ohne bereit zu werden",
                "{} has been starting {} for over {} s without becoming ready",
                engine.as_str(),
                key.model,
                timeout.as_secs()
            );
            tracing::warn!("{name}: {message}");
            inner.push_event(node, message);
        }
        for (model, before, after) in &remeasured {
            let message = crate::l!(
                "{} hat {model} mit anderen Einstellungen neu geladen und belegt jetzt etwa {after} statt {before} MB; OLLAMA_CONTEXT_LENGTH auf den Kontext der Anfragen setzen",
                "{} reloaded {model} with different settings and now uses about {after} instead of {before} MB; set OLLAMA_CONTEXT_LENGTH to the context of the requests",
                engine.as_str()
            );
            tracing::warn!("{name}: {message}");
            inner.push_event(node, message);
        }
    }

    /// So viele Modelle der Engine können auf dem Rechner gleichzeitig geladen sein: Speicher
    /// geteilt durch das kleinste Modell, höchstens alle angebotenen. Mindestens so hoch müssen
    /// OLLAMA_MAX_LOADED_MODELS und --models-max sein, damit die Engine nicht selbst entlädt.
    pub fn required_slots(&self, node: usize, engine: Engine) -> usize {
        let inner = self.lock();
        let Some(catalog) = inner.catalog.get(&(node, engine)) else {
            return 1;
        };
        let offered = catalog.len().max(1);
        let Some(budget) = inner.budget_mb[node] else {
            return offered;
        };
        let smallest = catalog
            .keys()
            .map(|m| {
                self.estimate_mb(
                    &inner,
                    &ModelKey {
                        node,
                        engine,
                        model: m.clone(),
                    },
                )
            })
            .min()
            .unwrap_or(1)
            .max(1);
        ((budget / smallest) as usize).clamp(1, offered)
    }

    /// Prüft, was sich an den Einstellungen einer Engine prüfen lässt.
    async fn check_settings(&self, node: usize, engine: Engine) -> Vec<String> {
        let mut issues = Vec::new();
        if engine != Engine::LlamaCpp {
            return issues;
        }
        let Some(base) = self.engine_url(node, engine) else {
            return issues;
        };
        let Ok(props) = engines::llama_props(&self.http, base).await else {
            return issues;
        };
        let required = self.required_slots(node, engine);
        if !props.router {
            issues.push("llama-server läuft nicht im Router-Modus (--models-dir statt -m)".into());
        }
        if props.autoload != Some(false) {
            issues.push("llama-server lädt Modelle selbst; --no-models-autoload setzen".into());
        }
        if let Some(max) = props.max_instances
            && (max as usize) < required
        {
            issues.push(format!(
                "--models-max {max} ist zu klein, mindestens {required}"
            ));
        }
        issues
    }

    fn issues_of(inner: &Inner, node: usize, engine: Engine) -> Vec<String> {
        let current = inner.issues.get(&(node, engine)).into_iter().flatten();
        let corrected = inner.corrected.get(&(node, engine)).into_iter().flatten();
        current.chain(corrected).cloned().collect()
    }

    /// Empfohlene Einstellungen und erkannte Probleme der Engines eines Rechners
    pub fn engine_report(&self, node: usize) -> Vec<(Engine, Vec<String>, Vec<String>)> {
        let port = |url: &str| {
            reqwest::Url::parse(url)
                .ok()
                .and_then(|u| u.port_or_known_default())
                .unwrap_or(0)
        };
        let mut report = Vec::new();
        for engine in [Engine::Ollama, Engine::LlamaCpp] {
            let Some(url) = self.engine_url(node, engine) else {
                continue;
            };
            let required = self.required_slots(node, engine);
            let settings = match engine {
                Engine::Ollama => vec![
                    format!("OLLAMA_HOST=127.0.0.1:{}", port(url)),
                    "OLLAMA_KEEP_ALIVE=-1".into(),
                    // Sonst lädt Ollama ein Modell neu, sobald eine Anfrage einen anderen Kontext will.
                    crate::l!(
                        "OLLAMA_CONTEXT_LENGTH=<Kontext, mit dem die Clients anfragen>",
                        "OLLAMA_CONTEXT_LENGTH=<context the clients request>"
                    ),
                    format!("OLLAMA_MAX_LOADED_MODELS={required}"),
                ],
                _ => vec![crate::l!(
                    "llama-server --host 127.0.0.1 --port {} --models-dir <Modellverzeichnis> --no-models-autoload --models-max {required}",
                    "llama-server --host 127.0.0.1 --port {} --models-dir <model directory> --no-models-autoload --models-max {required}",
                    port(url)
                )],
            };
            let issues = Self::issues_of(&self.lock(), node, engine);
            report.push((engine, settings, issues));
        }
        report
    }

    /// Ob das Modell auf dem Rechner geladen ist und Anfragen beantwortet
    pub fn is_loaded(&self, node: usize, engine: Engine, model: &str) -> bool {
        let key = ModelKey {
            node,
            engine,
            model: normalize_model(engine, model),
        };
        self.lock()
            .slots
            .get(&key)
            .is_some_and(|s| matches!(s.state, SlotState::Loaded))
    }

    pub fn node_index(&self, name: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.name == name)
    }

    /// None, solange der Agent den Speicher noch nicht gemeldet hat
    pub fn budget(&self, node: usize) -> Option<u64> {
        self.lock().budget_mb[node]
    }

    /// Rechner, die das Modell anbieten
    pub fn nodes_offering(&self, engine: Engine, model: &str) -> Vec<usize> {
        let model = normalize_model(engine, model);
        let inner = self.lock();
        self.nodes_with(engine)
            .into_iter()
            .filter(|&i| {
                inner
                    .catalog
                    .get(&(i, engine))
                    .is_some_and(|c| c.contains_key(&model))
            })
            .collect()
    }

    /// Erwarteter Speicherbedarf eines Modells auf einem Rechner
    pub fn need_mb(&self, node: usize, engine: Engine, model: &str) -> u64 {
        let inner = self.lock();
        let key = ModelKey {
            node,
            engine,
            model: normalize_model(engine, model),
        };
        self.estimate_mb(&inner, &key)
    }

    fn pin_key(&self, node: &str, engine: &str, model: &str) -> Option<ModelKey> {
        let engine = Engine::parse(engine)?;
        Some(ModelKey {
            node: self.node_index(node)?,
            engine,
            model: normalize_model(engine, model),
        })
    }

    /// Prüft exklusive Nutzung und Modellzeitfenster. Super-Keys dürfen immer.
    pub fn check_access(&self, caller: &Caller, engine: Engine, model: &str) -> Result<(), String> {
        if caller.is_super {
            return Ok(());
        }
        let now = chrono::Local::now();
        let model = format!("{}/{}", engine.as_str(), normalize_model(engine, model));
        let inner = self.lock();
        for entry in inner.schedule.iter().filter(|e| e.active_at(now)) {
            let until = entry
                .time
                .current_end(now)
                .map(|t| {
                    let time = t.format(crate::tr!("fmt.day_time").as_str()).to_string();
                    crate::tr!("deny.until", time = time)
                })
                .unwrap_or_default();
            let note = if entry.note.is_empty() {
                String::new()
            } else {
                format!(" ({})", entry.note)
            };
            match &entry.kind {
                Kind::Exclusive {
                    keys,
                    users,
                    groups,
                } if !keys.contains(&caller.key_id)
                    && !caller.user_id.is_some_and(|u| users.contains(&u))
                    && !caller.groups.iter().any(|g| groups.contains(g)) =>
                {
                    return Err(crate::tr!("deny.exclusive", until = until, note = note));
                }
                Kind::Window { models } if !models.contains(&model) => {
                    return Err(crate::tr!(
                        "deny.window",
                        until = until,
                        note = note,
                        models = models.join(", ")
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Liest den Zeitplan, merkt sich die aktiven Pins und lädt sie, falls nötig. Ein Pin gilt
    /// schon pin_preload_secs vor seinem Beginn als aktiv, damit das Modell rechtzeitig bereitsteht.
    /// Außerdem: welche Rechner nicht im Pool sind (von Hand oder Wartung laut Zeitplan); auf
    /// ihnen ruhen Pins, und ungenutzte Modelle werden entladen, sobald ihre Anfragen fertig sind.
    pub async fn apply_schedule(self: &Arc<Self>) {
        let entries = match self.db.list_schedule() {
            Ok(entries) => entries,
            Err(e) => {
                tracing::warn!(
                    "{}",
                    crate::l!(
                        "Zeitplan nicht lesbar: {e:#}",
                        "schedule not readable: {e:#}"
                    )
                );
                return;
            }
        };
        let now = chrono::Local::now();
        let mut out_of_pool = HashMap::new();
        match self.db.pool_out_list() {
            Ok(list) => {
                for p in list {
                    if let Some(i) = self.node_index(&p.node) {
                        let reason = if p.reason.is_empty() {
                            crate::tr!("pool.reason_manual", by = p.by)
                        } else {
                            p.reason
                        };
                        out_of_pool.insert(
                            i,
                            OutOfPool {
                                reason,
                                manual: true,
                                since: Some(p.since),
                                by: Some(p.by),
                                until: None,
                            },
                        );
                    }
                }
            }
            Err(e) => tracing::warn!(
                "{}",
                crate::l!("Pool nicht lesbar: {e:#}", "pool not readable: {e:#}")
            ),
        }
        for e in entries.iter().filter(|e| e.active_at(now)) {
            if let Kind::Maintenance { node } = &e.kind
                && let Some(i) = self.node_index(node)
            {
                let reason = if e.note.is_empty() {
                    crate::tr!("pool.reason_maintenance")
                } else {
                    crate::tr!("pool.reason_maintenance_note", note = e.note)
                };
                let until = e.time.current_end(now).map(|t| t.timestamp());
                out_of_pool.entry(i).or_insert(OutOfPool {
                    reason,
                    manual: false,
                    since: None,
                    by: None,
                    until,
                });
            }
        }
        let preload = chrono::Duration::seconds(self.cfg.pin_preload_secs as i64);
        let scheduled: HashSet<ModelKey> = entries
            .iter()
            .filter(|e| e.active_at(now) || e.active_at(now + preload))
            .filter_map(|e| match &e.kind {
                Kind::Pin {
                    node,
                    engine,
                    model,
                } => {
                    let key = self.pin_key(node, engine, model);
                    if key.is_none() {
                        tracing::warn!(
                            "{}",
                            crate::l!(
                                "Pin {}: {engine}/{model} auf {node} unbekannt",
                                "pin {}: {engine}/{model} unknown on {node}",
                                e.id
                            )
                        );
                    }
                    key
                }
                _ => None,
            })
            .collect();
        let (suspended, active): (HashSet<ModelKey>, HashSet<ModelKey>) = scheduled
            .into_iter()
            .partition(|k| out_of_pool.contains_key(&k.node));

        let mut to_load = Vec::new();
        let mut to_drain = Vec::new();
        // Erst nach der Sperre geschrieben: wartet die Datenbank, stünde sonst jede Anfrage
        let mut audits = Vec::new();
        {
            let mut inner = self.lock();
            inner.schedule = entries;
            for (i, o) in &out_of_pool {
                if !inner.out_of_pool.contains_key(i) {
                    tracing::info!(
                        "{}",
                        crate::l!(
                            "{}: nicht mehr im Pool ({})",
                            "{}: no longer in the pool ({})",
                            self.nodes[*i].name,
                            o.reason
                        )
                    );
                    if !o.manual {
                        audits.push((
                            "maintenance.start",
                            format!("{}: {}", self.nodes[*i].name, o.reason),
                        ));
                    }
                }
            }
            let back: Vec<(usize, bool)> = inner
                .out_of_pool
                .iter()
                .filter(|(i, _)| !out_of_pool.contains_key(i))
                .map(|(i, o)| (*i, o.manual))
                .collect();
            for (i, manual) in back {
                tracing::info!(
                    "{}",
                    crate::l!(
                        "{}: wieder im Pool",
                        "{}: back in the pool",
                        self.nodes[i].name
                    )
                );
                if !manual {
                    audits.push((
                        "maintenance.end",
                        crate::l!(
                            "{}: Wartung beendet, wieder im Pool",
                            "{}: maintenance ended, back in the pool",
                            self.nodes[i].name
                        ),
                    ));
                }
            }
            inner.out_of_pool = out_of_pool;
            inner.suspended = suspended;
            // Auslaufen lassen: ungenutzte Modelle auf Rechnern außerhalb des Pools entladen
            let drain: Vec<ModelKey> = inner
                .slots
                .iter()
                .filter(|(k, s)| {
                    inner.out_of_pool.contains_key(&k.node)
                        && s.state == SlotState::Loaded
                        && s.in_flight == 0
                        && !inner.unreachable.contains(&(k.node, k.engine))
                })
                .map(|(k, _)| k.clone())
                .collect();
            for key in drain {
                if let Some(slot) = inner.slots.get_mut(&key) {
                    slot.state = SlotState::Unloading;
                }
                inner.touch(&key);
                to_drain.push(key);
            }
            for key in active.difference(&inner.pinned) {
                tracing::info!(
                    "{}",
                    crate::l!(
                        "{}: {}/{} ist jetzt gepinnt",
                        "{}: {}/{} is pinned now",
                        self.nodes[key.node].name,
                        key.engine.as_str(),
                        key.model
                    )
                );
            }
            for key in inner.pinned.difference(&active) {
                tracing::info!(
                    "{}",
                    crate::l!(
                        "{}: {}/{} ist nicht mehr gepinnt",
                        "{}: {}/{} is no longer pinned",
                        self.nodes[key.node].name,
                        key.engine.as_str(),
                        key.model
                    )
                );
            }
            inner.pinned = active.clone();
            inner.pin_retry.retain(|k, _| active.contains(k));
            let now = Instant::now();
            for key in active {
                let present = inner
                    .slots
                    .get(&key)
                    .is_some_and(|s| s.state != SlotState::Unloading);
                let due = inner.pin_retry.get(&key).is_none_or(|t| now >= *t);
                // Ein Versuch, der noch auf Platz wartet, genügt
                if !present && due && inner.pin_loading.insert(key.clone()) {
                    inner
                        .pin_retry
                        .insert(key.clone(), now + Duration::from_secs(30));
                    to_load.push(key);
                }
            }
        }
        for (action, detail) in audits {
            self.audit(action, &detail);
        }
        for key in to_drain {
            let sched = self.clone();
            tokio::spawn(async move {
                sched.unload_model(key).await;
            });
        }
        for key in to_load {
            let sched = self.clone();
            tokio::spawn(async move {
                let loading = PinLoading {
                    sched: sched.clone(),
                    key: key.clone(),
                };
                let name = &sched.nodes[key.node].name;
                tracing::info!(
                    "{}",
                    crate::l!(
                        "{name}: lade gepinntes Modell {}/{}",
                        "{name}: loading pinned model {}/{}",
                        key.engine.as_str(),
                        key.model
                    )
                );
                // Wie eine Anfrage: wartet auf Platz und gibt das Modell sofort wieder frei.
                let result = sched.acquire(key.clone(), false).await;
                drop(loading);
                if let Err(e) = result {
                    tracing::warn!(
                        "{}",
                        crate::l!(
                            "{name}: gepinntes Modell {} nicht geladen: {e}",
                            "{name}: pinned model {} not loaded: {e}",
                            key.model
                        )
                    );
                    sched.audit(
                        "pin.load_failed",
                        &crate::l!(
                            "gepinntes Modell {} ({}) auf {name} nicht geladen: {e}",
                            "pinned model {} ({}) not loaded on {name}: {e}",
                            key.model,
                            key.engine.as_str()
                        ),
                    );
                }
            });
        }
        self.notify.notify_waiters();
    }

    pub fn spawn_schedule_watcher(self: &Arc<Self>) {
        let sched = self.clone();
        crate::spawn_supervised("Zeitplan", move || {
            let sched = sched.clone();
            async move {
                let mut interval = tokio::time::interval(Duration::from_secs(5));
                loop {
                    interval.tick().await;
                    sched.apply_schedule().await;
                }
            }
        });
    }

    pub fn spawn_reconciler(self: &Arc<Self>) {
        let sched = self.clone();
        crate::spawn_supervised("Abgleich", move || {
            let sched = sched.clone();
            async move {
                // Der erste Takt kommt sofort: Das ist der erste Abgleich nach dem Start.
                let mut interval =
                    tokio::time::interval(Duration::from_secs(sched.cfg.reconcile_secs));
                loop {
                    interval.tick().await;
                    sched.reconcile().await;
                }
            }
        });
    }

    /// Auslastung je Rechner für das Dashboard
    pub fn samples(&self, ts: i64) -> Vec<crate::dashboard::Sample> {
        let inner = self.lock();
        self.nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let slots = || inner.slots.iter().filter(move |(k, _)| k.node == i);
                crate::dashboard::Sample {
                    ts,
                    node: n.name.clone(),
                    budget_mb: inner.budget_mb[i],
                    used_mb: slots().map(|(_, s)| s.mb).sum(),
                    loaded: slots()
                        .filter(|(_, s)| s.state == SlotState::Loaded)
                        .count() as u64,
                    models: slots()
                        .filter(|(_, s)| s.state == SlotState::Loaded)
                        .map(|(k, _)| (k.engine.as_str(), k.model.clone()))
                        .collect(),
                    in_flight: slots().map(|(_, s)| u64::from(s.in_flight)).sum(),
                    waiting: inner
                        .waiting
                        .iter()
                        .filter(|(k, _)| k.node == i)
                        .map(|(_, n)| u64::from(*n))
                        .sum(),
                }
            })
            .collect()
    }

    /// Die geladenen Modelle je Rechner für das öffentliche Dashboard, mit ihrer Nutzung (siehe
    /// [`usage_state`]). Ohne Personen, Pins und Ereignisse; die Namen der Modelle in `hidden`
    /// (uncensored, als engine/modell) fehlen, ihr Speicher und ihre Nutzung bleiben sichtbar.
    pub fn live_models(&self, hidden: &[String]) -> Value {
        let inner = self.lock();
        let nodes: Vec<Value> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let mut models: Vec<(u64, Value)> = inner
                    .slots
                    .iter()
                    .filter(|(k, _)| k.node == i)
                    .map(|(k, s)| {
                        let waiting = inner.waiting.get(k).copied().unwrap_or(0);
                        let idle_secs = s.last_used.elapsed().as_secs();
                        let name = format!("{}/{}", k.engine.as_str(), k.model);
                        let model = (!hidden.contains(&name)).then(|| k.model.clone());
                        let usage = usage_state(s.state, s.in_flight, waiting, idle_secs);
                        (
                            s.mb,
                            json!({
                                "engine": k.engine.as_str(),
                                "model": model,
                                "mb": s.mb,
                                "usage": usage,
                                "idle_secs": idle_secs,
                                "in_flight": s.in_flight,
                                "waiting": waiting,
                            }),
                        )
                    })
                    .collect();
                models.sort_by_key(|(mb, _)| std::cmp::Reverse(*mb));
                json!({
                    "name": n.name,
                    "budget_mb": inner.budget_mb[i],
                    "used_mb": models.iter().map(|(mb, _)| mb).sum::<u64>(),
                    "in_pool": !inner.out_of_pool.contains_key(&i),
                    "models": models.into_iter().map(|(_, m)| m).collect::<Vec<_>>(),
                })
            })
            .collect();
        Value::Array(nodes)
    }

    /// Zustand für die Statusseite
    pub fn snapshot(&self) -> Value {
        let inner = self.lock();
        let nodes: Vec<Value> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let models: Vec<Value> = inner
                    .slots
                    .iter()
                    .filter(|(k, _)| k.node == i)
                    .map(|(k, s)| {
                        json!({
                            "engine": k.engine.as_str(),
                            "model": k.model,
                            "state": format!("{:?}", s.state).to_lowercase(),
                            "mb": s.mb,
                            "in_flight": s.in_flight,
                            "waiting": inner.waiting.get(k).copied().unwrap_or(0),
                            "loaded_secs": s.loaded_at.elapsed().as_secs(),
                            "idle_secs": s.last_used.elapsed().as_secs(),
                            "pinned": inner.pinned.contains(k),
                        })
                    })
                    .collect();
                let used: u64 = models.iter().filter_map(|m| m["mb"].as_u64()).sum();
                let mut pinned: Vec<String> = inner
                    .pinned
                    .iter()
                    .filter(|k| k.node == i)
                    .map(|k| format!("{}/{}", k.engine.as_str(), k.model))
                    .collect();
                pinned.sort();
                let issues: Vec<String> = Engine::ALL
                    .iter()
                    .flat_map(|e| Self::issues_of(&inner, i, *e).into_iter().map(move |m| format!("{}: {m}", e.as_str())))
                    .collect();
                let events: Vec<Value> = inner
                    .events
                    .iter()
                    .filter(|(node, _, _)| *node == i)
                    .rev()
                    .take(20)
                    .map(|(_, ts, m)| json!({ "ts": ts, "message": m }))
                    .collect();
                let mut suspended: Vec<String> = inner
                    .suspended
                    .iter()
                    .filter(|k| k.node == i)
                    .map(|k| format!("{}/{}", k.engine.as_str(), k.model))
                    .collect();
                suspended.sort();
                let pool = inner.out_of_pool.get(&i).map(|o| {
                    json!({ "reason": o.reason, "manual": o.manual, "since": o.since, "by": o.by, "until": o.until })
                });
                json!({
                    "name": n.name,
                    "out_of_pool": pool,
                    "suspended_pins": suspended,
                    "budget_mb": inner.budget_mb[i],
                    "used_mb": used,
                    // Laut Agent tatsächlich frei; null ohne Agenten
                    "free_mb": inner.memory.get(&i).map(|m| m.free_mb),
                    // Die Karten laut Agent, für die Anzeige je Karte
                    "gpus": inner.memory.get(&i).map(|m| m.gpus.clone()).unwrap_or_default(),
                    "models": models,
                    "pinned": pinned,
                    "issues": issues,
                    "events": events,
                })
            })
            .collect();
        json!({ "nodes": nodes })
    }

    fn audit(&self, action: &str, detail: &str) {
        if let Err(e) = self.db.audit("scheduler", action, detail) {
            tracing::warn!("{}", crate::l!("Audit-Log: {e:#}", "audit log: {e:#}"));
        }
    }
}

/// Wie lange eine Anfrage im Scheduler gewartet hat, nach Ursache getrennt
#[derive(Clone, Copy, Default)]
pub struct Waited {
    /// Das Modell wurde geladen, samt Entladen der Verdrängten
    pub loading: Duration,
    /// Kein Platz: belegte Modelle mussten erst fertig werden oder ihre Mindestverweildauer
    /// abwarten, oder der Speicher des Rechners war noch unbekannt
    pub queued: Duration,
}

/// So lange nach der letzten Anfrage zeigt das öffentliche Dashboard ein Modell als kürzlich
/// genutzt. Wer im Chat liest und die nächste Frage tippt, braucht oft mehrere Minuten; so lange
/// soll niemand sein Modell für frei halten. Länger als die Mindestverweildauer (120 s).
pub const RECENT_SECS: u64 = 300;

/// Die Nutzung eines geladenen Modells für das öffentliche Dashboard:
/// `busy` mit laufenden oder wartenden Anfragen, `loading` und `unloading` beim Laden und
/// Entladen, `recent` innerhalb von [`RECENT_SECS`] nach der letzten Anfrage, sonst `idle`.
fn usage_state(state: SlotState, in_flight: u32, waiting: u32, idle_secs: u64) -> &'static str {
    match state {
        SlotState::Loading => "loading",
        SlotState::Unloading => "unloading",
        SlotState::Loaded if in_flight > 0 || waiting > 0 => "busy",
        SlotState::Loaded if idle_secs < RECENT_SECS => "recent",
        SlotState::Loaded => "idle",
    }
}

/// Hält ein Modell geladen, solange eine Anfrage läuft.
pub struct Guard {
    sched: Arc<Scheduler>,
    key: ModelKey,
    pub waited: Waited,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(slot) = self.sched.lock().slots.get_mut(&self.key) {
            slot.in_flight = slot.in_flight.saturating_sub(1);
            slot.last_used = Instant::now();
        }
        self.sched.notify.notify_waiters();
    }
}

/// Beendet den Ladeversuch eines Pins, auch wenn sein Task vorzeitig endet; sonst bekäme der
/// Pin nie wieder einen
struct PinLoading {
    sched: Arc<Scheduler>,
    key: ModelKey,
}

impl Drop for PinLoading {
    fn drop(&mut self) {
        self.sched.lock().pin_loading.remove(&self.key);
    }
}

struct WaitingGuard {
    sched: Arc<Scheduler>,
    key: ModelKey,
}

impl WaitingGuard {
    fn new(sched: Arc<Scheduler>, key: ModelKey) -> Self {
        *sched.lock().waiting.entry(key.clone()).or_default() += 1;
        Self { sched, key }
    }
}

impl Drop for WaitingGuard {
    fn drop(&mut self) {
        let mut inner = self.sched.lock();
        if let Some(n) = inner.waiting.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                inner.waiting.remove(&self.key);
            }
        }
    }
}

/// Ein Modell, das verdrängt werden könnte
#[derive(Clone, Debug)]
struct Victim {
    mb: u64,
    /// Karten, auf denen es sicher liegt (vLLM mit eigenen Karten); `None`, wenn die Engine
    /// selbst verteilt (Ollama, llama.cpp) oder die Karten unbekannt sind
    cards: Option<Vec<u32>>,
}

impl Victim {
    /// Was das Verdrängen auf einer Karte frei macht. Bei unbekannter Lage wird angenommen,
    /// dass es dort liegt; ob das stimmt, prüft der Proxy vor dem Laden noch einmal beim Agenten.
    fn frees_on(&self, card: u32) -> u64 {
        match &self.cards {
            Some(cards) if cards.contains(&card) => self.mb / cards.len() as u64,
            Some(_) => 0,
            None => self.mb,
        }
    }
}

/// Wählt in der gegebenen Reihenfolge die Modelle, deren Verdrängen `missing` MB auf dem Rechner
/// und auf jeder Karte aus `card_missing` frei macht. Übersprungen werden solche, die dafür nichts
/// bringen. `None`, wenn selbst alle nicht reichen.
fn pick_victims(
    candidates: &[Victim],
    missing: u64,
    mut card_missing: BTreeMap<u32, u64>,
) -> Option<Vec<usize>> {
    let mut picked = Vec::new();
    let mut freed = 0;
    for (i, v) in candidates.iter().enumerate() {
        let cards_short = card_missing.values().any(|m| *m > 0);
        if freed >= missing && !cards_short {
            break;
        }
        let helps_cards = card_missing
            .iter()
            .any(|(card, m)| *m > 0 && v.frees_on(*card) > 0);
        if freed >= missing && !helps_cards {
            continue;
        }
        picked.push(i);
        freed += v.mb;
        for (card, m) in card_missing.iter_mut() {
            *m = m.saturating_sub(v.frees_on(*card));
        }
    }
    (freed >= missing && card_missing.values().all(|m| *m == 0)).then_some(picked)
}

/// Was einer Instanz auf ihren Karten fehlt: Ihr Bedarf verteilt sich gleichmäßig auf die
/// Karten; frei ist, was der Agent als frei meldet, abzüglich des Teils anderer Instanzen, die
/// dort gerade laden. Karten, die der Agent nicht meldet, lassen sich nicht prüfen.
fn card_shortfall(
    cards: &[u32],
    need: u64,
    gpus: &[engines::GpuMemory],
    loading: &[(Vec<u32>, u64)],
) -> BTreeMap<u32, u64> {
    let mut out = BTreeMap::new();
    if cards.is_empty() {
        return out;
    }
    let share = need.div_ceil(cards.len() as u64);
    for card in cards {
        let Some(g) = gpus.iter().find(|g| g.index == *card) else {
            continue;
        };
        let pending: u64 = loading
            .iter()
            .filter(|(cs, _)| cs.contains(card))
            .map(|(cs, mb)| mb / cs.len() as u64)
            .sum();
        let free = g.total_mb.saturating_sub(g.used_mb).saturating_sub(pending);
        let missing = share.saturating_sub(free);
        if missing > 0 {
            out.insert(*card, missing);
        }
    }
    out
}

/// Wie viel Platz fehlt, damit ein Modell geladen werden kann: gemessen am Budget und, sofern
/// der Agent ihn meldet, am tatsächlich freien Speicher. Ist der Rechner leer, wird auch ein zu
/// groß geschätztes Modell versucht, solange der freie Speicher reicht.
fn missing_mb(used: u64, need: u64, budget: u64, real_free: Option<u64>, min_free: u64) -> u64 {
    let over_budget = if used == 0 {
        0
    } else if need > budget {
        // Passt nur auf einen leeren Rechner (die Ausnahme oben): alles muss weichen. Mehr als
        // `used` zu verlangen hieße, auf etwas zu warten, das kein Verdrängen je freimacht.
        used
    } else {
        (used + need).saturating_sub(budget)
    };
    let over_real = real_free.map_or(0, |free| (need + min_free).saturating_sub(free));
    over_budget.max(over_real)
}

/// Rechnet eine Messung auf eine neue Angabe der Engine um
fn rescale_mb(measured: u64, old_reported: u64, new_reported: u64) -> u64 {
    if old_reported == 0 {
        return measured.max(new_reported);
    }
    (measured as f64 * new_reported as f64 / old_reported as f64).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_for_the_public_dashboard() {
        use SlotState::*;
        assert_eq!(usage_state(Loaded, 1, 0, 0), "busy");
        assert_eq!(usage_state(Loaded, 0, 2, 900), "busy", "Wartende zählen");
        assert_eq!(usage_state(Loaded, 0, 0, RECENT_SECS - 1), "recent");
        assert_eq!(usage_state(Loaded, 0, 0, RECENT_SECS), "idle");
        assert_eq!(usage_state(Loading, 0, 1, 0), "loading");
        assert_eq!(usage_state(Unloading, 0, 0, 900), "unloading");
    }

    fn vllm(mb: u64, cards: &[u32]) -> Victim {
        Victim {
            mb,
            cards: Some(cards.to_vec()),
        }
    }

    fn spread(mb: u64) -> Victim {
        Victim { mb, cards: None }
    }

    #[test]
    fn victims_without_cards_as_before() {
        // Wie bisher: der Reihe nach, bis der Rechner genug frei hat
        let c = [spread(5), spread(3), spread(4)];
        assert_eq!(pick_victims(&c, 7, BTreeMap::new()), Some(vec![0, 1]));
        assert_eq!(pick_victims(&c, 13, BTreeMap::new()), None);
    }

    #[test]
    fn victims_on_the_needed_card() {
        // Karte 1 fehlen 6 MB: die Instanz auf Karte 0 bringt nichts und bleibt
        let c = [vllm(8, &[0]), vllm(8, &[1])];
        assert_eq!(pick_victims(&c, 0, BTreeMap::from([(1, 6)])), Some(vec![1]));
        // Eine Instanz über zwei Karten macht auf jeder die Hälfte frei
        let c = [vllm(8, &[0, 1])];
        assert_eq!(
            pick_victims(&c, 0, BTreeMap::from([(0, 3), (1, 4)])),
            Some(vec![0])
        );
        assert_eq!(pick_victims(&c, 0, BTreeMap::from([(1, 5)])), None);
        // Ollama verteilt selbst: es könnte auf der Karte liegen und zählt deshalb
        assert_eq!(
            pick_victims(&[spread(5)], 0, BTreeMap::from([(1, 4)])),
            Some(vec![0])
        );
        // Rechner und Karte zugleich
        let c = [vllm(10, &[0]), vllm(2, &[1])];
        assert_eq!(
            pick_victims(&c, 10, BTreeMap::from([(1, 2)])),
            Some(vec![0, 1])
        );
    }

    #[test]
    fn timeout_names_the_cards_that_lack_memory() {
        let missing = BTreeMap::from([(0, 4000), (2, 1500)]);
        let text = SchedError::CardsFull("qwen".into(), missing).to_string();
        assert!(text.contains("qwen"), "{text}");
        assert!(
            text.contains(" 0 4000 MB") && text.contains(" 2 1500 MB"),
            "{text}"
        );
    }

    #[test]
    fn card_shortfall_per_card() {
        let gpu = |index, total_mb, used_mb| engines::GpuMemory {
            index,
            name: "RTX 3090".into(),
            total_mb,
            used_mb,
        };
        let gpus = [gpu(0, 24, 18), gpu(1, 24, 21)];
        // 10 MB auf zwei Karten: je 5; Karte 0 hat 6 frei, Karte 1 nur 3
        assert_eq!(
            card_shortfall(&[0, 1], 10, &gpus, &[]),
            BTreeMap::from([(1, 2)])
        );
        // Eine andere Instanz lädt gerade auf Karte 0 und belegt dort gleich 4
        assert_eq!(
            card_shortfall(&[0, 1], 10, &gpus, &[(vec![0], 4)]),
            BTreeMap::from([(0, 3), (1, 2)])
        );
        // Karten, die der Agent nicht meldet, lassen sich nicht prüfen; ohne Karten nichts
        assert!(card_shortfall(&[5], 10, &gpus, &[]).is_empty());
        assert!(card_shortfall(&[], 10, &gpus, &[]).is_empty());
        assert!(card_shortfall(&[0], 6, &gpus, &[]).is_empty());
    }

    #[test]
    fn missing_without_agent_follows_budget() {
        assert_eq!(missing_mb(20_000, 10_000, 40_000, None, 4000), 0);
        assert_eq!(missing_mb(35_000, 10_000, 40_000, None, 4000), 5000);
        // Leerer Rechner: auch zu groß Geschätztes wird versucht
        assert_eq!(missing_mb(0, 50_000, 40_000, None, 4000), 0);
        // Zu groß für das Budget, aber der Rechner ist belegt: alles verdrängen, dann laden
        assert_eq!(missing_mb(30_000, 50_000, 40_000, None, 4000), 30_000);
    }

    #[test]
    fn missing_respects_real_free_memory() {
        // Buchhaltung: Platz genug; tatsächlich (gemma belegt mehr als gemeldet) zu wenig frei
        assert_eq!(
            missing_mb(23_000, 21_000, 114_000, Some(20_000), 4000),
            5000
        );
        // Auch auf einem leeren Rechner, wenn andere Prozesse den Speicher belegen
        assert_eq!(missing_mb(0, 21_000, 114_000, Some(10_000), 4000), 15_000);
        assert_eq!(missing_mb(23_000, 21_000, 114_000, Some(60_000), 4000), 0);
    }

    #[test]
    fn rescale_keeps_ratio() {
        // gemma4:31b: gemessen 40 GB bei 28 GB laut Ollama; neu geladen mit größerem Kontext
        assert_eq!(rescale_mb(40_000, 28_000, 35_000), 50_000);
        assert_eq!(rescale_mb(40_000, 28_000, 14_000), 20_000);
        assert_eq!(rescale_mb(5000, 0, 7000), 7000);
    }

    #[test]
    fn events_keep_the_latest_hundred() {
        let mut inner = Inner::default();
        for i in 0..250 {
            inner.push_event(0, i.to_string());
        }
        assert_eq!(inner.events.len(), 100);
        assert_eq!(inner.events.front().unwrap().2, "150");
        assert_eq!(inner.events.back().unwrap().2, "249");
    }

    /// Eine nachgebaute DGX Spark: Agent mit einer vLLM-Instanz und Ollama unter derselben
    /// Adresse, auf Wunsch auch llama-server. Sie schreibt mit, was in welcher Reihenfolge
    /// geladen wurde und wie weit vLLM beim Laden von Ollama war.
    #[derive(Default)]
    struct Spark {
        /// Seit wann die Instanz startet; None: gestoppt
        vllm_since: Option<Instant>,
        /// So lange braucht ihr Start; None: wird nie bereit
        vllm_takes: Option<Duration>,
        /// Zustand, den der Agent statt des berechneten meldet (z. B. "stopping")
        vllm_state: Option<&'static str>,
        /// Karten der Instanz laut Agent
        vllm_gpus: Vec<u32>,
        /// Der Agent kann die Instanz nicht beenden
        vllm_stop_fails: bool,
        startup_timeout_secs: u64,
        ollama_loaded: bool,
        /// Größe des geladenen Modells laut /api/ps; None: 10000 MB
        ollama_size_mb: Option<u64>,
        /// Ollama hält das Modell nur befristet
        ollama_temporary: bool,
        /// Entladen meldet einen Fehler; mit `ollama_unload_still_unloads` ist das Modell
        /// trotzdem weg
        ollama_unload_fails: bool,
        ollama_unload_still_unloads: bool,
        /// keep_alive -1 für ein geladenes Modell scheitert
        ollama_keep_fails: bool,
        /// /api/tags und /api/ps antworten mit 500
        ollama_down: bool,
        /// Nur /api/ps antwortet mit 500
        ollama_ps_fails: bool,
        /// So lange braucht /api/ps
        ollama_ps_delay: Duration,
        /// Modelle von llama-server mit Status ("loaded", "unloaded")
        llama_models: Vec<(&'static str, &'static str)>,
        /// Antwort von /props; None: 404
        llama_props: Option<Value>,
        /// Speicher, den andere Prozesse belegen
        extra_used_mb: u64,
        /// Nur für so viele Abfragen des Speichers; None: immer
        extra_used_for: Option<u32>,
        /// Karten laut Agent: gesamt und belegt in MB
        gpus: Vec<(u64, u64)>,
        /// Speicher des Rechners laut Agent; None: 128000 MB
        total_mb: Option<u64>,
        log: Vec<String>,
    }

    impl Spark {
        fn vllm_state(&self) -> &'static str {
            if let Some(state) = self.vllm_state {
                return state;
            }
            match (self.vllm_since, self.vllm_takes) {
                (None, _) => "stopped",
                (Some(since), Some(takes)) if since.elapsed() >= takes => "running",
                _ => "starting",
            }
        }
    }

    type Shared = Arc<Mutex<Spark>>;

    async fn fake_spark(spark: Spark) -> (NodeConfig, Shared) {
        use axum::{
            Json, Router,
            extract::State,
            http::StatusCode,
            routing::{get, post},
        };
        type Reply = (StatusCode, Json<Value>);
        fn ok(v: Value) -> Reply {
            (StatusCode::OK, Json(v))
        }
        fn broken() -> Reply {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "kaputt" })),
            )
        }
        let shared: Shared = Arc::new(Mutex::new(spark));
        let app = Router::new()
            .route(
                "/v1/memory",
                get(|State(s): State<Shared>| async move {
                    let mut s = s.lock().unwrap();
                    // vLLM belegt seinen Speicher erst gegen Ende des Starts
                    let vllm = if s.vllm_state() == "running" {
                        100_000
                    } else {
                        0
                    };
                    let ollama = if s.ollama_loaded { 10_000 } else { 0 };
                    let extra = match s.extra_used_for {
                        Some(0) => 0,
                        Some(n) => {
                            s.extra_used_for = Some(n - 1);
                            s.extra_used_mb
                        }
                        None => s.extra_used_mb,
                    };
                    if extra > 0 {
                        s.log.push("memory full".into());
                    }
                    let gpus: Vec<Value> = s
                        .gpus
                        .iter()
                        .enumerate()
                        .map(|(i, (total, used))| {
                            json!({ "index": i, "name": "GPU", "total_mb": total, "used_mb": used })
                        })
                        .collect();
                    Json(json!({
                        "total_mb": s.total_mb.unwrap_or(128_000),
                        "used_mb": 2000 + vllm + ollama + extra,
                        "gpus": gpus,
                    }))
                }),
            )
            .route(
                "/v1/vllm",
                get(|State(s): State<Shared>| async move {
                    let s = s.lock().unwrap();
                    Json(json!([{
                        "name": "qwen", "port": 1, "memory_mb": 100_000,
                        "state": s.vllm_state(),
                        "startup_timeout_secs": s.startup_timeout_secs,
                        "gpus": s.vllm_gpus,
                    }]))
                }),
            )
            .route(
                "/v1/vllm/start",
                post(|State(s): State<Shared>| async move {
                    let mut s = s.lock().unwrap();
                    s.vllm_since = Some(Instant::now());
                    s.log.push("vllm start".into());
                    Json(json!({}))
                }),
            )
            .route(
                "/v1/vllm/stop",
                post(|State(s): State<Shared>| async move {
                    let mut s = s.lock().unwrap();
                    if s.vllm_stop_fails {
                        s.log.push("vllm stop failed".into());
                        return broken();
                    }
                    s.vllm_since = None;
                    s.log.push("vllm stop".into());
                    ok(json!({}))
                }),
            )
            .route(
                "/api/tags",
                get(|State(s): State<Shared>| async move {
                    if s.lock().unwrap().ollama_down {
                        return broken();
                    }
                    ok(json!({ "models": [{ "name": "gpt-oss:20b", "size": 8000u64 << 20 }] }))
                }),
            )
            .route(
                "/api/ps",
                get(|State(s): State<Shared>| async move {
                    let delay = s.lock().unwrap().ollama_ps_delay;
                    tokio::time::sleep(delay).await;
                    let s = s.lock().unwrap();
                    if s.ollama_down || s.ollama_ps_fails {
                        return broken();
                    }
                    let expires = if s.ollama_temporary {
                        "2030-01-01T00:00:00Z"
                    } else {
                        "2318-01-01T00:00:00Z"
                    };
                    let size = s.ollama_size_mb.unwrap_or(10_000);
                    let models: Vec<Value> = s
                        .ollama_loaded
                        .then(|| {
                            json!({ "name": "gpt-oss:20b", "size": size << 20,
                                    "expires_at": expires })
                        })
                        .into_iter()
                        .collect();
                    ok(json!({ "models": models }))
                }),
            )
            .route(
                "/api/generate",
                post(
                    |State(s): State<Shared>, Json(body): Json<Value>| async move {
                        let mut s = s.lock().unwrap();
                        if body["keep_alive"] == json!(0) {
                            if s.ollama_unload_fails {
                                if s.ollama_unload_still_unloads {
                                    s.ollama_loaded = false;
                                }
                                s.log.push("ollama unload failed".into());
                                return broken();
                            }
                            s.ollama_loaded = false;
                            s.log.push("ollama unload".into());
                        } else if !s.ollama_loaded {
                            let vllm = s.vllm_state();
                            s.log.push(format!("ollama load (vllm {vllm})"));
                            s.ollama_loaded = true;
                        } else {
                            // keep_alive -1 für ein schon geladenes Modell
                            s.log.push("ollama keep".into());
                            if s.ollama_keep_fails {
                                return broken();
                            }
                        }
                        ok(json!({}))
                    },
                ),
            )
            .route(
                "/models",
                get(|State(s): State<Shared>| async move {
                    let s = s.lock().unwrap();
                    let data: Vec<Value> = s
                        .llama_models
                        .iter()
                        .map(|(id, status)| json!({ "id": id, "status": { "value": status } }))
                        .collect();
                    Json(json!({ "data": data }))
                }),
            )
            .route(
                "/props",
                get(|State(s): State<Shared>| async move {
                    match &s.lock().unwrap().llama_props {
                        Some(props) => ok(props.clone()),
                        None => (StatusCode::NOT_FOUND, Json(json!({}))),
                    }
                }),
            )
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let node = NodeConfig {
            name: "spark".into(),
            memory_total_mb: None,
            memory_reserve_mb: 0,
            agent: Some(crate::config::AgentConfig {
                url: url.clone(),
                token: "t".into(),
            }),
            ollama: Some(crate::config::EngineConfig { url }),
            llamacpp: None,
            model_memory_mb: HashMap::new(),
        };
        (node, shared)
    }

    /// load_timeout_secs kürzer als jeder Start der vLLM-Instanz
    fn spark_scheduler(node: NodeConfig) -> Arc<Scheduler> {
        let cfg = SchedulerConfig {
            load_timeout_secs: 1,
            max_wait_secs: 60,
            ..Default::default()
        };
        Scheduler::new(vec![node], cfg, Arc::new(Db::open(":memory:").unwrap())).unwrap()
    }

    /// Kurze Fristen: Anfragen warten höchstens `max_wait_secs`, Modelle dürfen sofort weichen
    fn quick_scheduler(node: NodeConfig, max_wait_secs: u64) -> Arc<Scheduler> {
        let cfg = SchedulerConfig {
            load_timeout_secs: 1,
            max_wait_secs,
            min_resident_secs: 0,
            ..Default::default()
        };
        Scheduler::new(vec![node], cfg, Arc::new(Db::open(":memory:").unwrap())).unwrap()
    }

    async fn use_model(sched: &Arc<Scheduler>, engine: Engine, model: &str) -> Result<(), String> {
        let key = sched
            .locate(engine, model, false)
            .await
            .map_err(|e| e.to_string())?;
        sched
            .acquire(key, false)
            .await
            .map(drop)
            .map_err(|e| e.to_string())
    }

    fn log(spark: &Shared) -> Vec<String> {
        spark.lock().unwrap().log.clone()
    }

    fn key(engine: Engine, model: &str) -> ModelKey {
        ModelKey {
            node: 0,
            engine,
            model: model.into(),
        }
    }

    /// Modelle des ersten Rechners laut Statusseite: Name und Zustand
    fn models(sched: &Scheduler) -> Vec<(String, String)> {
        let snapshot = sched.snapshot();
        let mut models: Vec<(String, String)> = snapshot["nodes"][0]["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["model"].as_str().unwrap().to_string(),
                    m["state"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        models.sort();
        models
    }

    fn events(sched: &Scheduler) -> Vec<String> {
        sched.snapshot()["nodes"][0]["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["message"].as_str().unwrap().to_string())
            .collect()
    }

    fn audits(sched: &Scheduler) -> Vec<(String, String)> {
        sched
            .db
            .audit_log(100)
            .unwrap()
            .into_iter()
            .map(|(_, _, action, detail)| (action, detail))
            .collect()
    }

    /// Wartet höchstens drei Sekunden, bis die Bedingung gilt
    async fn eventually(mut cond: impl FnMut() -> bool) -> bool {
        for _ in 0..60 {
            if cond() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        cond()
    }

    /// Schreibt die Logs des Scheduler mit. Die Tests laufen je auf einem eigenen Thread mit
    /// einer Laufzeit auf diesem Thread; die Aufzeichnung gilt deshalb nur für den eigenen Test.
    #[derive(Clone, Default)]
    struct Logs(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Logs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Logs {
        /// Ob eine Meldung in einer der beiden Sprachen geschrieben wurde
        fn has(&self, de: &str, en: &str) -> bool {
            let text = String::from_utf8_lossy(&self.0.lock().unwrap()).to_string();
            text.contains(de) || text.contains(en)
        }
    }

    fn capture_logs() -> (Logs, tracing::subscriber::DefaultGuard) {
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("omega_proxy=debug"))
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        (logs, tracing::subscriber::set_default(subscriber))
    }

    #[tokio::test]
    async fn ollama_waits_for_a_vllm_start_longer_than_load_timeout() {
        // So ging die Spark zweimal unter: Der erste Start von Qwen dauerte länger als
        // load_timeout_secs, der Proxy gab die Lade-Sperre frei, und gpt-oss lud daneben.
        let (node, spark) = fake_spark(Spark {
            vllm_takes: Some(Duration::from_secs(3)),
            startup_timeout_secs: 10,
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        let qwen = {
            let sched = sched.clone();
            tokio::spawn(async move { use_model(&sched, Engine::Vllm, "qwen").await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        qwen.await.unwrap().unwrap();
        assert_eq!(log(&spark), ["vllm start", "ollama load (vllm running)"]);
    }

    #[tokio::test]
    async fn failed_start_is_stopped_before_the_next_load() {
        // Gibt der Proxy auf, muss die Instanz beendet sein, bevor ein anderes Modell lädt
        let (logs, _guard) = capture_logs();
        let (node, spark) = fake_spark(Spark {
            vllm_takes: None,
            startup_timeout_secs: 1,
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        let qwen = {
            let sched = sched.clone();
            tokio::spawn(async move { use_model(&sched, Engine::Vllm, "qwen").await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        assert!(qwen.await.unwrap().is_err());
        assert_eq!(
            log(&spark),
            ["vllm start", "vllm stop", "ollama load (vllm stopped)"]
        );
        assert!(logs.has("Laden von qwen abgebrochen", "loading qwen aborted"));
    }

    #[tokio::test]
    async fn ollama_waits_for_a_start_the_proxy_only_adopted() {
        // Die Instanz startete schon, bevor der Proxy sie kannte (etwa bei seinem Neustart):
        // Niemand hält dafür die Lade-Sperre, trotzdem darf daneben nichts laden.
        let (logs, _guard) = capture_logs();
        let (node, spark) = fake_spark(Spark {
            vllm_since: Some(Instant::now()),
            vllm_takes: Some(Duration::from_secs(3)),
            startup_timeout_secs: 10,
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        sched.reconcile().await;
        let reconciler = {
            let sched = sched.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    sched.reconcile().await;
                }
            })
        };
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        reconciler.abort();
        assert_eq!(log(&spark), ["ollama load (vllm running)"]);
        assert!(logs.has(
            "gpt-oss:20b wartet, bis qwen (vllm) fertig geladen ist",
            "gpt-oss:20b waits until qwen (vllm) has finished loading"
        ));
        assert!(logs.has("qwen ist jetzt bereit", "qwen is ready now"));
    }

    #[test]
    fn configured_memory_is_the_budget_without_asking_an_agent() {
        let (logs, _guard) = capture_logs();
        let node = NodeConfig {
            name: "mac".into(),
            memory_total_mb: Some(64_000),
            memory_reserve_mb: 4000,
            agent: None,
            ollama: None,
            llamacpp: None,
            model_memory_mb: HashMap::new(),
        };
        let sched = spark_scheduler(node);
        assert_eq!(sched.budget(0), Some(60_000));
        assert!(logs.has("mac: 60000 MB", "mac: 60000 MB"));
    }

    #[tokio::test]
    async fn required_slots_without_catalog_or_known_memory() {
        let (node, _spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        // Ohne Katalog: ein Platz
        let report = sched.engine_report(0);
        assert!(
            report[0]
                .1
                .contains(&"OLLAMA_MAX_LOADED_MODELS=1".to_string())
        );
        // Katalog ohne bekannten Speicher: so viele, wie angeboten werden
        let models = ["a", "b", "c"].map(|m| {
            (
                m.to_string(),
                Available {
                    name: m.into(),
                    file_mb: None,
                    reserved_mb: None,
                    url: None,
                    gpus: Vec::new(),
                    startup_secs: None,
                },
            )
        });
        sched
            .lock()
            .catalog
            .insert((0, Engine::Ollama), HashMap::from(models));
        assert_eq!(sched.required_slots(0, Engine::Ollama), 3);
    }

    #[tokio::test]
    async fn card_check_counts_instances_loading_on_the_same_cards() {
        let (node, _spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        let instance = |gpus: Vec<u32>| Available {
            name: String::new(),
            file_mb: None,
            reserved_mb: Some(20_000),
            url: None,
            gpus,
            startup_secs: None,
        };
        let (a, b) = (key(Engine::Vllm, "a"), key(Engine::Vllm, "b"));
        let mut inner = sched.lock();
        inner.catalog.insert(
            (0, Engine::Vllm),
            HashMap::from([
                ("a".to_string(), instance(vec![0])),
                ("b".to_string(), instance(vec![0])),
            ]),
        );
        let gpu = engines::GpuMemory {
            index: 0,
            name: "GPU".into(),
            total_mb: 80_000,
            used_mb: 30_000,
        };
        // Ohne Meldung des Agenten lässt sich nichts prüfen
        assert!(sched.card_missing(&inner, &b, 20_000).is_empty());
        inner.memory.insert(
            0,
            Memory {
                free_mb: 50_000,
                total_mb: 80_000,
                gpus: vec![gpu.clone()],
                at: Instant::now(),
            },
        );
        assert!(sched.card_missing(&inner, &b, 20_000).is_empty());
        // a lädt gerade auf Karte 0; der Agent zählt dessen 40 GB noch nicht
        let now = Instant::now();
        inner.slots.insert(
            a,
            Slot {
                state: SlotState::Loading,
                mb: 40_000,
                reported_mb: None,
                in_flight: 0,
                loaded_at: now,
                last_used: now,
                adopted: false,
            },
        );
        assert_eq!(
            sched.card_missing(&inner, &b, 20_000),
            BTreeMap::from([(0, 10_000)])
        );
        // Eine veraltete Meldung zählt nicht
        inner.memory.get_mut(&0).unwrap().at = now - MEMORY_MAX_AGE - Duration::from_secs(1);
        assert!(sched.card_missing(&inner, &b, 20_000).is_empty());
    }

    #[tokio::test]
    async fn node_taken_out_by_hand_refuses_requests_and_unloads() {
        let (logs, _guard) = capture_logs();
        let (node, spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        // Ohne Grund: der Grund nennt, wer ihn herausgenommen hat
        sched.db.pool_out("alice", "spark", "").unwrap();
        sched.apply_schedule().await;
        assert!(sched.is_out_of_pool(0));
        let pool = &sched.snapshot()["nodes"][0]["out_of_pool"];
        assert_eq!(pool["manual"], json!(true));
        assert!(pool["reason"].as_str().unwrap().contains("alice"), "{pool}");
        // Das ungenutzte Modell wird entladen
        assert!(eventually(|| log(&spark).contains(&"ollama unload".to_string())).await);
        assert!(eventually(|| models(&sched).is_empty()).await);
        // Eine Anfrage, die den Rechner schon gewählt hat, erfährt den Grund
        let err = sched
            .acquire(key(Engine::Ollama, "gpt-oss:20b"), false)
            .await
            .err()
            .unwrap();
        match err {
            SchedError::OutOfPool(m) => assert!(m.contains("alice") && m.contains("spark"), "{m}"),
            other => panic!("{other}"),
        }
        assert!(matches!(
            sched.locate(Engine::Ollama, "gpt-oss:20b", false).await,
            Err(SchedError::OutOfPool(_))
        ));
        // Von Hand zurück: kein Audit-Eintrag zur Wartung. Ein Eintrag für einen Rechner, den es
        // nicht (mehr) gibt, ändert nichts.
        sched.db.pool_in("alice", "spark").unwrap();
        sched.db.pool_out("alice", "alt", "").unwrap();
        sched.apply_schedule().await;
        assert!(!sched.is_out_of_pool(0));
        assert!(sched.lock().out_of_pool.is_empty());
        assert!(logs.has("spark: wieder im Pool", "spark: back in the pool"));
        assert!(
            !audits(&sched)
                .iter()
                .any(|(a, _)| a.starts_with("maintenance"))
        );
    }

    fn entry(kind: Kind) -> Entry {
        Entry {
            id: 0,
            kind,
            time: Default::default(),
            note: String::new(),
            created_by: None,
        }
    }

    #[tokio::test]
    async fn maintenance_takes_the_node_out_and_back_with_audit() {
        let (node, _spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        let id = sched
            .db
            .add_schedule(
                "alice",
                &entry(Kind::Maintenance {
                    node: "spark".into(),
                }),
            )
            .unwrap();
        sched.apply_schedule().await;
        let pool = &sched.snapshot()["nodes"][0]["out_of_pool"];
        assert_eq!(pool["manual"], json!(false));
        assert_eq!(
            pool["reason"].as_str().unwrap(),
            crate::tr!("pool.reason_maintenance")
        );
        assert!(audits(&sched).iter().any(|(a, _)| a == "maintenance.start"));
        sched.db.remove_schedule("alice", id).unwrap();
        sched.apply_schedule().await;
        assert!(!sched.is_out_of_pool(0));
        assert!(audits(&sched).iter().any(|(a, _)| a == "maintenance.end"));
    }

    #[tokio::test]
    async fn unreadable_schedule_keeps_the_last_state() {
        let (logs, _guard) = capture_logs();
        let (node, _spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        sched
            .db
            .add_schedule(
                "alice",
                &entry(Kind::Maintenance {
                    node: "spark".into(),
                }),
            )
            .unwrap();
        sched.apply_schedule().await;
        assert!(sched.is_out_of_pool(0));
        sched
            .db
            .conn()
            .execute_batch("DROP TABLE schedule")
            .unwrap();
        sched.apply_schedule().await;
        assert!(sched.is_out_of_pool(0));
        assert!(logs.has("Zeitplan nicht lesbar", "schedule not readable"));
    }

    #[tokio::test]
    async fn unreadable_pool_list_still_applies_maintenance() {
        let (logs, _guard) = capture_logs();
        let (node, _spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        sched
            .db
            .add_schedule(
                "alice",
                &entry(Kind::Maintenance {
                    node: "spark".into(),
                }),
            )
            .unwrap();
        sched
            .db
            .conn()
            .execute_batch("DROP TABLE pool_out")
            .unwrap();
        sched.apply_schedule().await;
        assert!(sched.is_out_of_pool(0));
        assert!(logs.has("Pool nicht lesbar", "pool not readable"));
    }

    #[tokio::test]
    async fn pin_on_an_unknown_node_is_ignored() {
        let (logs, _guard) = capture_logs();
        let (node, _spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        sched
            .db
            .add_schedule(
                "alice",
                &entry(Kind::Pin {
                    node: "nirgendwo".into(),
                    engine: "ollama".into(),
                    model: "gpt-oss:20b".into(),
                }),
            )
            .unwrap();
        sched.apply_schedule().await;
        assert!(sched.lock().pinned.is_empty());
        assert!(sched.lock().pin_loading.is_empty());
        assert!(logs.has("auf nirgendwo unbekannt", "unknown on nirgendwo"));
    }

    #[tokio::test]
    async fn pin_without_known_memory_is_not_loaded_and_audited() {
        let (logs, _guard) = capture_logs();
        // Kein Agent erreichbar: Der Speicher bleibt unbekannt, nichts wird geladen
        let url = "http://127.0.0.1:1".to_string();
        let node = NodeConfig {
            name: "spark".into(),
            memory_total_mb: None,
            memory_reserve_mb: 0,
            agent: Some(crate::config::AgentConfig {
                url: url.clone(),
                token: "t".into(),
            }),
            ollama: Some(crate::config::EngineConfig { url }),
            llamacpp: None,
            model_memory_mb: HashMap::new(),
        };
        let sched = quick_scheduler(node, 1);
        sched.reconcile().await;
        assert_eq!(sched.budget(0), None);
        assert!(logs.has("Agent nicht erreichbar", "agent not reachable"));
        let id = sched
            .db
            .add_schedule(
                "alice",
                &entry(Kind::Pin {
                    node: "spark".into(),
                    engine: "ollama".into(),
                    model: "gpt-oss:20b".into(),
                }),
            )
            .unwrap();
        sched.apply_schedule().await;
        assert!(
            sched
                .lock()
                .pinned
                .contains(&key(Engine::Ollama, "gpt-oss:20b"))
        );
        assert!(logs.has("ist jetzt gepinnt", "is pinned now"));
        assert!(eventually(|| audits(&sched).iter().any(|(a, _)| a == "pin.load_failed")).await);
        assert!(models(&sched).is_empty());
        // Der Versuch ist beendet; der nächste kommt erst nach der Pause
        assert!(sched.lock().pin_loading.is_empty());
        assert!(logs.has(
            "Speicher beim Agenten nicht abrufbar",
            "memory not available from the agent"
        ));
        sched.db.remove_schedule("alice", id).unwrap();
        sched.apply_schedule().await;
        assert!(sched.lock().pinned.is_empty());
        assert!(logs.has("ist nicht mehr gepinnt", "is no longer pinned"));
    }

    #[tokio::test]
    async fn failed_unload_keeps_the_victim_and_the_request_times_out() {
        let (logs, _guard) = capture_logs();
        let (mut node, spark) = fake_spark(Spark::default()).await;
        // 108 GB Budget: gpt-oss und qwen passen nicht zusammen
        node.memory_reserve_mb = 20_000;
        let sched = quick_scheduler(node, 2);
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        spark.lock().unwrap().ollama_unload_fails = true;
        let err = use_model(&sched, Engine::Vllm, "qwen").await.unwrap_err();
        assert!(err.contains("qwen"), "{err}");
        let log = log(&spark);
        assert!(log.contains(&"ollama unload failed".to_string()), "{log:?}");
        assert!(!log.contains(&"vllm start".to_string()), "{log:?}");
        // gpt-oss bleibt geladen und bedient weiter; qwen hat keine Reservierung mehr
        assert_eq!(models(&sched), [("gpt-oss:20b".into(), "loaded".into())]);
        assert!(logs.has(
            "Entladen von gpt-oss:20b gescheitert",
            "unloading gpt-oss:20b failed"
        ));
    }

    #[tokio::test]
    async fn unload_error_after_the_model_is_gone_counts_as_unloaded() {
        let (logs, _guard) = capture_logs();
        let (mut node, spark) = fake_spark(Spark {
            vllm_takes: Some(Duration::ZERO),
            startup_timeout_secs: 10,
            ..Default::default()
        })
        .await;
        node.memory_reserve_mb = 20_000;
        let sched = quick_scheduler(node, 5);
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        {
            let mut s = spark.lock().unwrap();
            s.ollama_unload_fails = true;
            s.ollama_unload_still_unloads = true;
        }
        use_model(&sched, Engine::Vllm, "qwen").await.unwrap();
        assert_eq!(
            log(&spark),
            [
                "ollama load (vllm stopped)",
                "ollama unload failed",
                "vllm start"
            ]
        );
        assert_eq!(models(&sched), [("qwen".into(), "loaded".into())]);
        assert!(logs.has("trotz Fehler entladen", "unloaded despite an error"));
    }

    #[tokio::test]
    async fn load_waits_until_the_agent_reports_enough_free_memory() {
        let (node, spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        sched.reconcile().await;
        // Nach der letzten Abfrage des Abgleichs belegt etwas anderes kurz fast alles; die
        // Planung kennt das noch nicht, die letzte Prüfung vor dem Laden schon
        {
            let mut s = spark.lock().unwrap();
            s.extra_used_mb = 120_000;
            s.extra_used_for = Some(2);
        }
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        assert_eq!(
            log(&spark),
            ["memory full", "memory full", "ollama load (vllm stopped)"]
        );
    }

    #[tokio::test]
    async fn load_refuses_when_the_agent_reports_too_little_free_memory() {
        let (logs, _guard) = capture_logs();
        let (node, spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        sched.reconcile().await;
        spark.lock().unwrap().extra_used_mb = 120_000;
        let key = sched
            .locate(Engine::Ollama, "gpt-oss:20b", false)
            .await
            .unwrap();
        let err = sched.acquire(key, false).await.err().unwrap();
        // 128000 − 2000 − 120000 frei; geschätzt 8000 MB × 1,2
        match err {
            SchedError::LoadFailed(m) => {
                assert!(m.contains("6000 MB") && m.contains("9600 MB"), "{m}")
            }
            other => panic!("{other}"),
        }
        assert!(!log(&spark).iter().any(|l| l.starts_with("ollama load")));
        assert!(models(&sched).is_empty());
        assert!(audits(&sched).iter().any(|(a, _)| a == "model.load_failed"));
        assert!(logs.has(
            "Laden von gpt-oss:20b gescheitert",
            "loading gpt-oss:20b failed"
        ));
    }

    #[tokio::test]
    async fn load_refuses_when_an_instance_card_lacks_memory() {
        let (node, spark) = fake_spark(Spark {
            vllm_gpus: vec![0, 1],
            gpus: vec![(80_000, 0), (80_000, 0)],
            startup_timeout_secs: 10,
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        sched.reconcile().await;
        // Nach der Abfrage des Abgleichs belegt etwas anderes Karte 1
        spark.lock().unwrap().gpus[1].1 = 45_000;
        let key = sched.locate(Engine::Vllm, "qwen", false).await.unwrap();
        let err = sched.acquire(key, false).await.err().unwrap();
        // 100 GB auf zwei Karten: je 50 GB; Karte 1 hat nur 35 GB frei
        match err {
            SchedError::LoadFailed(m) => assert!(
                m.contains("Karte 1: 35000 MB frei") && m.contains("50000 MB"),
                "{m}"
            ),
            other => panic!("{other}"),
        }
        assert!(!log(&spark).contains(&"vllm start".to_string()));
    }

    #[tokio::test]
    async fn request_times_out_naming_the_cards_that_lack_memory() {
        let (node, spark) = fake_spark(Spark {
            vllm_gpus: vec![0, 1],
            gpus: vec![(80_000, 0), (80_000, 45_000)],
            startup_timeout_secs: 10,
            ..Default::default()
        })
        .await;
        let sched = quick_scheduler(node, 1);
        let key = sched.locate(Engine::Vllm, "qwen", false).await.unwrap();
        match sched.acquire(key, false).await.err().unwrap() {
            SchedError::CardsFull(model, missing) => {
                assert_eq!(model, "qwen");
                assert_eq!(missing, BTreeMap::from([(1, 15_000)]));
            }
            other => panic!("{other}"),
        }
        assert!(log(&spark).is_empty());
        // Belegt, aber groß genug: kein Fehler in der Konfiguration
        assert!(!audits(&sched).iter().any(|(a, _)| a == "model.too_large"));
    }

    #[tokio::test]
    async fn model_larger_than_its_cards_is_audited_when_the_request_is_rejected() {
        let (node, spark) = fake_spark(Spark {
            vllm_gpus: vec![0, 1],
            gpus: vec![(40_000, 0), (40_000, 0)],
            startup_timeout_secs: 10,
            ..Default::default()
        })
        .await;
        let sched = quick_scheduler(node, 1);
        let key = sched.locate(Engine::Vllm, "qwen", false).await.unwrap();
        assert!(matches!(
            sched.acquire(key, false).await.err().unwrap(),
            SchedError::CardsFull(..)
        ));
        assert!(log(&spark).is_empty());
        // 100 GB auf zwei Karten: je 50 GB, jede hat nur 40 GB
        let audits = audits(&sched);
        let (_, detail) = audits
            .iter()
            .find(|(a, _)| a == "model.too_large")
            .expect("Audit-Eintrag fehlt");
        assert!(
            detail.contains("qwen")
                && detail.contains("50000 MB")
                && detail.contains("1 (40000 MB)"),
            "{detail}"
        );
    }

    #[tokio::test]
    async fn model_larger_than_the_machine_is_audited_when_the_request_is_rejected() {
        let (logs, _guard) = capture_logs();
        // 100 GB Bedarf und 4 GB min_free_mb auf einem Rechner mit 100 GB
        let (node, spark) = fake_spark(Spark {
            total_mb: Some(100_000),
            startup_timeout_secs: 10,
            ..Default::default()
        })
        .await;
        let sched = quick_scheduler(node, 1);
        let key = sched.locate(Engine::Vllm, "qwen", false).await.unwrap();
        assert!(matches!(
            sched.acquire(key, false).await.err().unwrap(),
            SchedError::Timeout(_)
        ));
        assert!(log(&spark).is_empty());
        let audits = audits(&sched);
        let (_, detail) = audits
            .iter()
            .find(|(a, _)| a == "model.too_large")
            .expect("Audit-Eintrag fehlt");
        assert!(
            detail.contains("min_free_mb 4000 MB") && detail.contains("100000 MB"),
            "{detail}"
        );
        assert!(logs.has("Wartezeit abgelehnt", "rejected after waiting"));
    }

    #[tokio::test]
    async fn start_that_cannot_be_aborted_is_logged_and_released() {
        let (logs, _guard) = capture_logs();
        let (node, spark) = fake_spark(Spark {
            vllm_takes: None,
            startup_timeout_secs: 1,
            vllm_stop_fails: true,
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        assert!(use_model(&sched, Engine::Vllm, "qwen").await.is_err());
        assert_eq!(log(&spark), ["vllm start", "vllm stop failed"]);
        // Der Slot ist frei; der Abgleich übernimmt die weiter startende Instanz
        assert!(models(&sched).is_empty());
        assert!(logs.has(
            "Laden von qwen ließ sich nicht abbrechen",
            "loading qwen could not be aborted"
        ));
        sched.reconcile().await;
        assert_eq!(models(&sched), [("qwen".into(), "loading".into())]);
    }

    #[tokio::test]
    async fn measurement_is_kept_when_the_database_cannot_store_it() {
        let (logs, _guard) = capture_logs();
        let (node, _spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        sched
            .db
            .conn()
            .execute_batch("DROP TABLE model_memory")
            .unwrap();
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        // Gemessen: 10 GB mehr belegt als vorher, statt geschätzter 9600 MB
        assert_eq!(sched.need_mb(0, Engine::Ollama, "gpt-oss:20b"), 10_000);
        assert!(logs.has("Messung nicht gespeichert", "measurement not stored"));
    }

    #[tokio::test]
    async fn broken_audit_log_does_not_stop_loading() {
        let (logs, _guard) = capture_logs();
        let (node, spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        sched
            .db
            .conn()
            .execute_batch("DROP TABLE audit_log")
            .unwrap();
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        assert_eq!(log(&spark), ["ollama load (vllm stopped)"]);
        assert!(logs.has("Audit-Log:", "audit log:"));
    }

    #[tokio::test]
    async fn concurrent_requests_share_one_load() {
        let (node, spark) = fake_spark(Spark {
            vllm_takes: Some(Duration::from_secs(1)),
            startup_timeout_secs: 10,
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        let request = || {
            let sched = sched.clone();
            tokio::spawn(async move { use_model(&sched, Engine::Vllm, "qwen").await })
        };
        let (a, b) = (request(), request());
        let waiting =
            |sched: &Scheduler| sched.snapshot()["nodes"][0]["models"][0]["waiting"].clone();
        assert!(eventually(|| waiting(&sched) == json!(2)).await);
        a.await.unwrap().unwrap();
        b.await.unwrap().unwrap();
        assert_eq!(waiting(&sched), json!(0));
        assert!(sched.lock().waiting.is_empty());
        assert_eq!(log(&spark), ["vllm start"]);
    }

    /// Die Spark mit llama-server unter derselben Adresse
    async fn spark_with_llama(spark: Spark) -> (NodeConfig, Shared) {
        let (mut node, shared) = fake_spark(spark).await;
        node.llamacpp = node.ollama.clone();
        (node, shared)
    }

    #[tokio::test]
    async fn models_the_engines_unload_by_themselves_are_reported() {
        let (logs, _guard) = capture_logs();
        let (node, spark) = spark_with_llama(Spark {
            vllm_since: Some(Instant::now()),
            vllm_takes: Some(Duration::ZERO),
            ollama_loaded: true,
            llama_models: vec![("gemma", "loaded")],
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        sched.reconcile().await;
        assert_eq!(
            models(&sched),
            [
                ("gemma".into(), "loaded".into()),
                ("gpt-oss:20b".into(), "loaded".into()),
                ("qwen".into(), "loaded".into()),
            ]
        );
        assert!(logs.has("gemma ist bereits geladen", "gemma is already loaded"));
        {
            let mut s = spark.lock().unwrap();
            s.vllm_since = None;
            s.ollama_loaded = false;
            s.llama_models = vec![("gemma", "unloaded")];
        }
        sched.reconcile().await;
        assert!(models(&sched).is_empty());
        let events = events(&sched);
        assert_eq!(events.len(), 3, "{events:?}");
        let has = |what: &str| events.iter().any(|e| e.contains(what));
        assert!(has("OLLAMA_MAX_LOADED_MODELS"), "{events:?}");
        assert!(has("--models-max"), "{events:?}");
        assert!(
            has("Instanz beendet") || has("instance ended"),
            "{events:?}"
        );
        // llama-server ohne /props: nichts zu beanstanden
        let report = sched.engine_report(0);
        assert!(
            report.iter().all(|(_, _, issues)| issues.is_empty()),
            "{report:?}"
        );
    }

    #[tokio::test]
    async fn llama_server_settings_are_checked() {
        let (node, _spark) = spark_with_llama(Spark {
            llama_models: vec![("gemma", "unloaded"), ("phi", "unloaded")],
            llama_props: Some(
                json!({ "role": "model", "models_autoload": true, "max_instances": 1 }),
            ),
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        sched.reconcile().await;
        let report = sched.engine_report(0);
        let (_, _, issues) = report
            .iter()
            .find(|(e, _, _)| *e == Engine::LlamaCpp)
            .unwrap();
        assert_eq!(issues.len(), 3, "{issues:?}");
        assert!(issues[0].contains("Router-Modus"));
        assert!(issues[1].contains("--no-models-autoload"));
        assert!(issues[2].contains("--models-max 1") && issues[2].contains("mindestens 2"));
    }

    #[tokio::test]
    async fn ollama_reload_with_other_settings_rescales_the_slot() {
        let (node, spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        let mb = |sched: &Scheduler| sched.snapshot()["nodes"][0]["models"][0]["mb"].clone();
        assert_eq!(mb(&sched), json!(10_000));
        // Ollama meldet nach einem Neuladen mit größerem Kontext anderthalbmal so viel
        spark.lock().unwrap().ollama_size_mb = Some(15_000);
        sched.reconcile().await;
        assert_eq!(mb(&sched), json!(15_000));
        let events = events(&sched);
        assert!(
            events
                .iter()
                .any(|e| e.contains("15000") && e.contains("10000")),
            "{events:?}"
        );
        // Kleine Schwankungen ändern nichts
        spark.lock().unwrap().ollama_size_mb = Some(15_100);
        sched.reconcile().await;
        assert_eq!(mb(&sched), json!(15_000));
    }

    #[tokio::test]
    async fn repeated_list_failures_clear_the_engine_models() {
        let (logs, _guard) = capture_logs();
        let (node, spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        spark.lock().unwrap().ollama_ps_fails = true;
        // Einzelne Fehler sind eher langsame Antworten
        for _ in 0..LIST_FAILURES_BEFORE_CLEAR - 1 {
            sched.reconcile().await;
            assert_eq!(models(&sched).len(), 1);
        }
        sched.reconcile().await;
        assert!(models(&sched).is_empty());
        assert!(logs.has(
            "geladene Modelle nicht abrufbar",
            "loaded models not available"
        ));
    }

    #[tokio::test]
    async fn unreachable_engine_drops_its_models_at_once() {
        let (logs, _guard) = capture_logs();
        let (node, spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        use_model(&sched, Engine::Ollama, "gpt-oss:20b")
            .await
            .unwrap();
        spark.lock().unwrap().ollama_down = true;
        sched.reconcile().await;
        assert!(models(&sched).is_empty());
        assert!(sched.reachable_nodes_with(Engine::Ollama).is_empty());
        assert!(sched.catalog_models(Engine::Ollama).is_empty());
        assert!(logs.has("Modellliste nicht abrufbar", "model list not available"));
    }

    #[tokio::test]
    async fn temporary_ollama_model_is_kept_only_outside_a_load() {
        let (logs, _guard) = capture_logs();
        let (node, spark) = fake_spark(Spark {
            ollama_loaded: true,
            ollama_temporary: true,
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        let ollama_issues = |sched: &Scheduler| sched.engine_report(0)[0].2.clone();
        // Während eines Ladevorgangs auf dem Rechner nicht: das verfälschte dessen Messung
        {
            let _loading = sched.load_locks[0].lock().await;
            sched.reconcile().await;
        }
        assert!(log(&spark).is_empty());
        assert!(ollama_issues(&sched).is_empty());
        // Scheitert das Zurücksetzen, ist nichts korrigiert
        spark.lock().unwrap().ollama_keep_fails = true;
        sched.reconcile().await;
        assert_eq!(log(&spark), ["ollama keep"]);
        assert!(ollama_issues(&sched).is_empty());
        assert!(logs.has(
            "keep_alive für gpt-oss:20b nicht zurückgesetzt",
            "keep_alive for gpt-oss:20b not reset"
        ));
        spark.lock().unwrap().ollama_keep_fails = false;
        sched.reconcile().await;
        let issues = ollama_issues(&sched);
        assert!(
            issues.len() == 1 && issues[0].contains("OLLAMA_KEEP_ALIVE=-1"),
            "{issues:?}"
        );
    }

    #[tokio::test]
    async fn adopted_instance_that_stops_is_unloading() {
        let (node, spark) = fake_spark(Spark {
            vllm_state: Some("stopping"),
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        // Schon beim Übernehmen im Stoppen
        sched.reconcile().await;
        assert_eq!(models(&sched), [("qwen".into(), "unloading".into())]);
        assert!(sched.lock().slots[&key(Engine::Vllm, "qwen")].adopted);
        // Übernommen beim Starten, dann gestoppt
        spark.lock().unwrap().vllm_state = None;
        sched.reconcile().await;
        assert!(models(&sched).is_empty());
        spark.lock().unwrap().vllm_since = Some(Instant::now());
        sched.reconcile().await;
        assert_eq!(models(&sched), [("qwen".into(), "loading".into())]);
        spark.lock().unwrap().vllm_state = Some("stopping");
        sched.reconcile().await;
        assert_eq!(models(&sched), [("qwen".into(), "unloading".into())]);
    }

    #[tokio::test]
    async fn adopted_start_that_never_finishes_is_given_up() {
        let (node, _spark) = fake_spark(Spark {
            vllm_since: Some(Instant::now()),
            vllm_takes: None,
            startup_timeout_secs: 1,
            ..Default::default()
        })
        .await;
        let sched = spark_scheduler(node);
        sched.reconcile().await;
        assert_eq!(models(&sched), [("qwen".into(), "loading".into())]);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        sched.reconcile().await;
        assert!(models(&sched).is_empty());
        let events = events(&sched);
        assert!(
            events
                .iter()
                .any(|e| e.contains("qwen") && (e.contains("über 1 s") || e.contains("over 1 s"))),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn list_from_before_a_slot_change_is_discarded() {
        let (logs, _guard) = capture_logs();
        let (node, spark) = fake_spark(Spark::default()).await;
        let sched = spark_scheduler(node);
        sched.reconcile().await;
        {
            let mut s = spark.lock().unwrap();
            s.ollama_loaded = true;
            s.ollama_ps_delay = Duration::from_millis(400);
        }
        let reconcile = {
            let sched = sched.clone();
            tokio::spawn(async move { sched.reconcile().await })
        };
        // Während die Liste unterwegs ist, ändert sich etwas an den Slots von Ollama
        tokio::time::sleep(Duration::from_millis(150)).await;
        sched.lock().touch(&key(Engine::Ollama, "gpt-oss:20b"));
        reconcile.await.unwrap();
        assert!(models(&sched).is_empty());
        assert!(logs.has("Liste verworfen", "list discarded"));
        // Die nächste Runde gleicht ab
        sched.reconcile().await;
        assert_eq!(models(&sched), [("gpt-oss:20b".into(), "loaded".into())]);
    }
}
