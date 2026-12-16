//! Daten für die Dashboards.
//!
//! Das öffentliche Dashboard zeigt nur die Auslastung über die Zeit: je Rechner belegten
//! Speicher, geladene Modelle, laufende und wartende Anfragen (in regelmäßigen Proben) und
//! systemweit Anfragen und Token je Stunde sowie je Tag über 30 Tage (Ansicht Nutzung).
//! Abgelaufene Monate halten die Monatsübersichten fest (siehe `months`).
//! Dazu kommt der Zeitplan in einer Lesefassung.
//! Personenbezogene Daten enthält nichts davon: bei einer exklusiven Nutzung nennt der Plan
//! weder Namen noch Anmerkung, nur wie viele Personen und Schlüssel zugelassen sind.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Local, NaiveDate, Timelike};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::{
    db::{Db, now},
    engines::{Engine, normalize_model},
    quota::{Counter, Period},
    schedule::{Kind, TimeSpec},
};

/// Eine Probe der Auslastung eines Rechners
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Sample {
    pub ts: i64,
    pub node: String,
    /// None, solange der Speicher des Rechners unbekannt ist
    pub budget_mb: Option<u64>,
    pub used_mb: u64,
    pub loaded: u64,
    pub in_flight: u64,
    pub waiting: u64,
    /// Die geladenen Modelle (Engine, Modell); nur gespeichert, nicht im öffentlichen Dashboard
    #[serde(skip)]
    pub models: Vec<(&'static str, String)>,
}

#[derive(Serialize)]
pub struct HourUsage {
    /// Beginn der Stunde
    pub hour: String,
    pub requests: u64,
    pub tokens: u64,
}

#[derive(Serialize, Deserialize)]
pub struct DayUsage {
    /// Beginn des Tages
    pub day: String,
    pub requests: u64,
    /// Token von Anfrage und Antwort
    pub tokens: u64,
    /// Davon die Token der Antworten
    pub completion_tokens: u64,
}

/// Eine Person in der Top-Liste der Seite Nutzung
#[derive(Serialize)]
pub struct TopUser {
    pub username: String,
    pub requests: u64,
    pub tokens: u64,
}

/// Die Top-Liste in beiden Rangfolgen
#[derive(Serialize)]
pub struct TopUsers {
    pub by_requests: Vec<TopUser>,
    pub by_tokens: Vec<TopUser>,
}

/// Wartezeiten in der Warteschlange des Schedulers über einen Zeitraum, in Millisekunden;
/// ohne gemessene Anfragen fehlen die Werte
#[derive(Serialize, Deserialize, Default)]
pub struct QueueWait {
    pub requests: u64,
    pub min_ms: Option<u64>,
    pub max_ms: Option<u64>,
    pub avg_ms: Option<f64>,
    pub median_ms: Option<f64>,
}

/// Eine Stunde in der Detailansicht der Seite Nutzung
#[derive(Serialize, Deserialize)]
pub struct HourCell {
    pub requests: u64,
    pub tokens: u64,
    /// Wartezeit insgesamt; fehlt, wenn in der Stunde keine Anfrage gemessen wurde
    pub wait: Option<QueueWait>,
}

/// Ein Tag in der Detailansicht: seine 24 Stunden, Mitternacht zuerst
#[derive(Serialize, Deserialize)]
pub struct DayHours {
    pub day: String,
    pub hours: Vec<HourCell>,
}

/// Der Anteil eines Modells an Ladezeit, Anfragen oder Token
#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct ModelShare {
    pub engine: String,
    pub model: String,
    pub value: u64,
}

/// Ladezeit, beantwortete Anfragen und generierte Token je Modell, größte zuerst
#[derive(Serialize, Deserialize)]
pub struct ModelShares {
    /// Sekunden, die das Modell geladen war, summiert über die Rechner
    pub loaded_secs: Vec<ModelShare>,
    pub requests: Vec<ModelShare>,
    pub tokens: Vec<ModelShare>,
}

/// Die Wartezeiten insgesamt und nach Ursache
#[derive(Serialize, Deserialize)]
pub struct QueueWaits {
    pub total: QueueWait,
    /// Warten, bis das Modell geladen war
    pub loading: QueueWait,
    /// Warten, bis andere Anfragen Platz gemacht hatten
    pub queued: QueueWait,
}

#[derive(Serialize)]
pub struct PublicDashboard {
    pub generated_at: i64,
    pub samples: Vec<Sample>,
    pub hourly: Vec<HourUsage>,
}

