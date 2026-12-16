//! Gemeinsamer Zeitplan für Pins, exklusive Nutzung und Modellzeitfenster. Alle Einträge
//! liegen in einem Plan, damit sie sich nicht widersprechen.
//!
//! - **Pin:** Ein Modell ist garantiert im Speicher und wird nie verdrängt.
//! - **Exklusiv:** Nur bestimmte Keys dürfen das System nutzen.
//! - **Modellzeitfenster:** Nur bestimmte Modelle sind verfügbar.
//!
//! Jeder Eintrag gilt dauerhaft, in einem Zeitraum oder wöchentlich zu festen Zeiten (auch über
//! Mitternacht), auf Wunsch begrenzt auf einen Zeitraum wie ein Semester.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use chrono::{
    DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Weekday,
};

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Kind {
    Pin {
        node: String,
        engine: String,
        model: String,
    },
    /// Erlaubt sind diese Keys, Benutzer und Mitglieder dieser Gruppen (jeweils IDs).
    Exclusive {
        keys: Vec<i64>,
        users: Vec<i64>,
        groups: Vec<i64>,
    },
    /// Verfügbare Modelle als "engine/modell"
    Window { models: Vec<String> },
    /// Wartung: der Rechner ist nicht im Pool
    Maintenance { node: String },
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Entry {
    /// 0 für einen noch nicht gespeicherten Eintrag
    pub id: i64,
    pub kind: Kind,
    pub time: TimeSpec,
    pub note: String,
    /// Wer den Eintrag angelegt hat; None bei der Kommandozeile ohne --as
    pub created_by: Option<i64>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct TimeSpec {
    /// Gültigkeit in Unix-Sekunden; ohne Angabe unbegrenzt
    pub from: Option<i64>,
    pub until: Option<i64>,
    pub weekly: Option<Weekly>,
}

/// Wiederkehrend an bestimmten Wochentagen. Liegt das Ende vor dem Beginn, reicht der
/// Zeitraum über Mitternacht in den Folgetag (z. B. "fr 22:00-02:00" bis Samstag 02:00).
/// Mit `every` > 1 nur jede n-te Woche, gezählt ab der Woche des Beginns (TimeSpec::from).
#[derive(Clone, Debug, serde::Serialize)]
pub struct Weekly {
    pub days: Vec<Weekday>,
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub every: u32,
}

const DAYS: [(&str, Weekday); 7] = [
    ("mo", Weekday::Mon),
    ("di", Weekday::Tue),
    ("mi", Weekday::Wed),
    ("do", Weekday::Thu),
    ("fr", Weekday::Fri),
    ("sa", Weekday::Sat),
    ("so", Weekday::Sun),
];

fn day_name(day: Weekday) -> &'static str {
    DAYS[day.num_days_from_monday() as usize].0
}

/// Englische Kürzel, gleichwertig zu den deutschen: für Eingaben auf Englisch und für
/// Datenbanken, in die vor der Korrektur übersetzte Tage geschrieben wurden ("Mon,Tue")
const DAYS_EN: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

fn parse_day(s: &str) -> Result<Weekday> {
    let s_low = s.trim().to_lowercase();
    DAYS.iter()
        .zip(DAYS_EN)
        .find(|((name, _), en)| *name == s_low || *en == s_low)
        .map(|((_, d), _)| *d)
        .with_context(|| crate::tr!("err.unknown_weekday", s = format!("{s:?}")))
}

/// "mo,mi" oder "mo-fr"
pub fn parse_days(s: &str) -> Result<Vec<Weekday>> {
    let mut days = BTreeSet::new();
    for part in s.split(',') {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (
                    parse_day(a)?.num_days_from_monday(),
                    parse_day(b)?.num_days_from_monday(),
                );
                if a > b {
                    bail!(crate::tr!(
                        "err.weekdays_backwards",
                        part = format!("{part:?}")
                    ));
                }
                days.extend(a..=b);
            }
            None => {
                days.insert(parse_day(part)?.num_days_from_monday());
            }
        }
    }
    Ok(days.into_iter().map(|d| DAYS[d as usize].1).collect())
}

/// Wochentage, wie sie gespeichert werden: immer die Kürzel "mo,mi", unabhängig von der Sprache
pub fn days_code(days: &[Weekday]) -> String {
    days.iter()
        .map(|d| day_name(*d))
        .collect::<Vec<_>>()
        .join(",")
}

/// Wochentage zum Lesen, etwa "mo,mi"; in der aktuellen Sprache, nie zum Speichern
pub fn days_str(days: &[Weekday]) -> String {
    days.iter()
        .map(|d| crate::i18n::tr(&format!("days.{}", day_name(*d)), &[]))
        .collect::<Vec<_>>()
        .join(",")
}

