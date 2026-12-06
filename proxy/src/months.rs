//! Monatsübersichten der Seite Nutzung.
//!
//! Anfrage-Metadaten und Proben der Auslastung bleiben nicht für immer. Damit die Nutzung
//! auch über die letzten 30 Tage hinaus zu sehen ist, fasst der Proxy jeden abgelaufenen Monat
//! einmal zusammen, kurz nach Mitternacht am Ersten des Folgemonats: Anfragen und Token je Tag
//! und je Stunde, die Wartezeiten und die Anteile der Modelle. Personen enthält die Übersicht
//! nicht; die Top-Liste ergibt sich weiter aus den Anfrage-Metadaten und ihren
//! Zusammenfassungen (siehe `rollup`), solange es sie gibt.

use chrono::{DateTime, Datelike, Local, Months, NaiveDate};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{
    dashboard::{DayHours, DayUsage, ModelShares, QueueWaits, midnight},
    db::{Db, now},
};

/// Die Nutzung eines Monats ohne Personen
#[derive(Serialize, Deserialize)]
pub struct MonthUsage {
    /// z. B. "2026-10"
    pub month: String,
    /// Jeder Tag des Monats, der erste zuerst
    pub days: Vec<DayUsage>,
    pub wait: QueueWaits,
    pub models: ModelShares,
    /// Jede Stunde jedes Tages, wie in der Detailansicht
    pub hourly: Vec<DayHours>,
}

/// Der erste Tag des Monats "2026-10"
pub fn month_start(month: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").ok()
}

fn next_month(first: NaiveDate) -> NaiveDate {
    first + Months::new(1)
}

impl Db {
    /// Fasst den Monat ab `first` zusammen. Anfragen und Token kommen aus den Zählern des
    /// Systems und sind vollständig; Wartezeiten und Modellanteile aus den Einzeleinträgen und
    /// ihren Zusammenfassungen, so weit es sie noch gibt.
    pub fn aggregate_month(&self, first: NaiveDate) -> anyhow::Result<MonthUsage> {
        let end = next_month(first);
        let days = u32::try_from((end - first).num_days())?;
        let (since, until) = (midnight(first), midnight(end));
        Ok(MonthUsage {
            month: first.format("%Y-%m").to_string(),
            days: self.daily_usage_from(first, days)?,
            wait: self.queue_wait_between(since, until)?,
            models: self.model_shares_between(since, until)?,
            hourly: self.hourly_detail_from(first, days)?,
        })
    }

    /// Fasst jeden abgelaufenen Monat vor `t` zusammen, der noch keine Übersicht hat, vom
    /// ersten Monat mit Anfragen an; so holt der Proxy auch Monate nach, in denen er am Ersten
    /// nicht lief. Liefert die neu zusammengefassten Monate.
    pub fn aggregate_finished_months(&self, t: DateTime<Local>) -> anyhow::Result<Vec<String>> {
        let earliest: Option<String> = self.read().query_row(
            "SELECT MIN(period) FROM usage_counters
             WHERE scope = 'system' AND scope_id = 0 AND user_id = 0 AND period LIKE 'day:%'",
            [],
            |r| r.get(0),
        )?;
        // "day:2026-10-05"
        let Some(mut first) = earliest.and_then(|p| p.get(4..11).and_then(month_start)) else {
            return Ok(Vec::new());
        };
        let current = t.date_naive().with_day(1).unwrap_or(first);
        let mut done = Vec::new();
        while first < current {
            let month = first.format("%Y-%m").to_string();
            if self.usage_month(&month)?.is_none() {
                let data = serde_json::to_string(&self.aggregate_month(first)?)?;
                self.conn().execute(
                    "INSERT OR IGNORE INTO usage_months (month, created_at, data) VALUES (?1, ?2, ?3)",
                    params![month, now(), data],
                )?;
                done.push(month);
            }
            first = next_month(first);
        }
        Ok(done)
    }

    /// Die Monate mit Übersicht, der jüngste zuerst
    pub fn usage_months(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.read();
        let months = conn
            .prepare("SELECT month FROM usage_months ORDER BY month DESC")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(months)
    }

    /// Die Übersicht des Monats "2026-10", falls schon zusammengefasst. Übersichten von vor
    /// der Aufteilung in Anfrage- und Antwort-Token bekommen ihre Tage einmal neu aus den
    /// Zählern des Systems, die es dafür weiter gibt.
    pub fn usage_month(&self, month: &str) -> anyhow::Result<Option<MonthUsage>> {
        let data: Option<String> = self
            .read()
            .query_row(
                "SELECT data FROM usage_months WHERE month = ?1",
                params![month],
                |r| r.get(0),
            )
            .optional()?;
        let Some(data) = data else {
            return Ok(None);
        };
        let mut value: serde_json::Value = serde_json::from_str(&data)?;
        let legacy = value["days"]
            .as_array()
            .is_some_and(|days| days.iter().any(|d| d.get("completion_tokens").is_none()));
        if legacy && let Some(first) = month_start(month) {
            let days = u32::try_from((next_month(first) - first).num_days())?;
            value["days"] = serde_json::to_value(self.daily_usage_from(first, days)?)?;
            self.conn().execute(
                "UPDATE usage_months SET data = ?2 WHERE month = ?1",
                params![month, serde_json::to_string(&value)?],
            )?;
        }
        Ok(Some(serde_json::from_value(value)?))
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Local, TimeZone};

