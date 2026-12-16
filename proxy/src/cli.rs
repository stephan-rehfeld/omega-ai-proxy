//! Kommandozeile: wandelt Befehle in Aufrufe der Dienstschicht ([`crate::service`]) um und gibt
//! die Ergebnisse aus. Die Rechteprüfung liegt in der Dienstschicht. Ausgaben stehen in der Sprache
//! des Systems (siehe `main`: für alle Befehle außer serve ist das die Sprache der Installation).

use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::{Local, TimeZone};

use crate::{
    GdprCommand, GroupCommand, KeyCommand, LdapCommand, PoolCommand, QuotaCommand,
    RecordingCommand, ScheduleCommand, SessionCommand, TimeArgs, UserCommand,
    accounts::{Actor, Role},
    config::{Config, RecordingConfig},
    db::Db,
    l,
    ldap::{Directory, Person},
    quota::Limits,
    recording::Vault,
    scheduler::Scheduler,
    service::{
        KeyInput, Membership, QuotaInput, ScheduleInput, Service, TimeInput, UserInput, UserPatch,
    },
};

impl From<TimeArgs> for TimeInput {
    fn from(a: TimeArgs) -> Self {
        TimeInput {
            from: a.from,
            until: a.until,
            weekly: a.weekly,
            time: a.time,
            every: a.every,
            note: a.note,
        }
    }
}