/// "08:00-11:15"; "22:00-02:00" reicht über Mitternacht
pub fn parse_time_range(s: &str) -> Result<(NaiveTime, NaiveTime)> {
    let (a, b) = s.split_once('-').context(crate::tr!("err.time_range"))?;
    let parse = |t: &str| {
        NaiveTime::parse_from_str(t.trim(), "%H:%M")
            .with_context(|| crate::tr!("err.time", t = format!("{t:?}")))
    };
    let (start, end) = (parse(a)?, parse(b)?);
    if start == end {
        bail!(crate::tr!("err.start_equals_end"));
    }
    Ok((start, end))
}

fn local(dt: NaiveDateTime) -> Result<DateTime<Local>> {
    Local
        .from_local_datetime(&dt)
        .earliest()
        .with_context(|| crate::tr!("err.no_local_time", dt = dt))
}

/// Für wiederkehrende Zeiten: eine Uhrzeit in der Lücke der Umstellung auf Sommerzeit gilt
/// eine Stunde später. Sonst fiele ein Eintrag „so 02:15-03:45“ an diesem Tag ganz aus.
fn local_or_later(dt: NaiveDateTime) -> Option<DateTime<Local>> {
    local(dt)
        .ok()
        .or_else(|| local(dt + Duration::hours(1)).ok())
}

/// "2026-11-24 08:00", "2026-11-24" (Tagesbeginn) oder relativ "+30s", "+10m", "+2h", "+7d"
pub fn parse_when(s: &str, now: DateTime<Local>) -> Result<DateTime<Local>> {
    let s = s.trim();
    if let Some(rel) = s.strip_prefix('+') {
        // Die Einheit ist das letzte Zeichen, nicht das letzte Byte: "+1é" ließe split_at sonst
        // mitten im Zeichen trennen und in Panik geraten
        let unit_at = rel.char_indices().next_back().map_or(0, |(i, _)| i);
        let (num, unit) = rel.split_at(unit_at);
        let n: i64 = num
            .parse()
            .with_context(|| crate::tr!("err.when", s = format!("{s:?}")))?;
        // try_* statt der panickenden Konstrukturen: die Eingabe kommt von Clients
        let d = match unit {
            "s" => Duration::try_seconds(n),
            "m" => Duration::try_minutes(n),
            "h" => Duration::try_hours(n),
            "d" => Duration::try_days(n),
            _ => bail!(crate::tr!("err.unit", s = format!("{s:?}"))),
        }
        .with_context(|| crate::tr!("err.when_large", s = format!("{s:?}")))?;
        return now
            .checked_add_signed(d)
            .with_context(|| crate::tr!("err.when_range", s = format!("{s:?}")));
    }
    for format in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, format) {
            return local(dt);
        }
    }
    let date = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .with_context(|| crate::tr!("err.when_format", s = format!("{s:?}")))?;
    local(date.and_time(NaiveTime::MIN))
}

fn fmt_ts(ts: i64) -> String {
    // Sekunden nur, wenn der Zeitpunkt nicht auf eine volle Minute fällt (z. B. "+30s")
    let format = if ts % 60 == 0 {
        "%Y-%m-%d %H:%M"
    } else {
        "%Y-%m-%d %H:%M:%S"
    };
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|t| t.format(format).to_string())
        .unwrap_or_default()
}

/// Ein Beginn um Mitternacht ist ein ganzer Tag: "2026-10-01" statt "2026-10-01 00:00".
fn fmt_from(ts: i64) -> String {
    match Local.timestamp_opt(ts, 0).single() {
        Some(t) if t.time() == NaiveTime::MIN => t.format("%Y-%m-%d").to_string(),
        _ => fmt_ts(ts),
    }
}

/// Ein Ende um Mitternacht schließt den Vortag ein: "bis einschließlich 2027-02-15".
fn fmt_until(ts: i64) -> String {
    match Local.timestamp_opt(ts, 0).single() {
        Some(t) if t.time() == NaiveTime::MIN => crate::tr!(
            "sched.desc_inclusive",
            date = (t - Duration::days(1)).format("%Y-%m-%d")
        ),
        _ => fmt_ts(ts),
    }
}

impl Weekly {
    /// Ganze Tage, ohne Uhrzeit angegeben
    pub fn whole_days(days: Vec<Weekday>) -> Self {
        Weekly {
            days,
            start: NaiveTime::MIN,
            end: NaiveTime::MIN,
            every: 1,
        }
    }

    /// Tag, an dem der Abschnitt begann, der t enthält (über Mitternacht der Vortag)
    fn segment_day(&self, t: DateTime<Local>) -> NaiveDate {
        let day = t.date_naive();
        if self.overnight() && t.time() < self.end {
            day.pred_opt().unwrap_or(day)
        } else {
            day
        }
    }

    pub fn all_day(&self) -> bool {
        self.start == self.end
    }

    fn overnight(&self) -> bool {
        self.end < self.start
    }

    fn contains(&self, t: DateTime<Local>) -> bool {
        let (day, time) = (t.weekday(), t.time());
        if self.all_day() {
            self.days.contains(&day)
        } else if self.overnight() {
            (self.days.contains(&day) && time >= self.start)
                || (self.days.contains(&day.pred()) && time < self.end)
        } else {
            self.days.contains(&day) && self.start <= time && time < self.end
        }
    }