    use super::month_start;
    use crate::{
        dashboard::midnight,
        db::{Db, Usage},
    };

    #[test]
    fn finished_months_are_aggregated_once() {
        let db = Db::open(":memory:").unwrap();
        let (key_id, _) = db.create_key("admin", "test", false, None, None).unwrap();
        let at = |y, m, d, h| Local.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap();
        // Zwei Anfragen im Februar eines Schaltjahrs, eine im März, eine im laufenden April
        for t in [
            at(2028, 2, 3, 10),
            at(2028, 2, 29, 23),
            at(2028, 3, 1, 0),
            at(2028, 4, 2, 9),
        ] {
            db.begin_request(key_id, None, None, t).unwrap().unwrap();
            db.record_usage(&Usage {
                key_id,
                engine: "ollama",
                model: Some("m".into()),
                path: "/api/chat".into(),
                status: 200,
                completion_tokens: Some(7),
                wait_load_ms: Some(0),
                wait_queue_ms: Some(20),
                ..Default::default()
            })
            .unwrap();
            db.conn()
                .execute(
                    "UPDATE usage SET ts = ?1 WHERE id = last_insert_rowid()",
                    [t.timestamp()],
                )
                .unwrap();
        }

        let done = db.aggregate_finished_months(at(2028, 4, 10, 12)).unwrap();
        assert_eq!(done, ["2028-02", "2028-03"], "der laufende Monat fehlt");
        assert_eq!(db.usage_months().unwrap(), ["2028-03", "2028-02"]);

        let feb = db.usage_month("2028-02").unwrap().unwrap();
        assert_eq!(feb.days.len(), 29, "Schaltjahr");
        assert_eq!(feb.hourly.len(), 29);
        assert_eq!(feb.days[2].requests, 1);
        assert_eq!(feb.days[28].requests, 1);
        assert_eq!(feb.hourly[28].hours[23].requests, 1);
        assert_eq!(feb.wait.total.requests, 2);
        assert_eq!(feb.models.requests[0].value, 2);
        assert_eq!(feb.models.tokens[0].value, 14);
        let mar = db.usage_month("2028-03").unwrap().unwrap();
        assert_eq!(mar.days.len(), 31);
        assert_eq!(mar.days.iter().map(|d| d.requests).sum::<u64>(), 1);
        assert_eq!(mar.wait.total.requests, 1);

        // Ein zweiter Lauf fasst nichts neu zusammen, auch wenn die Einzeleinträge weg sind
        db.conn().execute("DELETE FROM usage", []).unwrap();
        assert!(
            db.aggregate_finished_months(at(2028, 4, 10, 13))
                .unwrap()
                .is_empty()
        );
        let feb = db.usage_month("2028-02").unwrap().unwrap();
        assert_eq!(feb.wait.total.requests, 2);
        // Am Ersten des Mai kommt der April dazu
        assert_eq!(
            db.aggregate_finished_months(at(2028, 5, 1, 0)).unwrap(),
            ["2028-04"]
        );
        assert!(db.usage_month("2027-12").unwrap().is_none());

        // Übersichten von vor der Aufteilung der Token rechnen ihre Tage aus den Zählern nach
        db.book_tokens(key_id, None, None, at(2028, 2, 3, 10), 30, 7)
            .unwrap();
        let mut data: serde_json::Value = serde_json::from_str(
            &db.read()
                .query_row(
                    "SELECT data FROM usage_months WHERE month = '2028-02'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .unwrap(),
        )
        .unwrap();
        for day in data["days"].as_array_mut().unwrap() {
            day.as_object_mut().unwrap().remove("completion_tokens");
        }
        db.conn()
            .execute(
                "UPDATE usage_months SET data = ?1 WHERE month = '2028-02'",
                [data.to_string()],
            )
            .unwrap();
        let feb = db.usage_month("2028-02").unwrap().unwrap();
        assert_eq!((feb.days[2].tokens, feb.days[2].completion_tokens), (37, 7));
        assert_eq!(feb.wait.total.requests, 2, "der Rest bleibt");
        let stored: String = db
            .read()
            .query_row(
                "SELECT data FROM usage_months WHERE month = '2028-02'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(stored.contains("completion_tokens"), "einmal nachgerechnet");

        let first = month_start("2028-02").unwrap();
        assert_eq!(midnight(first), at(2028, 2, 1, 0).timestamp());
    }

    #[test]
    fn no_months_without_requests() {
        let db = Db::open(":memory:").unwrap();
        assert!(
            db.aggregate_finished_months(Local::now())
                .unwrap()
                .is_empty()
        );
        assert!(db.usage_months().unwrap().is_empty());
    }
}