impl Db {
    /// Speichert die Proben; `secs` ist ihr Abstand und zählt für jedes geladene Modell als
    /// Ladezeit
    pub fn record_samples(&self, samples: &[Sample], secs: u64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for s in samples {
            tx.execute(
                "INSERT OR REPLACE INTO utilization (ts, node, budget_mb, used_mb, loaded, in_flight, waiting)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![s.ts, s.node, s.budget_mb, s.used_mb, s.loaded, s.in_flight, s.waiting],
            )?;
            for (engine, model) in &s.models {
                tx.execute(
                    "INSERT OR IGNORE INTO loaded_models (ts, node, engine, model, secs)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![s.ts, s.node, engine, model, secs],
                )?;
            }
        }
        Ok(tx.commit()?)
    }

    pub fn samples_since(&self, ts: i64) -> anyhow::Result<Vec<Sample>> {
        let conn = self.read();
        let mut stmt = conn.prepare(
            "SELECT ts, node, budget_mb, used_mb, loaded, in_flight, waiting FROM utilization
             WHERE ts >= ?1 ORDER BY ts, node",
        )?;
        let samples = stmt
            .query_map(params![ts], |r| {
                Ok(Sample {
                    ts: r.get(0)?,
                    node: r.get(1)?,
                    budget_mb: r.get(2)?,
                    used_mb: r.get(3)?,
                    loaded: r.get(4)?,
                    in_flight: r.get(5)?,
                    waiting: r.get(6)?,
                    models: Vec::new(),
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(samples)
    }

    /// Löscht Proben, die älter als `days` Tage sind.
    pub fn prune_samples(&self, days: u32) -> anyhow::Result<usize> {
        let cutoff = now() - i64::from(days) * 86_400;
        let conn = self.conn();
        conn.execute("DELETE FROM loaded_models WHERE ts < ?1", params![cutoff])?;
        Ok(conn.execute("DELETE FROM utilization WHERE ts < ?1", params![cutoff])?)
    }

    /// Ladezeit, beantwortete Anfragen und generierte Token je Modell der letzten `days` Tage,
    /// für die Seite Nutzung. Die Ladezeit summiert den Abstand der Proben, in denen das Modell
    /// geladen war; läuft ein Modell auf zwei Rechnern, zählt es doppelt.
    /// Anfragen und Token kommen aus den Anfrage-Metadaten und ihren Zusammenfassungen (siehe
    /// `rollup`): beantwortet heißt Status unter 400, generiert die Token der Antwort. Die
    /// Namen in den Anfragen werden wie im Scheduler normalisiert, damit ein Modell überall
    /// gleich heißt.
    pub fn model_shares(&self, days: u32) -> anyhow::Result<ModelShares> {
        self.model_shares_between(now() - i64::from(days) * 86_400, i64::MAX)
    }

    /// Wie `model_shares`, über die Zeit von `since` bis vor `until`
    pub fn model_shares_between(&self, since: i64, until: i64) -> anyhow::Result<ModelShares> {
        let conn = self.read();
        let query = |sql: &str| -> anyhow::Result<Vec<ModelShare>> {
            let rows: Vec<(String, String, u64)> = conn
                .prepare(sql)?
                .query_map(params![since, until], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<_, _>>()?;
            let mut merged: HashMap<(String, String), u64> = HashMap::new();
            for (engine, model, value) in rows {
                let model = match Engine::parse(&engine) {
                    Some(e) => normalize_model(e, &model),
                    None => model,
                };
                *merged.entry((engine, model)).or_default() += value;
            }
            let mut shares: Vec<ModelShare> = merged
                .into_iter()
                .filter(|(_, value)| *value > 0)
                .map(|((engine, model), value)| ModelShare {
                    engine,
                    model,
                    value,
                })
                .collect();
            shares.sort_by(|a, b| b.value.cmp(&a.value).then_with(|| a.model.cmp(&b.model)));
            Ok(shares)
        };
        Ok(ModelShares {
            loaded_secs: query(
                "SELECT engine, model, SUM(secs) FROM loaded_models WHERE ts >= ?1 AND ts < ?2 GROUP BY engine, model",
            )?,
            requests: query(
                "SELECT engine, model, COUNT(*) FROM usage
                 WHERE ts >= ?1 AND ts < ?2 AND model IS NOT NULL AND status < 400 GROUP BY engine, model
                 UNION ALL
                 SELECT engine, model, SUM(answered) FROM usage_summary
                 WHERE start >= ?1 AND start < ?2 AND model IS NOT NULL GROUP BY engine, model",
            )?,
            tokens: query(
                "SELECT engine, model, COALESCE(SUM(completion_tokens), 0) FROM usage
                 WHERE ts >= ?1 AND ts < ?2 AND model IS NOT NULL GROUP BY engine, model
                 UNION ALL
                 SELECT engine, model, SUM(completion_tokens) FROM usage_summary
                 WHERE start >= ?1 AND start < ?2 AND model IS NOT NULL GROUP BY engine, model",
            )?,
        })
    }

    /// Zähler des Systems ab dem Zeitraum `from` (z. B. "hour:2026-11-20T14"), nach Zeitraum;
    /// eine Abfrage statt einer je Stunde oder Tag
    fn system_counters(&self, from: &str) -> anyhow::Result<HashMap<String, Counter>> {
        let prefix = from.split_once(':').map_or("", |(p, _)| p);
        let conn = self.read();
        let mut stmt = conn.prepare(
            "SELECT period, requests, prompt_tokens, completion_tokens FROM usage_counters
             WHERE scope = 'system' AND scope_id = 0 AND user_id = 0
               AND period >= ?1 AND period LIKE ?2 || ':%'",
        )?;
        let rows = stmt
            .query_map(params![from, prefix], |r| {
                Ok((
                    r.get(0)?,
                    Counter {
                        requests: r.get(1)?,
                        prompt_tokens: r.get(2)?,
                        completion_tokens: r.get(3)?,
                    },
                ))
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Systemweite Anfragen und Token der letzten `hours` Stunden, älteste zuerst
    pub fn hourly_usage(&self, hours: u32, t: DateTime<Local>) -> anyhow::Result<Vec<HourUsage>> {
        let at = |h: u32| t - Duration::hours(i64::from(h));
        let counters = self.system_counters(&Period::Hour.key(at(hours.saturating_sub(1))))?;
        Ok((0..hours)
            .rev()
            .map(|h| {
                let at = at(h);
                let counter = counters
                    .get(&Period::Hour.key(at))
                    .copied()
                    .unwrap_or_default();
                HourUsage {
                    hour: at.format("%Y-%m-%dT%H:00").to_string(),
                    requests: counter.requests,
                    tokens: counter.tokens(),
                }
            })
            .collect())
    }

    /// Systemweite Anfragen und Token der letzten `days` Tage (heute einschließend),
    /// ältester Tag zuerst
    pub fn daily_usage(&self, days: u32, t: DateTime<Local>) -> anyhow::Result<Vec<DayUsage>> {
        let days = days.max(1);
        self.daily_usage_from((t - Duration::days(i64::from(days) - 1)).date_naive(), days)
    }

    /// Systemweite Anfragen und Token der `days` Tage ab `first`, ältester Tag zuerst
    pub fn daily_usage_from(&self, first: NaiveDate, days: u32) -> anyhow::Result<Vec<DayUsage>> {
        let key = |d: NaiveDate| d.format("day:%Y-%m-%d").to_string();
        let counters = self.system_counters(&key(first))?;
        Ok((0..days)
            .map(|d| {
                let day = first + Duration::days(i64::from(d));
                let counter = counters.get(&key(day)).copied().unwrap_or_default();
                DayUsage {
                    day: day.format("%Y-%m-%d").to_string(),
                    requests: counter.requests,
                    tokens: counter.tokens(),
                    completion_tokens: counter.completion_tokens,
                }
            })
            .collect())
    }

    /// Die `limit` Personen mit den meisten Anfragen und den meisten Token der letzten `days`
    /// Tage, für die Seite Nutzung. Gezählt wird aus den Anfrage-Metadaten und ihren
    /// Zusammenfassungen, nicht aus den Zählern: die laufen je Key und je Kontingent, aber nicht
    /// je Person. Keys ohne Inhaber sind keiner Person zugeordnet und fehlen. Wurden alte
    /// Metadaten gelöscht, fehlt der Zeitraum in der Zählung. Zusammengefasste Tage und Wochen
    /// zählen ganz, wenn sie im Zeitraum beginnen.
    pub fn top_users(&self, days: u32, limit: i64) -> anyhow::Result<TopUsers> {
        self.top_users_between(now() - i64::from(days) * 86_400, i64::MAX, limit)
    }

    /// Wie `top_users`, über die Zeit von `since` bis vor `until`
    pub fn top_users_between(
        &self,
        since: i64,
        until: i64,
        limit: i64,
    ) -> anyhow::Result<TopUsers> {
        let rank = |order: &str| -> anyhow::Result<Vec<TopUser>> {
            // order kommt nur aus diesem Programm ("requests" oder "tokens")
            let conn = self.read();
            let mut stmt = conn.prepare(&format!(
                "WITH r AS (
                     SELECT key_id, 1 AS requests,
                            COALESCE(prompt_tokens, 0) + COALESCE(completion_tokens, 0) AS tokens
                     FROM usage WHERE ts >= ?1 AND ts < ?2
                     UNION ALL
                     SELECT key_id, requests, prompt_tokens + completion_tokens
                     FROM usage_summary WHERE start >= ?1 AND start < ?2
                 )
                 SELECT u.username, SUM(r.requests) AS requests, SUM(r.tokens) AS tokens
                 FROM r
                 JOIN api_keys k ON k.id = r.key_id
                 JOIN users u ON u.id = k.user_id
                 GROUP BY u.id, u.username
                 ORDER BY {order} DESC, u.username
                 LIMIT ?3",
            ))?;
            let rows = stmt
                .query_map(params![since, until, limit], |r| {
                    Ok(TopUser {
                        username: r.get(0)?,
                        requests: r.get(1)?,
                        tokens: r.get(2)?,
                    })
                })?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        };
        Ok(TopUsers {
            by_requests: rank("requests")?,
            by_tokens: rank("tokens")?,
        })
    }

    /// Wartezeiten der Anfragen der letzten `days` Tage, für die Seite Nutzung: insgesamt über
    /// alle gemessenen Anfragen, die beiden Ursachen nur über die Anfragen, die tatsächlich
    /// darauf gewartet haben. Anfragen, die beim Warten aufgaben oder abgewiesen wurden, sind
    /// nicht gespeichert und fehlen ebenso wie ältere ohne Messung.
    pub fn queue_wait(&self, days: u32) -> anyhow::Result<QueueWaits> {
        self.queue_wait_between(now() - i64::from(days) * 86_400, i64::MAX)
    }

    /// Wie `queue_wait`, über die Zeit von `since` bis vor `until`
    pub fn queue_wait_between(&self, since: i64, until: i64) -> anyhow::Result<QueueWaits> {
        let mut all = Waits::default();
        for w in self.waits_between(since, until)?.values() {
            all.merge(w);
        }
        Ok(all.stats())
    }

    /// Die Wartezeiten von `since` bis vor `until` je Stunde (Beginn der Stunde): aus den
    /// Anfrage-Metadaten und den zusammengefassten Stunden. Zusammengefasste Stunden zählen
    /// ganz, wenn sie im Zeitraum beginnen.
    fn waits_between(&self, since: i64, until: i64) -> anyhow::Result<BTreeMap<i64, Waits>> {
        let conn = self.read();
        let mut hours: BTreeMap<i64, Waits> = BTreeMap::new();
        let rows: Vec<(i64, Option<u64>, Option<u64>)> = conn
            .prepare(
                "SELECT ts, wait_load_ms, wait_queue_ms FROM usage
                 WHERE ts >= ?1 AND ts < ?2
                   AND (wait_load_ms IS NOT NULL OR wait_queue_ms IS NOT NULL)",
            )?
            .query_map(params![since, until], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<_, _>>()?;
        for (ts, load, queue) in rows {
            hours.entry(hour_of(ts)).or_default().add(load, queue);
        }
        let stored: Vec<(i64, String)> = conn
            .prepare("SELECT hour, data FROM usage_waits WHERE hour >= ?1 AND hour < ?2")?
            .query_map(params![since, until], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (hour, data) in stored {
            hours
                .entry(hour)
                .or_default()
                .merge(&serde_json::from_str(&data)?);
        }
        Ok(hours)
    }

    /// Anfragen, Token und Wartezeit je Stunde der letzten `days` Tage (heute einschließend),
    /// ältester Tag zuerst, für die Detailansicht der Seite Nutzung
    pub fn hourly_detail(&self, days: u32, t: DateTime<Local>) -> anyhow::Result<Vec<DayHours>> {
        let days = days.max(1);
        self.hourly_detail_from((t - Duration::days(i64::from(days) - 1)).date_naive(), days)
    }

    /// Anfragen, Token und Wartezeit je Stunde der `days` Tage ab `first`, ältester Tag zuerst.
    /// Anfragen und Token kommen aus den Stundenzählern des Systems, wie in der einfachen
    /// Ansicht; die Wartezeiten aus den Anfrage-Metadaten und den zusammengefassten Stunden.
    /// Bei der Zeitumstellung fallen die doppelte Stunde in eine zusammen, die übersprungene
    /// bleibt leer.
    pub fn hourly_detail_from(&self, first: NaiveDate, days: u32) -> anyhow::Result<Vec<DayHours>> {
        let end = first + Duration::days(i64::from(days));
        let mut grid: Vec<DayHours> = (0..days)
            .map(|d| DayHours {
                day: (first + Duration::days(i64::from(d)))
                    .format("%Y-%m-%d")
                    .to_string(),
                hours: (0..24)
                    .map(|_| HourCell {
                        requests: 0,
                        tokens: 0,
                        wait: None,
                    })
                    .collect(),
            })
            .collect();
        // Zelle zu Tag und Stunde, falls im Zeitraum
        let index = |day: &str, hour: usize| -> Option<(usize, usize)> {
            let d = NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
            let i = usize::try_from((d - first).num_days()).ok()?;
            (i < grid.len() && hour < 24).then_some((i, hour))
        };

        let conn = self.read();
        let counters: Vec<(String, u64, u64)> = conn
            .prepare(
                "SELECT period, requests, prompt_tokens + completion_tokens FROM usage_counters
                 WHERE scope = 'system' AND period >= ?1 AND period < ?2 AND period LIKE 'hour:%'",
            )?
            .query_map(
                params![
                    first.format("hour:%Y-%m-%d").to_string(),
                    end.format("hour:%Y-%m-%d").to_string()
                ],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?
            .collect::<Result<_, _>>()?;
        let mut cells = Vec::new();
        for (period, requests, tokens) in counters {
            // "hour:2026-11-20T14"
            let (Some(day), Some(hour)) = (period.get(5..15), period.get(16..18)) else {
                continue;
            };
            if let Some(at) = hour.parse().ok().and_then(|h| index(day, h)) {
                cells.push((at, requests, tokens));
            }
        }

        drop(conn);

        // Wartezeiten je Stunde; bei der Zeitumstellung fallen zwei Stunden in eine Zelle
        let mut waits: Vec<Vec<Hist>> = vec![vec![Hist::default(); 24]; grid.len()];
        for (hour, w) in self.waits_between(midnight(first), midnight(end))? {
            let Some(at) = DateTime::from_timestamp(hour, 0).map(|d| d.with_timezone(&Local))
            else {
                continue;
            };
            let day = at.format("%Y-%m-%d").to_string();
            if let Some((d, h)) = index(&day, at.hour() as usize) {
                waits[d][h].merge(&w.total);
            }
        }

        for ((d, h), requests, tokens) in cells {
            let cell = &mut grid[d].hours[h];
            cell.requests += requests;
            cell.tokens += tokens;
        }
        for (d, day) in waits.iter().enumerate() {
            for (h, hist) in day.iter().enumerate() {
                grid[d].hours[h].wait = hist.stats();
            }
        }
        Ok(grid)
    }

    /// Die letzten 24 Stunden
    pub fn public_dashboard(&self) -> anyhow::Result<PublicDashboard> {
        let t = Local::now();
        Ok(PublicDashboard {
            generated_at: t.timestamp(),
            samples: self.samples_since(t.timestamp() - 24 * 3600)?,
            hourly: self.hourly_usage(24, t)?,
        })
    }

    /// Der Zeitplan für das öffentliche Dashboard: dieselben Einträge wie in der Verwaltung,
    /// aber ohne Personen. Bei einer exklusiven Nutzung steht nur, wie viele Personen und
    /// Schlüssel zugelassen sind; ihre Anmerkung fehlt ebenfalls, weil dort am ehesten ein Name
    /// stehen könnte. Gruppen bleiben beim Namen, Gruppen sind ohnehin sichtbar. Uncensored
    /// Modelle fehlen: Pins solcher Modelle ganz, in Zeitfenstern nur diese Modelle.
    pub fn public_schedule(&self) -> anyhow::Result<Vec<PublicSchedule>> {
        let t = Local::now();
        let uncensored = self.uncensored_models()?;
        Ok(self
            .list_schedule()?
            .into_iter()
            .filter_map(|mut e| {
                match &mut e.kind {
                    Kind::Pin { engine, model, .. } => {
                        if uncensored.contains(&format!("{engine}/{model}")) {
                            return None;
                        }
                    }
                    Kind::Window { models } => {
                        models.retain(|m| !uncensored.contains(m));
                        if models.is_empty() {
                            return None;
                        }
                    }
                    _ => {}
                }
                Some(e)
            })
            .map(|e| PublicSchedule {
                kind: e.public_kind(),
                subject: e.public_subject(|id| self.group(id).ok().flatten().map(|g| g.name)),
                describe: e.time.describe(),
                note: if matches!(e.kind, Kind::Exclusive { .. }) {
                    None
                } else {
                    Some(e.note.clone())
                },
                active: e.active_at(t),
                time: e.time.clone(),
            })
            .collect())
    }
}

/// Ein Zeitplan-Eintrag für die öffentliche Anzeige, ohne Personen und ohne Ersteller
#[derive(Serialize)]
pub struct PublicSchedule {
    pub kind: Kind,
    pub subject: String,
    pub describe: String,
    pub note: Option<String>,
    pub active: bool,
    pub time: TimeSpec,
}

/// Verbrauch in den laufenden Zeiträumen, für die Dashboards als Objekt
#[derive(Serialize, Default)]
pub struct Periods {
    pub hour: Counter,
    pub day: Counter,
    pub week: Counter,
    pub month: Counter,
    pub total: Counter,
}

impl From<Vec<(Period, Counter)>> for Periods {
    fn from(list: Vec<(Period, Counter)>) -> Self {
        let mut p = Periods::default();
        for (period, c) in list {
            match period {
                Period::Hour => p.hour = c,
                Period::Day => p.day = c,
                Period::Week => p.week = c,
                Period::Month => p.month = c,
                Period::Total => p.total = c,
            }
        }
        p
    }
}

/// Beginn des Tages `d` in Ortszeit als Unix-Zeit
pub fn midnight(d: NaiveDate) -> i64 {
    d.and_hms_opt(0, 0, 0)
        .and_then(|d| d.and_local_timezone(Local).earliest())
        .map_or(0, |d| d.timestamp())
}

/// Beginn der Stunde, in die `ts` fällt
pub fn hour_of(ts: i64) -> i64 {
    ts - ts.rem_euclid(3600)
}

/// Verteilung von Wartezeiten: Anzahl, Summe und Extremwerte genau, dazu jeder Wert mit seiner
/// Häufigkeit. Gespeichert wird sie mit auf zwei Stellen gerundeten Werten (siehe `rounded`),
/// damit sie klein bleibt; der Median zusammengefasster Stunden ist darum auf etwa 5 % genau.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Hist {
    n: u64,
    sum: u64,
    min: u64,
    max: u64,
    values: BTreeMap<u64, u64>,
}

impl Hist {
    fn add(&mut self, v: u64) {
        self.merge(&Hist {
            n: 1,
            sum: v,
            min: v,
            max: v,
            values: BTreeMap::from([(v, 1)]),
        });
    }

    fn merge(&mut self, o: &Hist) {
        if o.n == 0 {
            return;
        }
        if self.n == 0 {
            (self.min, self.max) = (o.min, o.max);
        }
        self.n += o.n;
        self.sum += o.sum;
        self.min = self.min.min(o.min);
        self.max = self.max.max(o.max);
        for (v, c) in &o.values {
            *self.values.entry(*v).or_default() += c;
        }
    }

    /// Dieselbe Verteilung mit Werten ab 100 ms auf zwei geltende Stellen gerundet
    fn rounded(&self) -> Hist {
        let round = |v: u64| {
            let mut scale = 1;
            while v / scale >= 100 {
                scale *= 10;
            }
            (v + scale / 2) / scale * scale
        };
        let mut values = BTreeMap::new();
        for (v, c) in &self.values {
            *values.entry(round(*v)).or_default() += c;
        }
        Hist {
            values,
            ..self.clone()
        }
    }

    /// Der `k`-te Wert der Größe nach, ab 0
    fn nth(&self, k: u64) -> u64 {
        let mut seen = 0;
        for (v, c) in &self.values {
            seen += c;
            if k < seen {
                return *v;
            }
        }
        self.max
    }

    /// Kennzahlen; ohne Werte keine. Median bei gerader Anzahl: der Mittelwert der beiden
    /// mittleren Werte.
    fn stats(&self) -> Option<QueueWait> {
        if self.n == 0 {
            return None;
        }
        let median = (self.nth((self.n - 1) / 2) + self.nth(self.n / 2)) as f64 / 2.0;
        Some(QueueWait {
            requests: self.n,
            min_ms: Some(self.min),
            max_ms: Some(self.max),
            avg_ms: Some(self.sum as f64 / self.n as f64),
            median_ms: Some(median.clamp(self.min as f64, self.max as f64)),
        })
    }
}

/// Die Verteilungen der Wartezeiten wie in `QueueWaits`: insgesamt über alle gemessenen
/// Anfragen, nach Ursache nur über die, die tatsächlich darauf gewartet haben
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Waits {
    total: Hist,
    loading: Hist,
    queued: Hist,
}

impl Waits {
    /// Eine Anfrage mit ihren gemessenen Wartezeiten
    pub fn add(&mut self, load: Option<u64>, queue: Option<u64>) {
        if let (Some(l), Some(q)) = (load, queue) {
            self.total.add(l + q);
        }
        if let Some(l) = load.filter(|l| *l > 0) {
            self.loading.add(l);
        }
        if let Some(q) = queue.filter(|q| *q > 0) {
            self.queued.add(q);
        }
    }

    pub fn merge(&mut self, o: &Waits) {
        self.total.merge(&o.total);
        self.loading.merge(&o.loading);
        self.queued.merge(&o.queued);
    }

    /// Zum Speichern, siehe `Hist::rounded`
    pub fn rounded(&self) -> Waits {
        Waits {
            total: self.total.rounded(),
            loading: self.loading.rounded(),
            queued: self.queued.rounded(),
        }
    }

    fn stats(&self) -> QueueWaits {
        QueueWaits {
            total: self.total.stats().unwrap_or_default(),
            loading: self.loading.stats().unwrap_or_default(),
            queued: self.queued.stats().unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::db::{Db, Usage};

    #[test]
    fn model_shares_from_samples_and_usage() {
        use super::Sample;
        let db = Db::open(":memory:").unwrap();
        let t = crate::db::now();
        let sample = |ts: i64, models: &[&str]| Sample {
            ts,
            node: "spark1".into(),
            budget_mb: None,
            used_mb: 0,
            loaded: models.len() as u64,
            in_flight: 0,
            waiting: 0,
            models: models.iter().map(|m| ("ollama", m.to_string())).collect(),
        };
        db.record_samples(&[sample(t - 120, &["a:latest", "b:7b"])], 60)
            .unwrap();
        db.record_samples(&[sample(t - 60, &["a:latest"])], 60)
            .unwrap();
        // älter als der Zeitraum
        db.record_samples(&[sample(t - 40 * 86_400, &["b:7b"])], 60)
            .unwrap();

        let (key_id, _) = db.create_key("admin", "test", false, None, None).unwrap();
        for (model, status, completion) in [
            (Some("a"), 200, Some(10)),
            (Some("a:latest"), 200, Some(5)),
            (Some("b:7b"), 500, None),
            (Some("b:7b"), 200, Some(40)),
            (None, 200, None),
        ] {
            db.record_usage(&Usage {
                key_id,
                engine: "ollama",
                model: model.map(str::to_string),
                path: "/api/chat".into(),
                status,
                prompt_tokens: Some(100),
                completion_tokens: completion,
                ..Default::default()
            })
            .unwrap();
        }
        let shares = db.model_shares(30).unwrap();
        let pairs = |v: &[super::ModelShare]| -> Vec<(String, u64)> {
            v.iter().map(|s| (s.model.clone(), s.value)).collect()
        };
        assert_eq!(
            pairs(&shares.loaded_secs),
            [("a:latest".into(), 120), ("b:7b".into(), 60)]
        );
        // "a" und "a:latest" sind dasselbe Modell; die gescheiterte Anfrage zählt nicht
        assert_eq!(
            pairs(&shares.requests),
            [("a:latest".into(), 2), ("b:7b".into(), 1)]
        );
        // nur generierte Token, nicht die der Eingabe
        assert_eq!(
            pairs(&shares.tokens),
            [("b:7b".into(), 40), ("a:latest".into(), 15)]
        );
        // Aufräumen löscht auch die alten Modelle der Proben
        db.prune_samples(30).unwrap();
        let rows: i64 = db
            .read()
            .query_row("SELECT COUNT(*) FROM loaded_models", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 3);
    }

    #[test]
    fn queue_wait_statistics() {
        let db = Db::open(":memory:").unwrap();
        let w = db.queue_wait(30).unwrap();
        assert_eq!(
            (w.total.requests, w.total.min_ms, w.total.median_ms),
            (0, None, None)
        );

        let (key_id, _) = db.create_key("admin", "test", false, None, None).unwrap();
        let record = |wait: Option<(u64, u64)>| {
            db.record_usage(&Usage {
                key_id,
                path: "/api/chat".into(),
                wait_load_ms: wait.map(|w| w.0),
                wait_queue_ms: wait.map(|w| w.1),
                ..Default::default()
            })
            .unwrap()
        };
        // Ohne Messung (z. B. Metadaten-Abfragen) zählt die Anfrage nicht mit.
        for wait in [
            Some((0, 40)),
            Some((0, 10)),
            None,
            Some((900, 100)),
            Some((0, 0)),
        ] {
            record(wait);
        }
        let w = db.queue_wait(30).unwrap();
        let t = &w.total;
        assert_eq!((t.requests, t.min_ms, t.max_ms), (4, Some(0), Some(1000)));
        assert_eq!(t.avg_ms, Some(262.5));
        // gerade Anzahl: Mittelwert der beiden mittleren Werte 10 und 40
        assert_eq!(t.median_ms, Some(25.0));

        // Nach Ursache nur die Anfragen, die darauf gewartet haben
        let l = &w.loading;
        assert_eq!(
            (l.requests, l.min_ms, l.median_ms),
            (1, Some(900), Some(900.0))
        );
        let q = &w.queued;
        assert_eq!((q.requests, q.min_ms, q.max_ms), (3, Some(10), Some(100)));
        assert_eq!(q.median_ms, Some(40.0));
    }

    #[test]
    fn hourly_and_daily_usage_from_one_query() {
        // Eine Abfrage für alle Zeiträume muss dieselben Werte liefern wie die Zähler je Zeitraum
        use chrono::{Duration, Local};
        let db = Db::open(":memory:").unwrap();
        let t = Local::now();
        for (at, n) in [
            (t, 2),
            (t - Duration::hours(3), 1),
            (t - Duration::days(2), 4),
        ] {
            for _ in 0..n {
                db.begin_request(1, None, None, at).unwrap().unwrap();
            }
        }
        db.book_tokens(1, None, None, t, 10, 5).unwrap();
        let hours = db.hourly_usage(24, t).unwrap();
        assert_eq!(hours.len(), 24);
        assert_eq!(
            (hours[23].requests, hours[23].tokens),
            (2, 15),
            "diese Stunde"
        );
        assert_eq!(hours[20].requests, 1, "vor drei Stunden");
        let total: u64 = hours.iter().map(|h| h.requests).sum();
        // Vor zwei Tagen liegt außerhalb der 24 Stunden
        assert_eq!(total, 3);
        let days = db.daily_usage(5, t).unwrap();
        assert_eq!(days.len(), 5);
        assert_eq!(days[2].requests, 4, "vorgestern");
        assert_eq!(days.iter().map(|d| d.requests).sum::<u64>(), 7);
        assert_eq!(
            (days[4].tokens, days[4].completion_tokens),
            (15, 5),
            "heute"
        );
    }

    #[test]
    fn hourly_detail_grid() {
        use chrono::{Local, Timelike};

        let db = Db::open(":memory:").unwrap();
        let (key_id, _) = db.create_key("admin", "test", false, None, None).unwrap();
        let t = Local::now();
        for wait in [Some((0, 30)), Some((500, 0)), None] {
            db.begin_request(key_id, None, None, t).unwrap().unwrap();
            db.record_usage(&Usage {
                key_id,
                path: "/api/chat".into(),
                wait_load_ms: wait.map(|w| w.0),
                wait_queue_ms: wait.map(|w| w.1),
                ..Default::default()
            })
            .unwrap();
        }
        let grid = db.hourly_detail(30, t).unwrap();
        assert_eq!(grid.len(), 30);
        assert!(grid.iter().all(|d| d.hours.len() == 24));
        let today = grid.last().unwrap();
        assert_eq!(today.day, t.format("%Y-%m-%d").to_string());
        let cell = &today.hours[t.hour() as usize];
        assert_eq!(cell.requests, 3);
        let w = cell.wait.as_ref().unwrap();
        assert_eq!((w.requests, w.min_ms, w.max_ms), (2, Some(30), Some(500)));
        assert_eq!(w.median_ms, Some(265.0));
        // Die übrigen Stunden sind leer
        let busy = grid
            .iter()
            .flat_map(|d| &d.hours)
            .filter(|c| c.requests > 0 || c.wait.is_some())
            .count();
        assert_eq!(busy, 1);
    }

    #[test]
    fn public_schedule_hides_uncensored_models() {
        use crate::schedule::{Entry, Kind, TimeSpec};
        let db = Db::open(":memory:").unwrap();
        db.set_model_uncensored("admin", "ollama/frei:latest", true)
            .unwrap();
        let add = |kind: Kind, note: &str| {
            db.add_schedule(
                "admin",
                &Entry {
                    id: 0,
                    kind,
                    time: TimeSpec::default(),
                    note: note.into(),
                    created_by: None,
                },
            )
            .unwrap();
        };
        let pin = |model: &str| Kind::Pin {
            node: "spark1".into(),
            engine: "ollama".into(),
            model: model.into(),
        };
        let window = |models: &[&str]| Kind::Window {
            models: models.iter().map(|m| m.to_string()).collect(),
        };
        add(pin("frei:latest"), "versteckter Pin");
        add(pin("qwen3:0.6b"), "Pin");
        add(window(&["ollama/frei:latest"]), "nur uncensored");
        add(
            window(&["ollama/frei:latest", "ollama/qwen3:0.6b"]),
            "gemischt",
        );
        let public = db.public_schedule().unwrap();
        let notes: Vec<_> = public.iter().map(|e| e.note.clone().unwrap()).collect();
        assert_eq!(notes, ["Pin", "gemischt"]);
        match &public[1].kind {
            Kind::Window { models } => assert_eq!(models, &["ollama/qwen3:0.6b"]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unknown_engines_keep_their_model_names() {
        let db = Db::open(":memory:").unwrap();
        let (key_id, _) = db.create_key("admin", "test", false, None, None).unwrap();
        // Etwa eine Engine, die es nicht mehr gibt, in älteren Daten
        for model in ["x", "x:latest"] {
            db.conn()
                .execute(
                    "INSERT INTO usage (ts, key_id, engine, model, path, status, completion_tokens, duration_ms)
                     VALUES (?1, ?2, 'alt', ?3, '/v1/chat/completions', 200, 7, 1)",
                    rusqlite::params![crate::db::now(), key_id, model],
                )
                .unwrap();
        }
        let shares = db.model_shares(1).unwrap();
        let mut models: Vec<_> = shares
            .requests
            .iter()
            .map(|s| (s.model.as_str(), s.value))
            .collect();
        models.sort();
        // Ohne bekannte Engine wird nichts zusammengelegt
        assert_eq!(models, [("x", 1), ("x:latest", 1)]);
    }
}
