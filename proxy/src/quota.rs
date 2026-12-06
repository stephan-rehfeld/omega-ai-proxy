//! Kontingente: wie viel ein Key nutzen darf.
//!
//! Ein Kontingent begrenzt Token und Anfragen je Stunde, Tag, Woche, Monat und insgesamt, kann
//! zeitlich gelten (Beginn, Ablauf, Nutzungszeiten) und die Modelle einschränken. Mehrere Keys
//! können sich ein Kontingent teilen. Die Zeiträume sind Kalenderzeiträume in Ortszeit: Ein
//! Tageskontingent beginnt um Mitternacht neu, ein Wochenkontingent am Montag.
//!
//! Abgerechnet wird wie folgt: Eine Anfrage darf starten, solange das Kontingent nicht
//! ausgeschöpft ist. Sie zählt beim Start als Anfrage; ihre Token werden nach der Antwort gebucht.
//! Die letzte Anfrage kann ein Token-Kontingent also leicht überschreiten.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Timelike};

use serde::Serialize;

use crate::schedule::TimeSpec;

/// So viele Monate ab dem Anlegen gilt ein Kontingent höchstens. Projekte dauern etwa an
/// einer Hochschule höchstens zwei Semester; was dauerhaft läuft, bekommt einen Key ohne Kontingent.
/// Damit reicht kein Kontingent in die Zeit, deren Nutzungsdaten schon gelöscht sind (siehe
/// db::USAGE_RETENTION_MONTHS). Gilt nur mit eingeschalteter Löschfrist (privacy.expire_usage).
pub const MAX_MONTHS: u32 = 12;

/// Ein neues Kontingent endet spätestens mit dem Tag in `MAX_MONTHS` Monaten; ohne Ende endet es
/// dann. Ein späteres Ende ist ein Fehler.
pub fn limit_validity(time: &mut TimeSpec, now: DateTime<Local>) -> Result<(), String> {
    let latest = crate::dashboard::midnight(
        now.date_naive() + chrono::Months::new(MAX_MONTHS) + chrono::Days::new(1),
    );
    let until = *time.until.get_or_insert(latest);
    if until > latest {
        return Err(crate::tr!("err.quota_max_months", months = MAX_MONTHS));
    }
    if time.from.is_some_and(|f| f >= until) {
        return Err(crate::tr!("err.end_before_start"));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    Hour,
    Day,
    Week,
    Month,
    Total,
}

impl Period {
    pub const ALL: [Period; 5] = [
        Period::Hour,
        Period::Day,
        Period::Week,
        Period::Month,
        Period::Total,
    ];

    /// Spaltenname und Kurzform auf der Kommandozeile
    pub fn id(self) -> &'static str {
        match self {
            Period::Hour => "hour",
            Period::Day => "day",
            Period::Week => "week",
            Period::Month => "month",
            Period::Total => "total",
        }
    }

    fn phrase(self) -> String {
        crate::i18n::tr(&format!("quota.phrase.{}", self.id()), &[])
    }

    /// Schlüssel des Zeitraums, in den t fällt, z. B. "day:2026-11-20"
    pub fn key(self, t: DateTime<Local>) -> String {
        match self {
            Period::Hour => t.format("hour:%Y-%m-%dT%H").to_string(),
            Period::Day => t.format("day:%Y-%m-%d").to_string(),
            Period::Week => t.format("week:%G-W%V").to_string(),
            Period::Month => t.format("month:%Y-%m").to_string(),
            Period::Total => "total".into(),
        }
    }

    /// Beginn des nächsten Zeitraums; None für "insgesamt"
    pub fn end(self, t: DateTime<Local>) -> Option<DateTime<Local>> {
        let midnight = |d: NaiveDate| {
            Local
                .from_local_datetime(&d.and_time(NaiveTime::MIN))
                .earliest()
        };
        let today = t.date_naive();
        match self {
            Period::Hour => {
                Some(t.with_minute(0)?.with_second(0)?.with_nanosecond(0)? + Duration::hours(1))
            }
            Period::Day => midnight(today.succ_opt()?),
            Period::Week => {
                midnight(today + Duration::days(7 - today.weekday().num_days_from_monday() as i64))
            }
            Period::Month => {
                let (y, m) = if today.month() == 12 {
                    (today.year() + 1, 1)
                } else {
                    (today.year(), today.month() + 1)
                };
                midnight(NaiveDate::from_ymd_opt(y, m, 1)?)
            }
            Period::Total => None,
        }
    }
}