fn when(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

/// Die Engines liefern die Modelle, gegen die Kontingente und Zeitplan geprüft werden.
async fn scheduler(config: Config, db: &Arc<Db>) -> Result<Arc<Scheduler>> {
    let sched = Scheduler::new(config.nodes, config.scheduler, db.clone())?;
    sched.reconcile().await;
    Ok(sched)
}

pub fn user(db: &Db, actor: &Actor, cmd: UserCommand, min_password_length: usize) -> Result<()> {
    let svc = Service::new(db, actor);
    let patch = |username: String, patch: UserPatch, done: String| -> Result<()> {
        svc.update_user(&username, &patch)?;
        println!("{username} {done}");
        Ok(())
    };
    match cmd {
        UserCommand::Add {
            username,
            email,
            role,
        } => {
            let u = svc.add_user(&UserInput {
                username,
                email,
                role,
            })?;
            println!(
                "{}",
                l!(
                    "Benutzer {}: {} ({})",
                    "user {}: {} ({})",
                    u.id,
                    u.username,
                    u.role.label()
                )
            );
        }
        UserCommand::List => {
            for info in svc.list_users()? {
                let u = info.user;
                let state = match (u.blocked, u.active) {
                    (true, _) => l!("gesperrt", "blocked"),
                    (false, false) => l!("deaktiviert", "deactivated"),
                    (false, true) => l!("aktiv", "active"),
                };
                println!(
                    "{:>4}  {:<16} {:<9} {:<12} {:<30} {}",
                    u.id,
                    u.username,
                    u.role.as_str(),
                    state,
                    u.email.unwrap_or_default(),
                    info.groups.join(",")
                );
            }
        }
        UserCommand::Role { username, role } => patch(
            username,
            UserPatch {
                role: Some(role.clone()),
                ..Default::default()
            },
            {
                let label = Role::parse(&role).map_or_else(|_| role.clone(), Role::label);
                l!("hat jetzt die Rolle {label}", "now has the role {label}")
            },
        )?,
        UserCommand::Password { username, password } => {
            let password = match password {
                Some(p) => p,
                None => crate::init::read_hidden(&l!(
                    "Passwort für {username}: ",
                    "password for {username}: "
                ))?,
            };
            svc.set_password(&username, &password, None, min_password_length)?;
            println!(
                "{}",
                l!(
                    "Passwort von {username} gesetzt",
                    "password of {username} set"
                )
            );
        }
        UserCommand::Block { username } => patch(
            username,
            UserPatch {
                blocked: Some(true),
                ..Default::default()
            },
            l!(
                "gesperrt; seine Keys werden abgewiesen",
                "blocked; their keys are rejected"
            ),
        )?,
        UserCommand::Unblock { username } => patch(
            username,
            UserPatch {
                blocked: Some(false),
                ..Default::default()
            },
            l!("entsperrt", "unblocked"),
        )?,
        UserCommand::Deactivate { username } => patch(
            username,
            UserPatch {
                active: Some(false),
                ..Default::default()
            },
            l!(
                "deaktiviert; seine Keys werden abgewiesen",
                "deactivated; their keys are rejected"
            ),
        )?,
        UserCommand::Activate { username } => patch(
            username,
            UserPatch {
                active: Some(true),
                ..Default::default()
            },
            l!("aktiviert", "activated"),
        )?,
    }
    Ok(())
}

pub fn group(db: &Db, actor: &Actor, cmd: GroupCommand) -> Result<()> {
    let svc = Service::new(db, actor);
    match cmd {
        GroupCommand::Create { name } => {
            let g = svc.create_group(&name)?;
            println!("{}", l!("Gruppe {}: {}", "group {}: {}", g.id, g.name));
        }
        GroupCommand::List => {
            for g in svc.list_groups()? {
                println!(
                    "{}",
                    l!(
                        "{:>4}  {:<20} {} Mitglieder  verwaltet von {}",
                        "{:>4}  {:<20} {} members  managed by {}",
                        g.group.id,
                        g.group.name,
                        g.members,
                        g.owner.unwrap_or_else(|| "-".into())
                    )
                );
            }
        }
        GroupCommand::Show { name } => {
            let d = svc.show_group(&name)?;
            println!(
                "{}",
                l!(
                    "Gruppe {} (#{}), verwaltet von {}",
                    "group {} (#{}), managed by {}",
                    d.group.name,
                    d.group.id,
                    d.owner.unwrap_or_else(|| "-".into())
                )
            );
            for m in d.members {
                let state = match m.state.as_str() {
                    "no_account" | "locked" | "disabled" => {
                        crate::tr!(&format!("member.{}", m.state))
                    }
                    role => Role::parse(role).map_or_else(|_| role.to_string(), Role::label),
                };
                println!("      {:<16} {}", m.username, state);
            }
            for q in d.quotas {
                println!(
                    "      {}",
                    l!(
                        "Kontingent #{} {}: {}",
                        "quota #{} {}: {}",
                        q.id,
                        q.name,
                        q.describe()
                    )
                );
            }
        }
        GroupCommand::Add { name, usernames } => {
            // Ohne Verzeichnis ist die Adresse von Personen ohne Konto unbekannt; sie bekommen
            // keine Einladung
            let people: Vec<_> = usernames.into_iter().map(|u| (u, None)).collect();
            for (u, added) in svc.add_members(&name, &people)? {
                let note = match added {
                    Membership::Existing => l!("war schon Mitglied", "was already a member"),
                    Membership::New => l!("hinzugefügt", "added"),
                    Membership::NoAccount => l!(
                        "hinzugefügt, hat noch kein Konto",
                        "added, has no account yet"
                    ),
                };
                println!("{u}: {note}");
            }
        }
        GroupCommand::Remove { name, username } => {
            svc.remove_member(&name, &username)?;
            println!(
                "{}",
                l!(
                    "{username} aus {name} entfernt",
                    "{username} removed from {name}"
                )
            );
        }
        GroupCommand::Delete { name } => {
            svc.delete_group(&name)?;
            println!("{}", l!("Gruppe {name} gelöscht", "group {name} deleted"));
        }
    }
    Ok(())
}

pub fn key(db: &Db, actor: &Actor, cmd: KeyCommand) -> Result<()> {
    let svc = Service::new(db, actor);
    match cmd {
        KeyCommand::Create {
            name,
            is_super,
            quota,
            owner,
        } => {
            let key = svc.create_key(
                &KeyInput {
                    name: name.clone(),
                    quota_id: quota,
                    is_super,
                    owner,
                    uncensored: false,
                    purpose: None,
                },
                None,
            )?;
            let kind = if is_super {
                l!("Super-Key", "super key")
            } else {
                "Key".into()
            };
            println!("{kind} {} ({name}): {}", key.id, key.key);
        }
        KeyCommand::List => {
            println!(
                "{:>4}  {:<18} {:<12} {:<17} {:<10} {:<22} {:>10} {:>8} {:>12} {:>8}",
                "ID",
                "Name",
                l!("Inhaber", "Owner"),
                l!("Präfix", "Prefix"),
                l!("Zustand", "State"),
                l!("Kontingent", "Quota"),
                l!("Token heute", "Tokens today"),
                l!("Anfr. heute", "Req. today"),
                l!("Token gesamt", "Tokens total"),
                l!("Anfr. ges.", "Req. total")
            );
            for info in svc.list_keys()? {
                let k = &info.key;
                let state = if k.revoked {
                    l!("widerrufen", "revoked")
                } else {
                    l!("aktiv", "active")
                };
                let quota = match (k.is_super, &info.quota) {
                    (true, _) => l!("Super-Key", "super key"),
                    (false, None) => l!("unbegrenzt", "unlimited"),
                    (false, Some(q)) => format!("{} (#{})", q.name, q.id),
                };
                println!(
                    "{:>4}  {:<18} {:<12} {}…  {state:<10} {quota:<22} {:>10} {:>8} {:>12} {:>8}  {}",
                    k.id,
                    k.name,
                    info.owner.as_deref().unwrap_or("-"),
                    k.prefix,
                    info.usage.day.tokens(),
                    info.usage.day.requests,
                    info.usage.total.tokens(),
                    info.usage.total.requests,
                    info.recording.unwrap_or_default()
                );
            }
        }
        KeyCommand::Revoke { id } => {
            svc.revoke_key(id)?;
            println!("{}", l!("Key {id} widerrufen", "key {id} revoked"));
        }
        KeyCommand::Quota { id, quota } => {
            let quota = match quota.as_str() {
                "none" => None,
                q => Some(q.parse().with_context(|| {
                    crate::l!(
                        "Kontingent als ID oder \"none\" angeben",
                        "give the quota as an ID or \"none\""
                    )
                })?),
            };
            svc.set_key_quota(id, quota)?;
            let quota = quota
                .map(|q| format!("#{q}"))
                .unwrap_or_else(|| l!("unbegrenzt", "unlimited"));
            println!(
                "{}",
                l!("Key {id}: Kontingent {quota}", "key {id}: quota {quota}")
            );
        }
    }
    Ok(())
}

pub async fn schedule(
    config: Config,
    db: Arc<Db>,
    actor: &Actor,
    cmd: ScheduleCommand,
) -> Result<()> {
    let svc = Service::new(&db, actor);
    let input = match cmd {
        ScheduleCommand::List => {
            for e in svc.list_schedule()? {
                let state = if e.active {
                    l!("aktiv", "active")
                } else {
                    String::new()
                };
                println!(
                    "{:>4}  {:<8} {:<40} {:<50} {:<6} {}",
                    e.entry.id,
                    e.entry.kind_name(),
                    e.subject,
                    e.describe,
                    state,
                    e.entry.note
                );
            }
            return Ok(());
        }
        ScheduleCommand::Remove { id } => {
            svc.remove_schedule(id)?;
            println!("{}", l!("Eintrag {id} entfernt", "entry {id} removed"));
            return Ok(());
        }
        ScheduleCommand::Pin { model, node, time } => ScheduleInput::Pin {
            model,
            node,
            time: time.into(),
        },
        ScheduleCommand::Exclusive {
            groups,
            users,
            keys,
            time,
        } => ScheduleInput::Exclusive {
            groups,
            users,
            keys,
            time: time.into(),
        },
        ScheduleCommand::Window { models, time } => ScheduleInput::Window {
            models,
            time: time.into(),
        },
        ScheduleCommand::Maintenance { node, time } => ScheduleInput::Maintenance {
            node,
            time: time.into(),
        },
    };
    actor.require(Role::Admin).with_context(|| {
        crate::l!(
            "den Zeitplan pflegen Administratoren",
            "administrators maintain the schedule"
        )
    })?;
    let sched = scheduler(config, &db).await?;
    let e = svc.add_schedule(&sched, &input)?;
    let size = e.mb.map(|mb| format!(" ({mb} MB)")).unwrap_or_default();
    println!(
        "{}",
        l!(
            "Eintrag {}: {} {}{size}, {}",
            "entry {}: {} {}{size}, {}",
            e.entry.id,
            e.entry.kind_name(),
            e.subject,
            e.describe
        )
    );
    Ok(())
}

pub async fn quota(config: Config, db: Arc<Db>, actor: &Actor, cmd: QuotaCommand) -> Result<()> {
    let svc = Service::new(&db, actor);
    match cmd {
        QuotaCommand::Create {
            name,
            group,
            user,
            shared,
            limits,
            models,
            time,
        } => {
            actor
                .require(Role::Lecturer)
                .with_context(|| crate::tr!("err.quotas_lecturer"))?;
            let input = QuotaInput {
                name,
                group: group.clone(),
                user: user.clone(),
                shared,
                tokens: Limits {
                    hour: limits.tokens_hour,
                    day: limits.tokens_day,
                    week: limits.tokens_week,
                    month: limits.tokens_month,
                    total: limits.tokens_total,
                },
                requests: Limits {
                    hour: limits.requests_hour,
                    day: limits.requests_day,
                    week: limits.requests_week,
                    month: limits.requests_month,
                    total: limits.requests_total,
                },
                models,
                uncensored: false,
                purpose: None,
                time: time.into(),
            };
            // Die Engines werden nur gefragt, wenn Modelle angegeben sind.
            let sched = if input.models.is_some() {
                scheduler(config, &db).await?
            } else {
                Scheduler::new(config.nodes, config.scheduler, db.clone())?
            };
            let q = svc.create_quota(&sched, &input)?;
            let target = match (group, user) {
                (Some(g), _) if shared => {
                    l!(" für Gruppe {g} (gemeinsam)", " for group {g} (shared)")
                }
                (Some(g), _) => l!(
                    " für Gruppe {g} (je Mitglied)",
                    " for group {g} (per member)"
                ),
                (_, Some(u)) => l!(" für {u}", " for {u}"),
                _ => String::new(),
            };
            println!(
                "{}",
                l!(
                    "Kontingent {}: {}{target}: {}",
                    "quota {}: {}{target}: {}",
                    q.quota.id,
                    q.quota.name,
                    q.describe
                )
            );
        }
        QuotaCommand::List => {
            for q in svc.list_quotas()? {
                println!(
                    "{:>4}  {:<20} {:<18} {} Keys  {}",
                    q.quota.id,
                    q.quota.name,
                    q.target.unwrap_or_else(|| "-".into()),
                    q.keys,
                    q.describe
                );
            }
        }
        QuotaCommand::Show { id } => {
            let d = svc.show_quota(id)?;
            let q = &d.info.quota;
            let now = Local::now();
            println!(
                "{}",
                l!(
                    "{} (#{id}), verwaltet von {}: {}",
                    "{} (#{id}), managed by {}: {}",
                    q.name,
                    d.info.owner.as_deref().unwrap_or("-"),
                    d.info.describe
                )
            );
            println!(
                "{:<14} {:<10} {:>12} {:>12} {:>10} {:>10}  {}",
                "Person",
                l!("Zeitraum", "Period"),
                "Token",
                l!("Grenze", "Limit"),
                l!("Anfragen", "Requests"),
                l!("Grenze", "Limit"),
                l!("endet", "ends")
            );
            for person in &d.usage {
                let name = match (&person.user, person.group_total) {
                    (_, true) => l!("Gruppe gesamt", "group total"),
                    (Some(u), _) => u.clone(),
                    (None, _) => l!("(ohne Inhaber)", "(no owner)"),
                };
                let u = &person.usage;
                for (p, c) in [
                    (crate::quota::Period::Hour, u.hour),
                    (crate::quota::Period::Day, u.day),
                    (crate::quota::Period::Week, u.week),
                    (crate::quota::Period::Month, u.month),
                    (crate::quota::Period::Total, u.total),
                ] {
                    let limit = |l: Option<u64>| l.map(|v| v.to_string()).unwrap_or("-".into());
                    let end = p
                        .end(now)
                        .map(|t| t.format(crate::tr!("fmt.datetime").as_str()).to_string())
                        .unwrap_or_default();
                    println!(
                        "{name:<14} {:<10} {:>12} {:>12} {:>10} {:>10}  {end}",
                        p.id(),
                        c.tokens(),
                        limit(q.tokens.get(p)),
                        c.requests,
                        limit(q.requests.get(p))
                    );
                }
            }
        }
        QuotaCommand::Remove { id } => {
            svc.remove_quota(id)?;
            println!("{}", l!("Kontingent {id} entfernt", "quota {id} removed"));
        }
    }
    Ok(())
}

pub fn recording(
    db: &Db,
    actor: &Actor,
    cfg: &RecordingConfig,
    cmd: RecordingCommand,
) -> Result<()> {
    let svc = Service::new(db, actor);
    match cmd {
        RecordingCommand::Start { key, count } => {
            let r = svc.start_recording(key, count, cfg, &Vault::open(db, &cfg.key_file)?)?;
            println!(
                "{}",
                l!(
                    "Aufzeichnung {}: die nächsten {count} Anfragen von Key {key}, {}",
                    "recording {}: the next {count} requests of key {key}, {}",
                    r.recording.id,
                    r.state
                )
            );
        }
        RecordingCommand::Stop { key } => {
            let r = svc.stop_recording(key, cfg)?;
            println!(
                "{}",
                l!(
                    "Aufzeichnung {} beendet mit {} Einträgen, {}",
                    "recording {} ended with {} entries, {}",
                    r.recording.id,
                    r.recording.written,
                    r.state
                )
            );
        }
        RecordingCommand::List => {
            for r in svc.list_recordings()? {
                let rec = &r.recording;
                let reason = rec
                    .end_reason
                    .as_deref()
                    .map(crate::recording::end_reason)
                    .unwrap_or_default();
                println!(
                    "{}",
                    l!(
                        "{:>4}  Key {:<4} {:>3} von {:<3} {:<40} {reason}",
                        "{:>4}  key {:<4} {:>3} of {:<3} {:<40} {reason}",
                        rec.id,
                        rec.key_id,
                        rec.written,
                        rec.count,
                        r.state
                    )
                );
            }
        }
        RecordingCommand::Download { id, out } => {
            let lines = svc.recording_lines(id, &Vault::open(db, &cfg.key_file)?)?;
            // Erst vollständig schreiben, dann umbenennen: Bricht das ab, bleibt die
            // Aufzeichnung erhalten und lässt sich innerhalb der Frist erneut holen.
            let partial = out.with_extension("part");
            {
                let mut file = std::fs::File::create(&partial)
                    .with_context(|| crate::l!("{} anlegen", "create {}", partial.display()))?;
                for line in &lines {
                    std::io::Write::write_all(&mut file, line.as_bytes())?;
                    std::io::Write::write_all(&mut file, b"\n")?;
                }
                file.sync_all()?;
            }
            std::fs::rename(&partial, &out)?;
            svc.recording_downloaded(id, false)?;
            println!(
                "{}",
                l!(
                    "{} Einträge nach {} geschrieben; die Aufzeichnung ist jetzt gelöscht",
                    "{} entries written to {}; the recording is now deleted",
                    lines.len(),
                    out.display()
                )
            );
        }
    }
    Ok(())
}

pub fn session(db: &Db, actor: &Actor, cmd: SessionCommand) -> Result<()> {
    let svc = Service::new(db, actor);
    match cmd {
        SessionCommand::Create { days, note } => {
            let (s, token) = svc.create_session(days, &note)?;
            println!(
                "{}",
                l!(
                    "Sitzung {} bis {}: {token}",
                    "session {} until {}: {token}",
                    s.id,
                    when(s.expires_at)
                )
            );
        }
        SessionCommand::List => {
            for s in svc.list_sessions()? {
                let state = if s.revoked {
                    l!("widerrufen", "revoked")
                } else {
                    l!("aktiv", "active")
                };
                println!(
                    "{}",
                    l!(
                        "{:>4}  {}…  bis {}  {state:<10} {}",
                        "{:>4}  {}…  until {}  {state:<10} {}",
                        s.id,
                        s.prefix,
                        when(s.expires_at),
                        s.note
                    )
                );
            }
        }
        SessionCommand::Revoke { id } => {
            svc.revoke_session(id)?;
            println!("{}", l!("Sitzung {id} widerrufen", "session {id} revoked"));
        }
    }
    Ok(())
}

/// Datenauskunft und Löschung nach DSGVO
pub fn gdpr(db: &Arc<Db>, actor: &Actor, cmd: GdprCommand) -> Result<()> {
    let svc = Service::new(db, actor);
    match cmd {
        GdprCommand::Report { username } => {
            print!("{}", crate::gdpr::render_html(&svc.gdpr_report(&username)?))
        }
        GdprCommand::Delete { username, confirm } => {
            let d = svc.gdpr_delete(&username, &confirm)?;
            let d = serde_json::to_string(&d)?;
            println!(
                "{}",
                l!("{username} gelöscht: {d}", "{username} deleted: {d}")
            );
        }
    }
    Ok(())
}

/// Rechner aus dem Pool nehmen; der laufende Proxy übernimmt das bei seinem nächsten Abgleich
pub fn pool(config: &Config, db: &Arc<Db>, actor: &Actor, cmd: PoolCommand) -> Result<()> {
    let svc = Service::new(db, actor);
    let nodes: Vec<String> = config.nodes.iter().map(|n| n.name.clone()).collect();
    match cmd {
        PoolCommand::Out { node, reason } => {
            svc.take_out_of_pool(&nodes, &node, &reason)?;
            println!(
                "{}",
                l!(
                    "{node} ist aus dem Pool genommen; der Proxy übernimmt das binnen 5 s",
                    "{node} is taken out of the pool; the proxy applies this within 5 s"
                )
            );
        }
        PoolCommand::In { node } => {
            svc.return_to_pool(&nodes, &node)?;
            println!(
                "{}",
                l!("{node} ist wieder im Pool", "{node} is back in the pool")
            );
        }
        PoolCommand::List => {
            for p in svc.pool_list()? {
                println!(
                    "{}",
                    l!(
                        "{:<10} seit {}  von {:<10} {}",
                        "{:<10} since {}  by {:<10} {}",
                        p.node,
                        when(p.since),
                        p.by,
                        p.reason
                    )
                );
            }
        }
    }
    Ok(())
}

/// Empfohlene Einstellungen der Engines und erkannte Probleme
pub async fn engines(config: Config, db: Arc<Db>, actor: &Actor) -> Result<()> {
    actor.require(Role::Admin)?;
    let sched = scheduler(config, &db).await?;
    for (i, node) in sched.nodes.iter().enumerate() {
        println!("{}:", node.name);
        for (engine, settings, issues) in sched.engine_report(i) {
            println!("  {}", engine.as_str());
            for s in settings {
                println!("    {s}");
            }
            for issue in issues {
                println!("    ! {issue}");
            }
        }
    }
    Ok(())
}

pub async fn ldap(config: &Config, db: &Db, actor: &Actor, cmd: LdapCommand) -> Result<()> {
    actor.require(Role::Admin)?;
    let cfg = config.ldap.clone().with_context(|| {
        crate::l!(
            "in der Konfiguration fehlt [ldap]",
            "[ldap] is missing in the configuration"
        )
    })?;
    println!(
        "{}",
        l!(
            "Server: {} (Verschlüsselung: {})",
            "server: {} (encryption: {})",
            cfg.url(),
            cfg.encryption.as_str()
        )
    );
    let dir = Directory::new(cfg);
    let show = |p: &Person| {
        println!(
            "{}  {}  {}  ({})",
            p.username,
            p.name.as_deref().unwrap_or("–"),
            p.email.as_deref().unwrap_or("–"),
            p.dn
        )
    };
    match cmd {
        LdapCommand::Find { username } => match dir.find(&username).await? {
            Some(p) => show(&p),
            None => println!(
                "{}",
                l!(
                    "kein eindeutiger Eintrag für {username}",
                    "no unique entry for {username}"
                )
            ),
        },
        LdapCommand::Search { query } => {
            let people = dir.search_people(&query.join(" ")).await?;
            people.iter().for_each(show);
            println!("{}", l!("{} Treffer", "{} matches", people.len()));
        }
        LdapCommand::Login { username } => {
            let password = crate::init::read_hidden(&l!(
                "Passwort für {username}: ",
                "password for {username}: "
            ))?;
            match dir.authenticate(&username, &password).await? {
                Some(p) => {
                    print!("{}", l!("Anmeldung erfolgreich: ", "sign-in successful: "));
                    show(&p);
                }
                None => println!(
                    "{}",
                    l!(
                        "Anmeldung abgewiesen: unbekannt oder Passwort falsch",
                        "sign-in rejected: unknown or wrong password"
                    )
                ),
            }
        }
        LdapCommand::Reconcile => {
            let r = dir.reconcile(db).await?;
            println!(
                "{}",
                l!(
                    "{} Konten deaktiviert, {} wieder aktiviert",
                    "{} accounts deactivated, {} reactivated",
                    r.deactivated,
                    r.reactivated
                )
            );
        }
    }
    Ok(())
}