    /// Ende des Abschnitts, der t enthält
    fn end_after(&self, t: DateTime<Local>) -> Option<DateTime<Local>> {
        let mut date = t.date_naive();
        if self.all_day() {
            // Bis zum Beginn des ersten folgenden Tages, der nicht dazugehört
            date = date.succ_opt()?;
            for _ in 0..7 {
                if !self.days.contains(&date.weekday()) {
                    break;
                }
                date = date.succ_opt()?;
            }
            return local_or_later(date.and_time(NaiveTime::MIN));
        }
        if self.overnight() && t.time() >= self.start {
            date = date.succ_opt()?;
        }
        local_or_later(date.and_time(self.end))
    }
}

impl TimeSpec {
    pub fn active_at(&self, t: DateTime<Local>) -> bool {
        let ts = t.timestamp();
        if self.from.is_some_and(|from| ts < from) || self.until.is_some_and(|until| ts >= until) {
            return false;
        }
        self.weekly
            .as_ref()
            .is_none_or(|w| w.contains(t) && self.in_rhythm(w, t))
    }

    /// Bei "alle n Wochen": liegt t in einer der Wochen, gezählt ab der Woche des Beginns?
    fn in_rhythm(&self, w: &Weekly, t: DateTime<Local>) -> bool {
        let Some(from) = self
            .from
            .filter(|_| w.every > 1)
            .and_then(|f| Local.timestamp_opt(f, 0).single())
        else {
            return true;
        };
        let monday = |d: NaiveDate| d - Duration::days(d.weekday().num_days_from_monday() as i64);
        let weeks = (monday(w.segment_day(t)) - monday(from.date_naive())).num_days() / 7;
        weeks.rem_euclid(w.every as i64) == 0
    }

    /// Zeitpunkte in [start, end], zu denen der Eintrag aktiv wird; dazu start, falls er dann
    /// schon aktiv ist. Nur an diesen Zeitpunkten kann sich ein Konflikt ergeben.
    pub fn activations(
        &self,
        start: DateTime<Local>,
        end: DateTime<Local>,
    ) -> Vec<DateTime<Local>> {
        let mut candidates = vec![start];
        if let Some(from) = self.from.and_then(|f| Local.timestamp_opt(f, 0).single()) {
            candidates.push(from);
        }
        if let Some(w) = &self.weekly {
            let mut day = start.date_naive();
            while day <= end.date_naive() {
                if w.days.contains(&day.weekday())
                    && let Some(t) = local_or_later(day.and_time(w.start))
                {
                    candidates.push(t);
                }
                let Some(next) = day.succ_opt() else { break };
                day = next;
            }
        }
        candidates
            .into_iter()
            .filter(|t| *t >= start && *t <= end && self.active_at(*t))
            .collect()
    }

    /// Wann der gerade laufende Abschnitt endet; None, wenn er nicht endet
    pub fn current_end(&self, t: DateTime<Local>) -> Option<DateTime<Local>> {
        let until = self.until.and_then(|u| Local.timestamp_opt(u, 0).single());
        let weekly = self.weekly.as_ref().and_then(|w| w.end_after(t));
        match (until, weekly) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(w) = &self.weekly {
            let rhythm = if w.every > 1 {
                crate::tr!("sched.desc_every", n = w.every)
            } else {
                crate::tr!("sched.desc_weekly")
            };
            if w.all_day() {
                parts.push(crate::tr!(
                    "sched.desc_all_day",
                    rhythm = rhythm,
                    days = days_str(&w.days)
                ));
            } else {
                parts.push(crate::tr!(
                    "sched.desc_times",
                    rhythm = rhythm,
                    days = days_str(&w.days),
                    start = w.start.format("%H:%M"),
                    end = w.end.format("%H:%M")
                ));
            }
        }
        match (self.from, self.until) {
            (Some(f), Some(u)) => parts.push(crate::tr!(
                "sched.desc_from_until",
                from = fmt_from(f),
                until = fmt_until(u)
            )),
            (Some(f), None) => parts.push(crate::tr!("sched.desc_from", from = fmt_from(f))),
            (None, Some(u)) => parts.push(crate::tr!("sched.desc_until", until = fmt_until(u))),
            (None, None) if self.weekly.is_none() => parts.push(crate::tr!("cal.permanent_lc")),
            (None, None) => {}
        }
        parts.join(", ")
    }
}