/// Höchstwerte je Zeitraum; None heißt unbegrenzt
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub hour: Option<u64>,
    pub day: Option<u64>,
    pub week: Option<u64>,
    pub month: Option<u64>,
    pub total: Option<u64>,
}

impl Limits {
    pub fn get(&self, p: Period) -> Option<u64> {
        match p {
            Period::Hour => self.hour,
            Period::Day => self.day,
            Period::Week => self.week,
            Period::Month => self.month,
            Period::Total => self.total,
        }
    }

    pub fn set(&mut self, p: Period, v: Option<u64>) {
        match p {
            Period::Hour => self.hour = v,
            Period::Day => self.day = v,
            Period::Week => self.week = v,
            Period::Month => self.month = v,
            Period::Total => self.total = v,
        }
    }

    /// Ohne jede Grenze; check_usage lässt dann alles durch
    pub fn is_empty(&self) -> bool {
        [self.hour, self.day, self.week, self.month, self.total]
            .iter()
            .all(Option::is_none)
    }

    /// `unit` ist der Schlüssel der Einheit, etwa "quota.unit_tokens"
    fn describe(&self, unit: &str) -> Vec<String> {
        Period::ALL
            .iter()
            .filter_map(|p| {
                self.get(*p)
                    .map(|v| crate::i18n::tr(unit, &[("n", &v), ("period", &p.id())]))
            })
            .collect()
    }
}

