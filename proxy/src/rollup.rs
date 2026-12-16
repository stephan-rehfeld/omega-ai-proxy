//! Zusammenfassung der Anfrage-Metadaten.
//!
//! Jede Anfrage hinterlässt eine Zeile in `usage`. Damit die Tabelle mit vielen Personen nicht
//! ausufert, fasst der Proxy kurz nach Mitternacht die Anfragen der vergangenen Tage zusammen:
//! je Tag, Key, Person, Kontingent, Engine und Modell die Anzahl der Anfragen, davon beantwortet
//! und abgebrochen, die Token von Anfrage und Antwort und die Dauer. Liegt eine Woche ganz vor
//! den letzten 30 Tagen der Seite Nutzung, werden ihre Tage zu einer Woche; so bleiben diese
//! 30 Tage tagesgenau. Eine Woche endet spätestens am Monatsende und beginnt
//! frühestens am Ersten, damit die Monatsübersichten und ihre Top-Listen genau bleiben.
//! Die Wartezeiten gehen ohne Personen je Stunde in `usage_waits`.
//!
//! Seite Nutzung, Monatsübersicht und Auskunft lesen die Einzeleinträge und die
//! Zusammenfassungen; die Zähler der Kontingente berührt die Zusammenfassung nicht.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Datelike, Duration, Local, Months, NaiveDate};
use rusqlite::{OptionalExtension, Transaction, params};

use crate::{
    dashboard::{Waits, hour_of, midnight},
    db::Db,
};

/// Die Spalten, nach denen zusammengefasst wird, und die Summen
const GROUP: &str = "key_id, user_id, quota_id, engine, model";
const COLUMNS: &str = "span, start, key_id, user_id, quota_id, engine, model, requests, answered, \
                       aborted, prompt_tokens, completion_tokens, duration_ms";

/// So viele Tage zurück bleiben die Tage einzeln, wie der Zeitraum der Seite Nutzung
const DAYS_KEPT: i64 = 30;

/// Der Tag, in den `ts` fällt
pub fn day_of(ts: i64) -> NaiveDate {
    DateTime::from_timestamp(ts, 0)
        .map(|t| t.with_timezone(&Local).date_naive())
        .unwrap_or_default()
}

/// Erster Tag und Tag nach dem letzten der Woche, in die `day` fällt: Montag bis Sonntag,
/// aber nicht über eine Monatsgrenze
pub fn week_of(day: NaiveDate) -> (NaiveDate, NaiveDate) {
    let monday = day - Duration::days(i64::from(day.weekday().num_days_from_monday()));
    let first = day.with_day(1).unwrap_or(day);
    (
        monday.max(first),
        (monday + Duration::days(7)).min(first + Months::new(1)),
    )
}

impl Db {
    /// Fasst die Anfragen vor dem Tag von `t` je Tag zusammen und die Tage jeder Woche, die
    /// mindestens `DAYS_KEPT` Tage vor diesem Tag endet, je Woche. Holt nach, was liegen
    /// geblieben ist; ein zweiter Lauf am selben Tag ändert nichts. Liefert die Anzahl der
    /// neuen Tage und Wochen.
    pub fn roll_up_usage(&self, t: DateTime<Local>) -> anyhow::Result<(usize, usize)> {
        let today = midnight(t.date_naive());
        let weeks_until = midnight(t.date_naive() - Duration::days(DAYS_KEPT));
        let mut days = 0;
        loop {
            let mut conn = self.conn();
            let first: Option<i64> = conn.query_row(
                "SELECT MIN(ts) FROM usage WHERE ts < ?1",
                params![today],
                |r| r.get(0),
            )?;
            let Some(first) = first else {
                break;
            };
            let day = day_of(first);
            let start = midnight(day).min(first);
            let end = midnight(day + Duration::days(1)).clamp(first + 1, today);
            let tx = conn.transaction()?;
            roll_up_day(&tx, start, end)?;
            tx.commit()?;
            days += 1;
        }

        let starts: Vec<i64> = self
            .conn()
            .prepare("SELECT DISTINCT start FROM usage_summary WHERE span = 'day'")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let weeks: BTreeSet<(i64, i64)> = starts
            .into_iter()
            .map(|s| week_of(day_of(s)))
            .map(|(first, end)| (midnight(first), midnight(end)))
            .filter(|(_, end)| *end <= weeks_until)
            .collect();
        for (start, end) in &weeks {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            tx.execute(
                &format!(
                    "INSERT INTO usage_summary ({COLUMNS})
                     SELECT 'week', ?1, {GROUP}, SUM(requests), SUM(answered), SUM(aborted),
                            SUM(prompt_tokens), SUM(completion_tokens), SUM(duration_ms)
                     FROM usage_summary WHERE span = 'day' AND start >= ?1 AND start < ?2
                     GROUP BY {GROUP}"
                ),
                params![start, end],
            )?;
            tx.execute(
                "DELETE FROM usage_summary WHERE span = 'day' AND start >= ?1 AND start < ?2",
                params![start, end],
            )?;
            tx.commit()?;
        }
        Ok((days, weeks.len()))
    }
}