impl Entry {
    pub fn active_at(&self, t: DateTime<Local>) -> bool {
        self.time.active_at(t)
    }

    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            Kind::Pin { .. } => "pin",
            Kind::Exclusive { .. } => "exklusiv",
            Kind::Window { .. } => "fenster",
            Kind::Maintenance { .. } => "wartung",
        }
    }

    /// Art des Eintrags zum Lesen, in der aktuellen Sprache
    pub fn kind_label(&self) -> String {
        let key = match self.kind {
            Kind::Pin { .. } => "sched.label.pin",
            Kind::Exclusive { .. } => "sched.label.exclusive",
            Kind::Window { .. } => "sched.label.window",
            Kind::Maintenance { .. } => "sched.label.maintenance",
        };
        crate::tr!(key)
    }

    /// Die Art des Eintrags für die öffentliche Anzeige: bei Exklusiv ohne die IDs von
    /// Personen, Schlüsseln und Gruppen, die sonst nach außen stehen könnten.
    pub fn public_kind(&self) -> Kind {
        match &self.kind {
            Kind::Exclusive { .. } => Kind::Exclusive {
                keys: Vec::new(),
                users: Vec::new(),
                groups: Vec::new(),
            },
            other => other.clone(),
        }
    }

    /// Gegenstand für die öffentliche Anzeige. Bei exklusiver Nutzung werden keine Personen
    /// genannt, es steht nur dort, wie viele Personen und Schlüssel zugelassen sind; Gruppen
    /// dürfen beim Namen genannt werden, weil Gruppen ohnehin sichtbar sind. `group` liefert
    /// den Namen zu einer Gruppen-ID, sonst bleibt die Nummer stehen.
    pub fn public_subject(&self, group: impl Fn(i64) -> Option<String>) -> String {
        let Kind::Exclusive {
            keys,
            users,
            groups,
        } = &self.kind
        else {
            return self.subject();
        };
        [
            (!users.is_empty()).then(|| only(users.len(), "sched.only_users")),
            (!keys.is_empty()).then(|| only(keys.len(), "sched.only_keys")),
            (!groups.is_empty()).then(|| {
                named_list(
                    groups,
                    &crate::tr!("sched.group_one"),
                    &crate::tr!("sched.group_many"),
                    group,
                )
            }),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; ")
    }

    pub fn subject(&self) -> String {
        match &self.kind {
            Kind::Pin {
                node,
                engine,
                model,
            } => crate::tr!(
                "sched.pin_subject",
                engine = engine,
                model = model,
                node = node
            ),
            Kind::Exclusive {
                keys,
                users,
                groups,
            } => {
                let ids = |ids: &[i64]| {
                    ids.iter()
                        .map(|i| format!("#{i}"))
                        .collect::<Vec<_>>()
                        .join(",")
                };
                [
                    ("sched.subject_keys", keys),
                    ("sched.subject_users", users),
                    ("sched.subject_groups", groups),
                ]
                .iter()
                .filter(|(_, ids)| !ids.is_empty())
                .map(|(label, list)| format!("{} {}", crate::tr!(label), ids(list)))
                .collect::<Vec<_>>()
                .join("; ")
            }
            Kind::Window { models } => models.join(", "),
            Kind::Maintenance { node } => node.clone(),
        }
    }

    /// Kurzbezeichnung für Meldungen
    pub fn label(&self) -> String {
        let id = if self.id == 0 {
            crate::tr!("sched.new_entry")
        } else {
            format!("#{}", self.id)
        };
        format!("{id} ({} {})", self.kind_name(), self.subject())
    }
}

/// Eine Aufzählung mit Namen, zum Beispiel »Gruppen ki-praktikum, übung«;
/// unbekannte IDs bleiben #id, bei einem Eintrag passt die Einzahl.
pub fn named_list(
    ids: &[i64],
    one: &str,
    many: &str,
    name: impl Fn(i64) -> Option<String>,
) -> String {
    let list = ids
        .iter()
        .map(|id| name(*id).unwrap_or_else(|| format!("#{id}")))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{} {}", if ids.len() == 1 { one } else { many }, list)
}

/// Wie viele Personen oder Schlüssel bei einer exklusiven Nutzung zugelassen sind, ohne Namen;
/// `key` hat die Formen .one und .other
fn only(n: usize, key: &str) -> String {
    let form = if n == 1 { "one" } else { "other" };
    crate::i18n::tr(&format!("{key}.{form}"), &[("n", &n)])
}