/// Verbrauch in einem Zeitraum
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Counter {
    pub requests: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

impl Counter {
    pub fn tokens(&self) -> u64 {
        self.prompt_tokens + self.completion_tokens
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Quota {
    pub id: i64,
    pub name: String,
    /// Beginn, Ablauf und Nutzungszeiten
    pub time: TimeSpec,
    /// Erlaubte Modelle als "engine/modell"; None heißt alle
    pub models: Option<Vec<String>>,
    pub tokens: Limits,
    pub requests: Limits,
    pub note: String,
    /// Lecturer, der das Kontingent angelegt hat
    pub owner_id: Option<i64>,
    /// Zugeteilt an eine Gruppe oder an einen Benutzer
    pub group_id: Option<i64>,
    pub user_id: Option<i64>,
    /// Bei einer Gruppe: Die Grenzen gelten für alle Mitglieder zusammen statt je Mitglied.
    #[serde(default)]
    pub shared: bool,
    /// Gibt nur uncensored Modelle frei, über eigens dafür angelegte Keys
    #[serde(default)]
    pub uncensored: bool,
    /// Bei uncensored: wofür das Kontingent angelegt wurde
    #[serde(default)]
    pub purpose: Option<String>,
}

/// Warum eine Anfrage nicht starten darf
#[derive(Debug, PartialEq)]
pub enum Denial {
    /// Nicht erlaubt: abgelaufen, außerhalb der Nutzungszeiten, Modell nicht freigegeben (403)
    Forbidden(String),
    /// Kontingent für einen Zeitraum ausgeschöpft (429)
    Exhausted(String),
}

fn fmt(t: DateTime<Local>) -> String {
    crate::i18n::Lang::current().datetime(t.timestamp())
}

impl Quota {
    /// Zeitraum, Nutzungszeiten und Modelle; `model` als "engine/modell"
    pub fn check_access(&self, model: &str, now: DateTime<Local>) -> Result<(), Denial> {
        let at = |ts: i64| Local.timestamp_opt(ts, 0).single();
        if let Some(from) = self.time.from.filter(|f| now.timestamp() < *f).and_then(at) {
            return Err(Denial::Forbidden(crate::tr!(
                "deny.not_yet",
                quota = self.name,
                from = fmt(from)
            )));
        }
        if let Some(until) = self
            .time
            .until
            .filter(|u| now.timestamp() >= *u)
            .and_then(at)
        {
            return Err(Denial::Forbidden(crate::tr!(
                "deny.expired",
                quota = self.name,
                until = fmt(until)
            )));
        }
        if !self.time.active_at(now) {
            return Err(Denial::Forbidden(crate::tr!(
                "deny.times",
                quota = self.name,
                times = self.time.describe()
            )));
        }
        if let Some(models) = &self.models
            && !models.iter().any(|m| m == model)
        {
            return Err(Denial::Forbidden(crate::tr!(
                "deny.model",
                model = model,
                quota = self.name,
                models = models.join(", ")
            )));
        }
        Ok(())
    }

    /// Ist in jedem Zeitraum noch etwas übrig? `usage` enthält den Verbrauch der laufenden Zeiträume.
    pub fn check_usage(
        &self,
        usage: &[(Period, Counter)],
        now: DateTime<Local>,
    ) -> Result<(), Denial> {
        for (period, counter) in usage {
            let checks = [
                (
                    self.tokens.get(*period),
                    counter.tokens(),
                    "quota.unit_tokens_word",
                ),
                (
                    self.requests.get(*period),
                    counter.requests,
                    "quota.unit_requests_word",
                ),
            ];
            for (limit, used, unit) in checks {
                if let Some(limit) = limit
                    && used >= limit
                {
                    let again = period
                        .end(now)
                        .map(|t| crate::tr!("deny.again", at = fmt(t)))
                        .unwrap_or_default();
                    return Err(Denial::Exhausted(crate::tr!(
                        "deny.exhausted",
                        quota = self.name,
                        used = used,
                        limit = limit,
                        unit = crate::tr!(unit),
                        period = period.phrase(),
                        again = again
                    )));
                }
            }
        }
        Ok(())
    }

    /// Liegt `now` zwischen Beginn und Ablauf? Nutzungszeiten zählen hier nicht.
    pub fn valid_at(&self, now: i64) -> bool {
        self.time.from.is_none_or(|f| f <= now) && self.time.until.is_none_or(|u| now < u)
    }

    /// Hat das Kontingent irgendeine Mengengrenze? Eines ohne alle Grenzen wirkt unbegrenzt,
    /// auch wenn es als Kontingent definiert ist — check_usage lässt es durch.
    pub fn has_limits(&self) -> bool {
        !self.tokens.is_empty() || !self.requests.is_empty()
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.uncensored {
            parts.push(crate::tr!("unc.tag"));
        }
        parts.extend(self.tokens.describe("quota.unit_tokens"));
        parts.extend(self.requests.describe("quota.unit_requests"));
        if parts.len() == usize::from(self.uncensored) {
            parts.push(crate::tr!("quota.no_limits"));
        }
        if self.time.from.is_some() || self.time.until.is_some() || self.time.weekly.is_some() {
            parts.push(self.time.describe());
        }
        if let Some(models) = &self.models {
            parts.push(crate::tr!("quota.desc_models", models = models.join(", ")));
        }
        if self.group_id.is_some() {
            parts.push(if self.shared {
                crate::tr!("quota.shared")
            } else {
                crate::tr!("quota.per_member")
            });
        }
        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{Weekly, parse_days, parse_time_range, parse_when};

    fn at(s: &str) -> DateTime<Local> {
        parse_when(s, Local::now()).unwrap()
    }

    fn quota() -> Quota {
        Quota {
            id: 1,
            name: "KI-Praktikum".into(),
            time: TimeSpec::default(),
            models: None,
            tokens: Limits {
                day: Some(1000),
                ..Default::default()
            },
            requests: Limits {
                hour: Some(3),
                ..Default::default()
            },
            note: String::new(),
            owner_id: None,
            group_id: None,
            user_id: None,
            shared: false,
            uncensored: false,
            purpose: None,
        }
    }

    #[test]
    fn quotas_end_after_twelve_months_at_most() {
        let now = at("2026-12-01 10:00");
        let end = at("2027-12-02 00:00").timestamp();
        // Ohne Ende: bis einschließlich zum Tag in zwölf Monaten
        let mut time = TimeSpec::default();
        limit_validity(&mut time, now).unwrap();
        assert_eq!(time.until, Some(end));
        // Bis dahin geht, länger nicht
        let mut time = TimeSpec {
            until: Some(end),
            ..Default::default()
        };
        assert!(limit_validity(&mut time, now).is_ok());
        time.until = Some(end + 1);
        let err = limit_validity(&mut time, now).unwrap_err();
        assert!(err.contains("12"), "{err}");
        // Ein Beginn nach dem spätesten Ende
        let mut time = TimeSpec {
            from: Some(end),
            ..Default::default()
        };
        assert!(limit_validity(&mut time, now).is_err());
    }

    #[test]
    fn period_keys_and_ends() {
        // Freitag, 20.11.2026, KW 47
        let t = at("2026-11-20 12:34:56");
        assert_eq!(Period::Hour.key(t), "hour:2026-11-20T12");
        assert_eq!(Period::Day.key(t), "day:2026-11-20");
        assert_eq!(Period::Week.key(t), "week:2026-W47");
        assert_eq!(Period::Month.key(t), "month:2026-11");
        assert_eq!(Period::Hour.end(t), Some(at("2026-11-20 13:00")));
        assert_eq!(Period::Day.end(t), Some(at("2026-11-21")));
        assert_eq!(Period::Week.end(t), Some(at("2026-11-23")));
        assert_eq!(Period::Month.end(t), Some(at("2026-12-01")));
        assert_eq!(
            Period::Month.end(at("2026-12-31 23:59")),
            Some(at("2027-01-01"))
        );
        assert_eq!(
            Period::Week.end(at("2026-11-23 00:00")),
            Some(at("2026-11-30")),
            "Montag gehört zur neuen Woche"
        );
        // ISO-Woche über den Jahreswechsel: Do 31.12.2026 liegt in KW 53 von 2026
        assert_eq!(Period::Week.key(at("2026-12-31 10:00")), "week:2026-W53");
    }

    #[test]
    fn usage_limits() {
        let q = quota();
        let now = at("2026-11-20 12:30");
        let usage = |requests: u64, tokens: u64| {
            vec![
                (
                    Period::Hour,
                    Counter {
                        requests,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                    },
                ),
                (
                    Period::Day,
                    Counter {
                        requests,
                        prompt_tokens: tokens / 2,
                        completion_tokens: tokens - tokens / 2,
                    },
                ),
            ]
        };
        assert!(q.check_usage(&usage(2, 999), now).is_ok());
        let Err(Denial::Exhausted(m)) = q.check_usage(&usage(3, 0), now) else {
            panic!()
        };
        assert_eq!(
            m,
            "Kontingent KI-Praktikum ausgeschöpft: 3 von 3 Anfragen in dieser Stunde, wieder ab 20.11.2026 13:00"
        );
        let Err(Denial::Exhausted(m)) = q.check_usage(&usage(0, 1000), now) else {
            panic!()
        };
        assert!(
            m.contains("1000 von 1000 Token heute, wieder ab 21.11.2026 00:00"),
            "{m}"
        );
    }

    #[test]
    fn access() {
        let now = at("2026-11-20 12:30");
        let mut q = quota();
        q.models = Some(vec!["ollama/qwen3:0.6b".into()]);
        assert!(q.check_access("ollama/qwen3:0.6b", now).is_ok());
        assert!(matches!(
            q.check_access("vllm/x", now),
            Err(Denial::Forbidden(_))
        ));

        q.time.until = Some(at("2026-11-20 12:00").timestamp());
        let Err(Denial::Forbidden(m)) = q.check_access("ollama/qwen3:0.6b", now) else {
            panic!()
        };
        assert_eq!(
            m,
            "Kontingent KI-Praktikum ist am 20.11.2026 12:00 abgelaufen"
        );

        q.time.until = None;
        let (start, end) = parse_time_range("08:00-12:00").unwrap();
        q.time.weekly = Some(Weekly {
            days: parse_days("mo-fr").unwrap(),
            start,
            end,
            every: 1,
        });
        let Err(Denial::Forbidden(m)) = q.check_access("ollama/qwen3:0.6b", now) else {
            panic!()
        };
        assert!(
            m.contains("nur zu diesen Zeiten nutzbar: wöchentlich mo,di,mi,do,fr 08:00-12:00"),
            "{m}"
        );
        assert!(
            q.check_access("ollama/qwen3:0.6b", at("2026-11-20 11:59"))
                .is_ok()
        );
    }
}