/// Fasst die Anfragen von `start` bis vor `end` zu einem Tag zusammen und löscht sie
fn roll_up_day(tx: &Transaction, start: i64, end: i64) -> anyhow::Result<()> {
    tx.execute(
        &format!(
            "INSERT INTO usage_summary ({COLUMNS})
             SELECT 'day', ?1, {GROUP}, COUNT(*), SUM(status < 400), SUM(aborted),
                    COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0),
                    SUM(duration_ms)
             FROM usage WHERE ts >= ?1 AND ts < ?2
             GROUP BY {GROUP}"
        ),
        params![start, end],
    )?;

    let mut hours: BTreeMap<i64, Waits> = BTreeMap::new();
    let rows: Vec<(i64, Option<u64>, Option<u64>)> = tx
        .prepare(
            "SELECT ts, wait_load_ms, wait_queue_ms FROM usage
             WHERE ts >= ?1 AND ts < ?2
               AND (wait_load_ms IS NOT NULL OR wait_queue_ms IS NOT NULL)",
        )?
        .query_map(params![start, end], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    for (ts, load, queue) in rows {
        hours.entry(hour_of(ts)).or_default().add(load, queue);
    }
    for (hour, waits) in hours {
        let mut stored: Waits = tx
            .query_row(
                "SELECT data FROM usage_waits WHERE hour = ?1",
                params![hour],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(|data| serde_json::from_str(&data))
            .transpose()?
            .unwrap_or_default();
        stored.merge(&waits);
        tx.execute(
            "INSERT OR REPLACE INTO usage_waits (hour, data) VALUES (?1, ?2)",
            params![hour, serde_json::to_string(&stored.rounded())?],
        )?;
    }

    tx.execute(
        "DELETE FROM usage WHERE ts >= ?1 AND ts < ?2",
        params![start, end],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::{Local, NaiveDate, TimeZone};

    use super::week_of;
    use crate::{
        accounts::Role,
        db::{Db, Usage},
    };

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn weeks_end_at_month_boundaries() {
        // Mittwoch, 2. Dezember 2026: Woche ab Dienstag, dem Ersten
        assert_eq!(
            week_of(date(2026, 12, 2)),
            (date(2026, 12, 1), date(2026, 12, 7))
        );
        assert_eq!(
            week_of(date(2026, 12, 13)),
            (date(2026, 12, 7), date(2026, 12, 14))
        );
        // Montag, 30. November: die Woche endet mit dem Monat
        assert_eq!(
            week_of(date(2026, 11, 30)),
            (date(2026, 11, 30), date(2026, 12, 1))
        );
    }

    #[test]
    fn days_and_weeks_keep_the_statistics() {
        let db = Db::open(":memory:").unwrap();
        let (anna, _) = db.create_key("admin", "anna", false, None, None).unwrap();
        let (bert, _) = db.create_key("admin", "bert", false, None, None).unwrap();
        let user = db.create_user("admin", "anna", None, Role::User).unwrap();
        db.conn()
            .execute(
                "UPDATE api_keys SET user_id = ?1 WHERE id = ?2",
                [user, anna],
            )
            .unwrap();
        let at = |m, d, h| Local.with_ymd_and_hms(2026, m, d, h, 0, 0).unwrap();
        let record = |key_id, t: chrono::DateTime<Local>, model: &str, status, wait| {
            db.record_usage(&Usage {
                key_id,
                engine: "ollama",
                model: Some(model.into()),
                path: "/api/chat".into(),
                status,
                prompt_tokens: Some(100),
                completion_tokens: Some(10),
                duration_ms: 50,
                wait_load_ms: Some(0),
                wait_queue_ms: Some(wait),
                ..Default::default()
            })
            .unwrap();
            db.conn()
                .execute(
                    "UPDATE usage SET ts = ?1 WHERE id = last_insert_rowid()",
                    [t.timestamp()],
                )
                .unwrap();
        };
        // Montag 23. bis Mittwoch 25. November, dann Montag 30. November und heute, 2. Dezember
        record(anna, at(11, 23, 9), "a", 200, 10);
        record(anna, at(11, 23, 9), "a", 200, 30);
        record(anna, at(11, 25, 14), "a", 500, 1234);
        record(bert, at(11, 25, 14), "b", 200, 20);
        record(anna, at(11, 30, 8), "a", 200, 0);
        record(anna, at(12, 2, 10), "a", 200, 5);
        let now = at(12, 2, 12);
        let since = at(11, 1, 0).timestamp();
        let before = (
            db.top_users_between(since, i64::MAX, 10)
                .unwrap()
                .by_requests[0]
                .requests,
            db.model_shares_between(since, i64::MAX).unwrap().requests,
            db.queue_wait_between(since, i64::MAX)
                .unwrap()
                .total
                .requests,
        );

        // Drei Tage; die Wochen liegen noch in den letzten 30 Tagen und bleiben Tage
        assert_eq!(db.roll_up_usage(now).unwrap(), (3, 0));
        assert_eq!(db.roll_up_usage(now).unwrap(), (0, 0), "nichts mehr zu tun");
        let count = |sql: &str| -> i64 { db.read().query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(
            count("SELECT COUNT(*) FROM usage"),
            1,
            "heute bleibt einzeln"
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM usage_summary WHERE span = 'day'"),
            4,
            "anna am 23., 25. und 30., bert am 25."
        );
        let check = || {
            let top = db.top_users_between(since, i64::MAX, 10).unwrap();
            assert_eq!(
                (
                    top.by_requests[0].username.as_str(),
                    top.by_requests[0].requests
                ),
                ("anna", 5)
            );
            assert_eq!(top.by_tokens[0].tokens, 550);
            assert_eq!(before.0, 5);
            let shares = db.model_shares_between(since, i64::MAX).unwrap();
            assert_eq!(shares.requests, before.1);
            let waits = db.queue_wait_between(since, i64::MAX).unwrap();
            assert_eq!(waits.total.requests, before.2);
            assert_eq!(
                (waits.total.min_ms, waits.total.max_ms),
                (Some(0), Some(1234))
            );
            assert_eq!(waits.queued.requests, 5);
            // 0, 5, 10, 20, 30, 1234: die Rundung beim Speichern ändert am Median nichts
            assert_eq!(waits.total.median_ms, Some(15.0));
            let grid = db.hourly_detail_from(date(2026, 11, 25), 1).unwrap();
            let w = grid[0].hours[14].wait.as_ref().unwrap();
            // 1234 ms sind als 1200 gespeichert, Minimum und Maximum genau
            assert_eq!(
                (w.requests, w.max_ms, w.median_ms),
                (2, Some(1234), Some(610.0))
            );
        };
        check();

        // Am 30. Dezember wäre die Woche bis Sonntag, 29. November, aus den 30 Tagen heraus,
        // am 31. auch der 30. November als eigene Woche bis zum Monatsende. Die Woche ab dem
        // 1. Dezember bleibt in Tagen.
        assert_eq!(db.roll_up_usage(at(12, 30, 12)).unwrap(), (1, 1));
        assert_eq!(db.roll_up_usage(at(12, 31, 12)).unwrap(), (0, 1));
        assert_eq!(
            count("SELECT COUNT(*) FROM usage_summary WHERE span = 'week'"),
            3,
            "anna und bert in der ersten Woche, anna in der zweiten"
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM usage_summary WHERE span = 'day'"),
            1,
            "der 2. Dezember"
        );
        let row: (i64, i64, i64, i64, i64) = db
            .read()
            .query_row(
                "SELECT requests, answered, prompt_tokens, completion_tokens, duration_ms
                 FROM usage_summary WHERE key_id = ?1 AND start = ?2",
                [anna, at(11, 23, 0).timestamp()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(row, (3, 2, 300, 30, 150));
        check();

        // Ein Monat bleibt genau, auch wenn die Woche über seine Grenze geht
        let nov = db.aggregate_month(date(2026, 11, 1)).unwrap();
        assert_eq!(nov.models.requests.iter().map(|s| s.value).sum::<u64>(), 4);
        let dec = db
            .top_users_between(at(12, 1, 0).timestamp(), at(12, 31, 0).timestamp(), 10)
            .unwrap();
        assert_eq!(dec.by_requests[0].requests, 1);
    }

    #[test]
    fn late_requests_join_the_waits_of_a_rolled_up_hour() {
        let db = Db::open(":memory:").unwrap();
        let (key, _) = db.create_key("admin", "k", false, None, None).unwrap();
        let at = |d, h, m| Local.with_ymd_and_hms(2026, 11, d, h, m, 0).unwrap();
        let record = |t: chrono::DateTime<Local>, wait| {
            db.record_usage(&Usage {
                key_id: key,
                engine: "ollama",
                model: Some("a".into()),
                path: "/api/chat".into(),
                status: 200,
                duration_ms: 50,
                wait_load_ms: Some(0),
                wait_queue_ms: Some(wait),
                ..Default::default()
            })
            .unwrap();
            db.conn()
                .execute(
                    "UPDATE usage SET ts = ?1 WHERE id = last_insert_rowid()",
                    [t.timestamp()],
                )
                .unwrap();
        };
        record(at(10, 23, 30), 100);
        assert_eq!(db.roll_up_usage(at(11, 0, 5)).unwrap(), (1, 0));
        // Eine Anfrage, die vor Mitternacht begann, wird erst danach gebucht
        record(at(10, 23, 40), 300);
        assert_eq!(db.roll_up_usage(at(11, 0, 10)).unwrap(), (1, 0));
        let grid = db.hourly_detail_from(date(2026, 11, 10), 1).unwrap();
        let w = grid[0].hours[23].wait.as_ref().unwrap();
        assert_eq!((w.requests, w.min_ms, w.max_ms), (2, Some(100), Some(300)));
    }
}