/// Prüft den ganzen Zeitplan: Die gleichzeitig gepinnten Modelle eines Rechners müssen in seinen
/// Speicher passen, exklusive Einträge und Modellzeitfenster dürfen sich nicht überschneiden, und
/// ein gepinntes Modell muss in jedem Modellzeitfenster verfügbar sein, das es berührt.
/// `need` liefert den Speicherbedarf eines Pins, `budget` den Speicher eines Rechners.
pub fn check_conflicts(
    entries: &[Entry],
    now: DateTime<Local>,
    need: impl Fn(&Entry) -> u64,
    budget: impl Fn(&str) -> u64,
) -> Result<()> {
    // Wöchentliche Einträge wiederholen sich; nach dem letzten Beginn decken so viele Wochen
    // alle Kombinationen ab, wie das kleinste gemeinsame Vielfache der Rhythmen angibt.
    let latest_start = entries
        .iter()
        .filter_map(|e| e.time.from)
        .max()
        .unwrap_or(0);
    let latest = Local
        .timestamp_opt(latest_start, 0)
        .single()
        .unwrap_or(now)
        .max(now);
    let gcd = |mut a: i64, mut b: i64| {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    let cycle = entries
        .iter()
        .filter_map(|e| e.time.weekly.as_ref().map(|w| w.every.max(1) as i64))
        .fold(1, |acc, n| (acc * n / gcd(acc, n)).min(52 * 52));
    // Der Zyklus muss das kleinste gemeinsame Vielfache aller Rhythmen abdecken (zwei Pins mit
    // every=8 und every=13 teilen sich erst in Woche 104 wieder); 52·52 genügt für alle Paare
    // von Rhythmen bis 52 Wochen. Ein früherer Deckel bei 52 ließ solche Überschneidungen unentdeckt.
    let end = latest + Duration::weeks(cycle.max(2) + 1);

    let instants: BTreeSet<DateTime<Local>> = entries
        .iter()
        .flat_map(|e| e.time.activations(now, end))
        .collect();
    for t in instants {
        let when = t.format("%Y-%m-%d %H:%M");
        let active: Vec<&Entry> = entries.iter().filter(|e| e.active_at(t)).collect();

        for kind in ["exklusiv", "fenster"] {
            let same: Vec<String> = active
                .iter()
                .filter(|e| e.kind_name() == kind)
                .map(|e| e.label())
                .collect();
            if same.len() > 1 {
                bail!(
                    "{}",
                    crate::tr!(
                        "sched.conflict_overlap",
                        when = when,
                        entries = same.join(&crate::tr!("common.and"))
                    )
                );
            }
        }

        let pins: Vec<(&Entry, &str, String)> = active
            .iter()
            .filter_map(|e| match &e.kind {
                Kind::Pin {
                    node,
                    engine,
                    model,
                } => Some((*e, node.as_str(), format!("{engine}/{model}"))),
                _ => None,
            })
            .collect();
        for window in &active {
            if let Kind::Window { models } = &window.kind
                && let Some((pin, _, _)) = pins.iter().find(|(_, _, m)| !models.contains(m))
            {
                bail!(
                    "{}",
                    crate::tr!(
                        "sched.conflict_window",
                        when = when,
                        pin = pin.label(),
                        window = window.label()
                    )
                );
            }
        }

        for maintenance in &active {
            if let Kind::Maintenance { node } = &maintenance.kind
                && let Some((pin, _, _)) = pins.iter().find(|(_, n, _)| n == node)
            {
                bail!(
                    "{}",
                    crate::tr!(
                        "sched.conflict_maintenance",
                        when = when,
                        pin = pin.label(),
                        node = node,
                        maintenance = maintenance.label()
                    )
                );
            }
        }

        let mut nodes: Vec<&str> = pins.iter().map(|(_, n, _)| *n).collect();
        nodes.sort();
        nodes.dedup();
        for node in nodes {
            let mut on_node: Vec<&Entry> = pins
                .iter()
                .filter(|(_, n, _)| *n == node)
                .map(|(e, _, _)| *e)
                .collect();
            // Dasselbe Modell zweimal gepinnt belegt seinen Speicher nur einmal
            on_node.sort_by_key(|e| e.subject());
            on_node.dedup_by_key(|e| e.subject());
            let sum: u64 = on_node.iter().map(|e| need(e)).sum();
            if sum > budget(node) {
                let list = on_node
                    .iter()
                    .map(|e| format!("{} ({} MB)", e.subject(), need(e)))
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!(
                    "{}",
                    crate::tr!(
                        "sched.conflict_memory",
                        when = when,
                        node = node,
                        sum = sum,
                        budget = budget(node),
                        list = list
                    )
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Local> {
        parse_when(s, Local::now()).unwrap()
    }

    fn time(from: Option<&str>, until: Option<&str>, weekly: Option<(&str, &str)>) -> TimeSpec {
        TimeSpec {
            from: from.map(|s| at(s).timestamp()),
            until: until.map(|s| at(s).timestamp()),
            weekly: weekly.map(|(days, range)| {
                let (start, end) = parse_time_range(range).unwrap();
                Weekly {
                    days: parse_days(days).unwrap(),
                    start,
                    end,
                    every: 1,
                }
            }),
        }
    }

    fn pin(node: &str, model: &str, t: TimeSpec) -> Entry {
        let kind = Kind::Pin {
            node: node.into(),
            engine: "ollama".into(),
            model: model.into(),
        };
        Entry {
            id: 0,
            kind,
            time: t,
            note: String::new(),
            created_by: None,
        }
    }

    fn window(models: &[&str], t: TimeSpec) -> Entry {
        let kind = Kind::Window {
            models: models.iter().map(|m| m.to_string()).collect(),
        };
        Entry {
            id: 0,
            kind,
            time: t,
            note: String::new(),
            created_by: None,
        }
    }

    fn exclusive(keys: &[i64], t: TimeSpec) -> Entry {
        let kind = Kind::Exclusive {
            keys: keys.to_vec(),
            users: Vec::new(),
            groups: Vec::new(),
        };
        Entry {
            id: 0,
            kind,
            time: t,
            note: String::new(),
            created_by: None,
        }
    }

    const NOW: &str = "2026-11-20 12:00";

    fn check(entries: &[Entry]) -> Result<()> {
        let need = |e: &Entry| {
            if e.subject().contains("gross") {
                600
            } else {
                300
            }
        };
        check_conflicts(entries, at(NOW), need, |_| 1000)
    }

    #[test]
    fn relative_times_are_bounded() {
        // Die Angabe kommt von Clients; die alten chrono-Konstrukturen hätten gepanickt
        let now = at(NOW);
        assert!(parse_when("+30s", now).is_ok());
        assert!(
            parse_when("+99999999999999999d", now).is_err(),
            "übersteht try_days nicht"
        );
        assert!(
            parse_when("+9223372036854775807s", now).is_err(),
            "übersteht try_seconds nicht"
        );
        assert!(parse_when("+5x", now).is_err(), "unbekannte Einheit");
        // Mehrbyte-Zeichen am Ende: Fehler statt Panik
        assert!(parse_when("+1é", now).is_err());
        assert!(parse_when("+10μ", now).is_err());
        assert!(parse_when("+é", now).is_err());
    }

    #[test]
    fn conflict_across_long_weekly_cycles_is_found() {
        // Pins mit every=8 und every=13 teilen sich erst in Woche 96 wieder; der alte
        // Deckel des Zyklus bei 52 Wochen ließ diese Überschneidung unentdeckt
        let base = |from: &str, every: u32| {
            let (start, end) = parse_time_range("14:00-16:00").unwrap();
            TimeSpec {
                from: Some(at(from).timestamp()),
                until: None,
                weekly: Some(Weekly {
                    days: parse_days("fr").unwrap(),
                    start,
                    end,
                    every,
                }),
            }
        };
        // 35 Tage Versatz = 5 Wochen: die gemeinsame Woche ist die 96. ab dem früheren from
        let a = pin("spark", "gross:a", base(NOW, 8));
        let b = pin("spark", "gross:b", base("+35d", 13));
        assert!(
            check(std::slice::from_ref(&a)).is_ok(),
            "einzeln passt je ein gross in 1000 MB"
        );
        assert!(
            check(&[a, b]).is_err(),
            "in Woche 96 sind beide aktiv: 1200 von 1000 MB"
        );
    }

    #[test]
    fn same_pin_twice_counts_once() {
        let a = pin(
            "spark",
            "gross:a",
            time(None, None, Some(("mo-fr", "08:00-18:00"))),
        );
        let twice = pin(
            "spark",
            "gross:a",
            time(None, None, Some(("mo", "09:00-10:00"))),
        );
        assert!(check(&[a, twice]).is_ok(), "600 MB, nicht 1200 MB");
    }

    #[test]
    fn public_subject_names_groups_but_not_people() {
        let entry = |keys: &[i64], users: &[i64], groups: &[i64]| Entry {
            id: 0,
            kind: Kind::Exclusive {
                keys: keys.to_vec(),
                users: users.to_vec(),
                groups: groups.to_vec(),
            },
            time: TimeSpec::default(),
            note: String::new(),
            created_by: None,
        };
        let group = |id: i64| (id == 5).then(|| "ki-praktikum".to_string());
        assert_eq!(
            entry(&[], &[3], &[5]).public_subject(group),
            "Exklusiv für einen Benutzer; Gruppe ki-praktikum"
        );
        assert_eq!(
            entry(&[7], &[3, 4], &[]).public_subject(group),
            "Exklusiv für 2 Benutzer; Exklusiv für einen Key"
        );
        // Zu einer Gruppe, die es nicht mehr gibt, bleibt die Nummer
        assert_eq!(entry(&[], &[], &[9]).public_subject(group), "Gruppe #9");
        // Die anderen Arten bleiben unverändert
        assert_eq!(
            pin("spark1", "qwen3:0.6b", time(None, None, None)).public_subject(group),
            "ollama/qwen3:0.6b auf spark1"
        );
    }

    #[test]
    fn days_and_times() {
        assert_eq!(
            parse_days("mo-mi,fr").unwrap(),
            [Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Fri]
        );
        assert_eq!(days_str(&parse_days("fr,mo").unwrap()), "mo,fr");
        assert!(parse_days("xy").is_err());
        let backwards = parse_days("fr-mo").unwrap_err().to_string();
        assert!(
            backwards.contains("rückwärts") && backwards.contains("fr-mo"),
            "{backwards}"
        );
        // Englische Kürzel gelten auch, etwa aus Datenbanken mit übersetzt gespeicherten Tagen
        assert_eq!(parse_days("Mon,Wed").unwrap(), parse_days("mo,mi").unwrap());
        assert_eq!(parse_days("mon-fri").unwrap(), parse_days("mo-fr").unwrap());
        // Gespeichert wird in jeder Sprache dasselbe
        let en = crate::i18n::Lang::parse("en").unwrap();
        let days = parse_days("mo-mi").unwrap();
        assert_eq!(en.with(|| days_code(&days)), "mo,di,mi");
        assert_eq!(en.with(|| days_str(&days)), "Mon,Tue,Wed");
        assert!(parse_time_range("08:00-08:00").is_err());
        assert!(parse_time_range("22:00-02:00").is_ok());
    }

    #[test]
    fn weekly_with_semester() {
        // 2026-11-23 ist ein Montag
        let t = time(
            Some("2026-10-01"),
            Some("2027-02-15"),
            Some(("mo,mi", "08:00-11:15")),
        );
        assert!(t.active_at(at("2026-11-23 08:00")));
        assert!(t.active_at(at("2026-11-25 11:14")));
        assert!(!t.active_at(at("2026-11-23 11:15")));
        assert!(!t.active_at(at("2026-11-24 09:00")));
        assert!(!t.active_at(at("2027-02-15 09:00")));
        assert!(!t.active_at(at("2026-09-28 09:00")));
        let acts: Vec<String> = t
            .activations(at("2026-11-23 09:00"), at("2026-11-30 23:00"))
            .iter()
            .map(|t| t.format("%d. %H:%M").to_string())
            .collect();
        assert_eq!(acts, ["23. 09:00", "25. 08:00", "30. 08:00"]);
        assert_eq!(
            t.current_end(at("2026-11-23 09:00")),
            Some(at("2026-11-23 11:15"))
        );
    }

    #[test]
    fn pins_not_during_maintenance() {
        let wartung = |t| Entry {
            id: 0,
            kind: Kind::Maintenance { node: "n".into() },
            time: t,
            note: String::new(),
            created_by: None,
        };
        let morning = time(Some("2026-11-24 08:00"), Some("2026-11-24 12:00"), None);
        let err = check(&[
            pin("n", "klein", time(None, None, None)),
            wartung(morning.clone()),
        ])
        .unwrap_err()
        .to_string();
        assert!(err.contains("fällt in die Wartung von n"), "{err}");
        // Auf einem anderen Rechner oder zu einer anderen Zeit kein Problem
        assert!(
            check(&[
                pin("m", "klein", time(None, None, None)),
                wartung(morning.clone())
            ])
            .is_ok()
        );
        assert!(
            check(&[
                pin("n", "klein", time(Some("2026-11-24 12:00"), None, None)),
                wartung(morning)
            ])
            .is_ok()
        );
    }

    #[test]
    fn every_second_week() {
        // Beginn Dienstag, 2026-11-24; alle 2 Wochen dienstags 10-12 Uhr
        let mut spec = time(Some("2026-11-24"), None, Some(("di", "10:00-12:00")));
        spec.weekly.as_mut().unwrap().every = 2;
        assert!(spec.active_at(at("2026-11-24 11:00")));
        assert!(!spec.active_at(at("2026-12-01 11:00")));
        assert!(spec.active_at(at("2026-12-08 11:00")));
        assert_eq!(
            spec.describe(),
            "alle 2 Wochen di 10:00-12:00, ab 2026-11-24"
        );
        // Über Mitternacht zählt die Woche, in der der Abschnitt beginnt: So 22 bis Mo 02 Uhr
        let mut night = time(Some("2026-11-22"), None, Some(("so", "22:00-02:00")));
        night.weekly.as_mut().unwrap().every = 2;
        assert!(night.active_at(at("2026-11-23 01:00")));
        assert!(!night.active_at(at("2026-11-30 01:00")));
        // Zwei Pins im Wechsel passen, obwohl beide zusammen zu groß wären
        let mut a = time(Some("2026-11-24"), None, Some(("di", "10:00-12:00")));
        let mut b = time(Some("2026-12-01"), None, Some(("di", "10:00-12:00")));
        a.weekly.as_mut().unwrap().every = 2;
        b.weekly.as_mut().unwrap().every = 2;
        assert!(check(&[pin("n", "gross-a", a.clone()), pin("n", "gross-b", b)]).is_ok());
        assert!(
            check(&[
                pin("n", "gross-a", a),
                pin(
                    "n",
                    "gross-c",
                    time(None, None, Some(("di", "11:00-13:00")))
                )
            ])
            .is_err()
        );
    }

    #[test]
    fn weekly_whole_days() {
        let w = Weekly::whole_days(parse_days("sa,so").unwrap());
        let at = |s: &str| {
            Local
                .from_local_datetime(&NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap())
                .unwrap()
        };
        // 2026-11-21 ist ein Samstag
        assert!(w.contains(at("2026-11-21 00:00")) && w.contains(at("2026-11-22 23:59")));
        assert!(!w.contains(at("2026-11-20 23:59")) && !w.contains(at("2026-11-23 00:00")));
        assert_eq!(
            w.end_after(at("2026-11-21 10:00")),
            Some(at("2026-11-23 00:00"))
        );
        let spec = TimeSpec {
            from: None,
            until: None,
            weekly: Some(w),
        };
        assert_eq!(spec.describe(), "wöchentlich sa,so ganztags");
    }

    #[test]
    fn weekly_over_midnight() {
        // Freitag 22:00 bis Samstag 02:00
        let t = time(None, None, Some(("fr", "22:00-02:00")));
        assert!(!t.active_at(at("2026-11-20 21:59")));
        assert!(t.active_at(at("2026-11-20 22:00")));
        assert!(t.active_at(at("2026-11-21 01:59")));
        assert!(!t.active_at(at("2026-11-21 02:00")));
        assert!(
            !t.active_at(at("2026-11-20 01:00")),
            "Freitag früh gehört zu Donnerstag"
        );
        assert!(!t.active_at(at("2026-11-21 22:30")), "Samstag Abend nicht");
        assert_eq!(
            t.current_end(at("2026-11-20 23:00")),
            Some(at("2026-11-21 02:00"))
        );
        assert_eq!(
            t.current_end(at("2026-11-21 01:00")),
            Some(at("2026-11-21 02:00"))
        );
        // So 22:00 bis Mo 02:00: der Wochenwechsel
        let sunday = time(None, None, Some(("so", "22:00-02:00")));
        assert!(sunday.active_at(at("2026-11-23 01:00")));
    }

    #[test]
    fn permanent_and_relative() {
        let now = Local::now();
        assert!(TimeSpec::default().active_at(now));
        let t = TimeSpec {
            from: Some((now + Duration::minutes(10)).timestamp()),
            ..Default::default()
        };
        assert!(!t.active_at(now));
        assert!(t.active_at(parse_when("+11m", now).unwrap()));
        assert_eq!(TimeSpec::default().current_end(now), None);
    }

    #[test]
    fn pin_memory_only_when_overlapping() {
        let lecture = pin("a", "gross", time(None, None, Some(("mo", "08:00-10:00"))));
        let overlapping = pin(
            "a",
            "gross:b",
            time(Some("2026-11-23 09:00"), Some("2026-11-23 11:00"), None),
        );
        let after = pin(
            "a",
            "gross:b",
            time(Some("2026-11-23 10:00"), Some("2026-11-23 11:00"), None),
        );
        let other_node = pin(
            "b",
            "gross",
            time(Some("2026-11-23 09:00"), Some("2026-11-23 11:00"), None),
        );
        let small = pin("a", "klein", TimeSpec::default());

        let err = check(&[lecture.clone(), overlapping]).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("2026-11-23 09:00: auf a wären 1200 MB"),
            "{err}"
        );
        assert!(check(&[lecture.clone(), after]).is_ok());
        assert!(check(&[lecture.clone(), other_node]).is_ok());
        assert!(check(&[lecture.clone(), small.clone()]).is_ok());
        // Dauerhaft 300 + Vorlesung 600 + kurzer Zusatzpin 300 = 1200, aber nur montags ab 08:00
        let extra = pin(
            "a",
            "klein:b",
            time(Some("2026-11-30 07:00"), Some("2026-11-30 09:00"), None),
        );
        let err = check(&[lecture, small, extra]).unwrap_err();
        assert!(err.to_string().starts_with("2026-11-30 08:00"), "{err}");
    }

    #[test]
    fn exclusive_and_windows_must_not_overlap() {
        let exam = exclusive(&[1], time(None, None, Some(("mo", "08:00-10:00"))));
        let other = exclusive(
            &[2],
            time(Some("2026-11-23 09:30"), Some("2026-11-23 12:00"), None),
        );
        let later = exclusive(
            &[2],
            time(Some("2026-11-23 10:00"), Some("2026-11-23 12:00"), None),
        );
        let err = check(&[exam.clone(), other]).unwrap_err();
        assert!(err.to_string().contains("überschneiden sich"), "{err}");
        assert!(check(&[exam.clone(), later]).is_ok());

        let w1 = window(
            &["ollama/klein"],
            time(None, None, Some(("fr", "22:00-02:00"))),
        );
        let w2 = window(
            &["ollama/gross"],
            time(None, None, Some(("sa", "01:00-03:00"))),
        );
        assert!(
            check(&[w1.clone(), w2]).is_err(),
            "Überschneidung nach Mitternacht"
        );
        // Exklusive Nutzung und Modellzeitfenster dürfen sich überschneiden.
        assert!(check(&[exam, w1]).is_ok());
    }

    #[test]
    fn pins_must_be_available_in_windows() {
        let w = window(
            &["ollama/klein"],
            time(None, None, Some(("mo", "08:00-10:00"))),
        );
        let allowed = pin("a", "klein", TimeSpec::default());
        let forbidden = pin("a", "gross", TimeSpec::default());
        let outside = pin("a", "gross", time(None, None, Some(("mo", "10:00-12:00"))));
        assert!(check(&[w.clone(), allowed]).is_ok());
        let err = check(&[w.clone(), forbidden]).unwrap_err();
        assert!(err.to_string().contains("im Modellzeitfenster"), "{err}");
        assert!(check(&[w, outside]).is_ok());
    }
}
