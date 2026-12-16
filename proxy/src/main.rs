mod accounts;
mod api;
mod auth;
mod cli;
mod config;
mod dashboard;
mod db;
mod engines;
mod forward;
mod gdpr;
mod help;
mod i18n;
mod init;
mod ldap;
mod mail;
mod metrics;
mod modalities;
mod months;
mod openai_api;
mod quota;
mod recording;
mod rollup;
mod routes;
mod schedule;
mod scheduler;
mod service;
#[cfg(test)]
mod testkit;
mod ui;
mod uncensored;

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};

use crate::{
    accounts::Actor,
    config::Config,
    db::Db,
    recording::{Recorder, Vault},
    routes::AppState,
    scheduler::Scheduler,
};

#[derive(Parser)]
#[command(version, about = "Omega AI Proxy")]
struct Cli {
    #[arg(short, long, default_value = "config.toml", global = true)]
    config: PathBuf,
    /// Act as this user, with the permissions of their role. Without it, the operator acts on the
    /// server with all permissions.
    #[arg(long = "as", global = true)]
    as_user: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Set up: asks for deployment, address, sign-in and engines and writes the configuration (with
    /// sudo to /etc/omega, otherwise into the current directory)
    Init(init::InitArgs),
    /// Start the proxy
    Serve,
    /// Manage users (administrators)
    #[command(subcommand)]
    User(UserCommand),
    /// Manage groups (group managers)
    #[command(subcommand)]
    Group(GroupCommand),
    /// Manage API keys
    #[command(subcommand)]
    Key(KeyCommand),
    /// Schedule: pins, exclusive use and model windows (administrators)
    #[command(subcommand)]
    Schedule(ScheduleCommand),
    /// GDPR data access report and erasure (administrators)
    #[command(subcommand)]
    Gdpr(GdprCommand),
    /// Take machines out of the pool and back in (administrators)
    #[command(subcommand)]
    Pool(PoolCommand),
    /// Quotas: how much keys may use (group managers)
    #[command(subcommand)]
    Quota(QuotaCommand),
    /// Stored usage (administrators)
    #[command(subcommand)]
    Usage(UsageCommand),
    /// Audit log (administrators)
    #[command(subcommand)]
    Audit(AuditCommand),
    /// Recording for debugging, only for your own keys
    #[command(subcommand)]
    Recording(RecordingCommand),
    /// Mails not sent yet, including those with errors (administrators)
    #[command(subcommand)]
    Outbox(OutboxCommand),
    /// Check mail sending and create templates (administrators)
    #[command(subcommand)]
    Mail(MailCommand),
    /// Sessions for the management API, for scripts
    #[command(subcommand)]
    Session(SessionCommand),
    /// Recommended engine settings and detected problems (administrators)
    Engines,
    /// Check the LDAP server settings (administrators)
    #[command(subcommand)]
    Ldap(LdapCommand),
}

#[derive(Subcommand)]
enum LdapCommand {
    /// Entry for a user name
    Find { username: String },
    /// Search people as in the interface
    Search { query: Vec<String> },
    /// Check sign-in; the password is read from standard input
    Login { username: String },
    /// Compare the accounts with the directory now, as the proxy does daily
    Reconcile,
}

#[derive(Subcommand)]
enum SessionCommand {
    /// Create a session; the token is shown only once
    Create {
        #[arg(long, default_value = "30")]
        days: u32,
        #[arg(long, default_value = "")]
        note: String,
    },
    List,
    Revoke {
        id: i64,
    },
}

#[derive(Subcommand)]
enum RecordingCommand {
    /// Record the next N requests of one of your own keys, including responses
    Start {
        key: i64,
        #[arg(long)]
        count: u32,
    },
    /// Stop the running recording of one of your own keys; it is then ready for download
    Stop { key: i64 },
    /// Your own recordings
    List,
    /// Save a finished recording as JSONL; it is deleted afterwards
    Download {
        id: i64,
        #[arg(long)]
        out: std::path::PathBuf,
    },
}

#[derive(Subcommand)]
enum OutboxCommand {
    List,
}

#[derive(Subcommand)]
enum MailCommand {
    /// Send a test mail directly through the SMTP server, without the outbox
    Test { to: String },
    /// Create missing templates with the default text and show the directory
    Templates,
}

#[derive(Subcommand)]
enum UserCommand {
    /// Create an account; with auth.registration = "ldap" or "local" this happens at registration
    Add {
        username: String,
        #[arg(long)]
        email: Option<String>,
        /// user, lecturer or admin
        #[arg(long, default_value = "user")]
        role: String,
    },
    List,
    /// Make group manager (lecturer) or administrator, or demote
    Role {
        username: String,
        role: String,
    },
    /// Set a password: for sign-in with password (auth.methods) or as an initial password to set up
    /// a passkey or authenticator app on the first sign-in
    Password {
        username: String,
        /// Read from standard input if omitted; on the command line everyone would see it in `ps`
        password: Option<String>,
    },
    /// Block: no sign-in, keys are rejected
    Block {
        username: String,
    },
    Unblock {
        username: String,
    },
    /// Deactivate, because the account is missing from the directory (LDAP comparison)
    Deactivate {
        username: String,
    },
    Activate {
        username: String,
    },
}

#[derive(Subcommand)]
enum GroupCommand {
    Create {
        name: String,
    },
    List,
    /// Members and quotas of the group
    Show {
        name: String,
    },
    /// Add people, even those without an account
    Add {
        name: String,
        #[arg(required = true)]
        usernames: Vec<String>,
    },
    Remove {
        name: String,
        username: String,
    },
    /// Delete a group; no quotas may be assigned to it anymore
    Delete {
        name: String,
    },
}

#[derive(Subcommand)]
enum KeyCommand {
    /// Create a new key; it is shown only once
    Create {
        name: String,
        /// Super key: may always do everything, regardless of all restrictions (administrators)
        #[arg(long = "super", conflicts_with = "quota")]
        is_super: bool,
        /// Quota the key is charged against; without it the key is unlimited (group managers and
        /// above)
        #[arg(long)]
        quota: Option<i64>,
        /// Owner, if not the acting user (administrators)
        #[arg(long)]
        owner: Option<String>,
    },
    /// Visible keys with usage today and in total
    List,
    Revoke {
        id: i64,
    },
    /// Change the quota of a key: ID or "none" for unlimited (only owner or operator)
    Quota {
        id: i64,
        quota: String,
    },
}

/// When an entry applies; permanently without any
#[derive(Args)]
pub struct TimeArgs {
    /// Start, e.g. "2026-11-24 08:00", "2026-11-24" or "+10m"
    #[arg(long)]
    from: Option<String>,
    /// End, format as for --from
    #[arg(long)]
    until: Option<String>,
    /// Weekdays, e.g. "mon,wed" or "mon-fri"
    #[arg(long)]
    weekly: Option<String>,
    /// Time for --weekly, e.g. "08:00-11:15" or across midnight "22:00-02:00"; without: all day
    #[arg(long, requires = "weekly")]
    time: Option<String>,
    /// Only every n-th week, counted from the week of --from (e.g. 2 for fortnightly)
    #[arg(long, requires = "weekly")]
    every: Option<u32>,
    /// Note, e.g. the course
    #[arg(long, default_value = "")]
    note: String,
}

#[derive(Subcommand)]
enum GdprCommand {
    /// Data access report as a printable HTML page on standard output
    Report { username: String },
    /// Delete all data of the person; cannot be undone, not for administrators
    Delete {
        username: String,
        /// The word DELETE (or LÖSCHEN) as confirmation
        #[arg(long)]
        confirm: String,
    },
}

#[derive(Subcommand)]
enum PoolCommand {
    /// Take out of the pool: no new requests, running ones finish, then the models are unloaded
    Out {
        node: String,
        /// Reason, e.g. "driver update"
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Take back into the pool
    In { node: String },
    /// Machines taken out by hand
    List,
}

#[derive(Subcommand)]
enum ScheduleCommand {
    /// Pin a model: guaranteed in memory, never evicted
    Pin {
        /// Engine and model, e.g. ollama/qwen3:0.6b, llamacpp/qwen3-0.6b, vllm/qwen2.5-0.5b
        model: String,
        /// Machine; only needed if several offer the model
        #[arg(long)]
        node: Option<String>,
        #[command(flatten)]
        time: TimeArgs,
    },
    /// Maintenance: the machine is not in the pool during this time
    Maintenance {
        node: String,
        #[command(flatten)]
        time: TimeArgs,
    },
    /// Exclusive use: only these groups, people and keys may use the system
    #[command(group = clap::ArgGroup::new("subjects").required(true).multiple(true))]
    Exclusive {
        /// Group names, e.g. "ai-2026"
        #[arg(long, value_delimiter = ',', group = "subjects")]
        groups: Vec<String>,
        /// User names
        #[arg(long, value_delimiter = ',', group = "subjects")]
        users: Vec<String>,
        /// Key IDs
        #[arg(long, value_delimiter = ',', group = "subjects")]
        keys: Vec<i64>,
        #[command(flatten)]
        time: TimeArgs,
    },
    /// Model window: only these models are available
    Window {
        /// Models as engine/model, e.g. "ollama/qwen3:0.6b,vllm/qwen2.5-0.5b"
        #[arg(long, value_delimiter = ',', required = true)]
        models: Vec<String>,
        #[command(flatten)]
        time: TimeArgs,
    },
    List,
    Remove {
        id: i64,
    },
}

/// Maximum per period (calendar periods in local time); unlimited if omitted
#[derive(Args)]
pub struct LimitArgs {
    #[arg(long)]
    tokens_hour: Option<u64>,
    #[arg(long)]
    tokens_day: Option<u64>,
    #[arg(long)]
    tokens_week: Option<u64>,
    #[arg(long)]
    tokens_month: Option<u64>,
    #[arg(long)]
    tokens_total: Option<u64>,
    #[arg(long)]
    requests_hour: Option<u64>,
    #[arg(long)]
    requests_day: Option<u64>,
    #[arg(long)]
    requests_week: Option<u64>,
    #[arg(long)]
    requests_month: Option<u64>,
    #[arg(long)]
    requests_total: Option<u64>,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum QuotaCommand {
    /// Create a quota and assign it to a group (limits per member) or a person; --from/--until
    /// limit the validity (with a retention period at most twelve months from today, exactly that
    /// long without --until), --weekly/--time the usage times
    Create {
        name: String,
        /// Group whose members use the quota
        #[arg(long, conflicts_with = "user")]
        group: Option<String>,
        /// Person who uses the quota
        #[arg(long)]
        user: Option<String>,
        /// For a group: limits for all members together instead of per member
        #[arg(long, requires = "group")]
        shared: bool,
        #[command(flatten)]
        limits: LimitArgs,
        /// Only these models, as engine/model, e.g. "ollama/qwen3:0.6b,vllm/qwen2.5-0.5b"
        #[arg(long, value_delimiter = ',')]
        models: Option<Vec<String>>,
        #[command(flatten)]
        time: TimeArgs,
    },
    /// Visible quotas: your own, assigned ones, all as administrator
    List,
    /// Usage per period, for managers also per person
    Show { id: i64 },
    /// Remove a quota; no keys may be attached to it anymore
    Remove { id: i64 },
}

#[derive(Subcommand)]
enum UsageCommand {
    /// Delete individual entries older than N days; the quota counters are kept
    Prune {
        #[arg(long)]
        older_than_days: u32,
    },
}

#[derive(Subcommand)]
enum AuditCommand {
    List {
        #[arg(long, default_value = "50")]
        limit: u32,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    // Die Kommandozeile spricht die Sprache des Systems (Deutsch bei deutscher Locale, sonst
    // Englisch): Hilfe, Ausgaben, Meldungen und was sie ins Audit-Log schreibt. Nur der laufende
    // Dienst (serve) nimmt die Sprache aus der Konfiguration.
    let system = i18n::system_language();
    let matches = help::localize(Cli::command(), system == i18n::Lang::DE).get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    if !matches!(cli.command, Command::Serve) {
        i18n::set_install(system);
    }
    // Die Einrichtung braucht keine Konfiguration; sie schreibt sie erst
    if let Command::Init(args) = cli.command {
        return init::run(args).await;
    }
    let config = Config::load(&cli.config)?;
    // Für serve: language, ohne Angabe die Sprache des Systems (schon in Config::load gesetzt);
    // bei allen anderen Befehlen gilt ohnehin die Sprache des Systems
    i18n::set_install(config.install_language());
    i18n::set_university(config.profile == config::Profile::University);
    let db = Arc::new(Db::open(&config.database)?);
    let _ = db.expire_usage.set(config.privacy.expire_usage);
    if config.privacy.expire_usage {
        // Kontingente von vor der Höchstdauer oder vom Einschalten der Löschfrist enden
        // spätestens zwölf Monate nach dem Anlegen
        let capped = db.cap_quota_validity()?;
        if capped > 0 {
            tracing::info!(
                "{}",
                crate::l!(
                    "Löschfrist: {capped} Kontingente enden jetzt {} Monate nach dem Anlegen",
                    "retention period: {capped} quotas now end {} months after their creation",
                    quota::MAX_MONTHS
                )
            );
        }
    }
    // Auch Mails aus der Kommandozeile (etwa beim Aufnehmen in eine Gruppe) entstehen aus den
    // Vorlagen; verschickt werden sie vom laufenden Dienst
    let _ = db.templates.set(mail::Templates::new(
        config.mail.as_ref().map(|m| PathBuf::from(&m.templates)),
        &config.ui.public_url,
    ));
    if let Some(admin) = &config.first_admin {
        db.ensure_admin(admin)?;
    }

    let actor = match &cli.as_user {
        None => Actor::System,
        Some(name) => {
            let user = db
                .user_by_name(name)?
                .with_context(|| crate::l!("kein Benutzer {name}", "no user {name}"))?;
            if user.blocked {
                bail!(crate::l!("{name} ist gesperrt", "{name} is blocked"));
            }
            if !user.active {
                bail!(crate::l!(
                    "das Konto von {name} ist deaktiviert",
                    "the account of {name} is deactivated"
                ));
            }
            Actor::User(user)
        }
    };

    match cli.command {
        Command::Init(_) => unreachable!("vorher behandelt"),
        Command::Serve => serve(config, db).await,
        Command::User(cmd) => cli::user(&db, &actor, cmd, config.auth.min_password_length),
        Command::Group(cmd) => cli::group(&db, &actor, cmd),
        Command::Key(cmd) => cli::key(&db, &actor, cmd),
        Command::Schedule(cmd) => cli::schedule(config, db, &actor, cmd).await,
        Command::Pool(cmd) => cli::pool(&config, &db, &actor, cmd),
        Command::Gdpr(cmd) => cli::gdpr(&db, &actor, cmd),
        Command::Quota(cmd) => cli::quota(config, db, &actor, cmd).await,
        Command::Usage(UsageCommand::Prune { older_than_days }) => {
            actor.require(accounts::Role::Admin)?;
            let deleted = db.prune_usage(actor.name(), older_than_days)?;
            println!(
                "{}",
                crate::l!(
                    "{deleted} Einträge gelöscht; die Zähler der Kontingente und Keys bleiben erhalten",
                    "{deleted} entries deleted; the counters of quotas and keys are kept"
                )
            );
            Ok(())
        }
        Command::Recording(cmd) => cli::recording(&db, &actor, &config.recording, cmd),
        Command::Session(cmd) => cli::session(&db, &actor, cmd),
        Command::Engines => cli::engines(config, db, &actor).await,
        Command::Ldap(cmd) => cli::ldap(&config, &db, &actor, cmd).await,
        Command::Outbox(OutboxCommand::List) => {
            actor.require(accounts::Role::Admin)?;
            for mail in db.outbox()? {
                let when = chrono::DateTime::from_timestamp(mail.ts, 0)
                    .map(|t| {
                        t.with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M:%S")
                            .to_string()
                    })
                    .unwrap_or_default();
                let to = mail
                    .to
                    .clone()
                    .unwrap_or_else(|| crate::l!("(keine Adresse)", "(no address)"));
                println!(
                    "{}",
                    crate::l!("{when}  an {to}: {}", "{when}  to {to}: {}", mail.subject)
                );
                if let Some(error) = &mail.error {
                    println!(
                        "  {}",
                        crate::l!(
                            "{} Versuche, zuletzt: {error}",
                            "{} attempts, last: {error}",
                            mail.attempts
                        )
                    );
                }
                if mail.body.is_empty() {
                    println!(
                        "  {}\n",
                        crate::l!(
                            "(enthält einen Anmeldelink, nicht angezeigt)",
                            "(contains a sign-in link, not shown)"
                        )
                    );
                } else {
                    println!("{}\n", mail.body);
                }
            }
            Ok(())
        }
        Command::Mail(cmd) => {
            actor.require(accounts::Role::Admin)?;
            let cfg = config.mail.as_ref().with_context(|| {
                crate::l!(
                    "kein Mailversand eingerichtet ([mail] in der Konfiguration)",
                    "no mail sending set up ([mail] in the configuration)"
                )
            })?;
            match cmd {
                MailCommand::Test { to } => {
                    let sender = mail::Sender::new(cfg)?;
                    sender
                        .send(
                            &to,
                            &crate::l!(
                                "Testmail vom Omega AI Proxy",
                                "Test mail from the Omega AI Proxy"
                            ),
                            &crate::l!(
                                "Diese Mail hat der Omega AI Proxy über {}:{} verschickt (Verschlüsselung: {}).\n",
                                "The Omega AI Proxy sent this mail through {}:{} (encryption: {}).\n",
                                cfg.smtp_server,
                                cfg.port(),
                                cfg.encryption().as_str()
                            ),
                        )
                        .await?;
                    println!("{}", crate::l!("an {to} verschickt", "sent to {to}"));
                }
                MailCommand::Templates => {
                    for path in db.templates().install()? {
                        println!(
                            "{}",
                            crate::l!("angelegt: {}", "created: {}", path.display())
                        );
                    }
                    println!(
                        "{}",
                        crate::l!("Vorlagen in {}", "templates in {}", cfg.templates)
                    );
                }
            }
            Ok(())
        }
        Command::Audit(AuditCommand::List { limit }) => {
            actor.require(accounts::Role::Admin)?;
            for (ts, who, action, detail) in db.audit_log(limit)? {
                let when = chrono::DateTime::from_timestamp(ts, 0)
                    .map(|t| {
                        t.with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M:%S")
                            .to_string()
                    })
                    .unwrap_or_default();
                println!("{when}  {who:<12} {action:<18} {detail}");
            }
            Ok(())
        }
    }
}

/// Hält eine Hintergrundaufgabe am Leben: endet sie mit einem Panic, startet sie nach einer
/// Minute neu, statt still wegzufallen (Aufzeichnungen endeten sonst nie, Mails blieben liegen)
pub fn spawn_supervised<F, Fut>(name: &'static str, task: F)
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        loop {
            match tokio::spawn(task()).await {
                Err(e) if e.is_panic() => {
                    tracing::error!(
                        "{}",
                        crate::l!(
                            "{name}: abgebrochen ({e}), Neustart in 60 s",
                            "{name}: aborted ({e}), restarting in 60 s"
                        )
                    );
                }
                _ => return,
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

async fn serve(config: Config, db: Arc<Db>) -> Result<()> {
    let sched = Scheduler::new(config.nodes, config.scheduler, db.clone())?;
    sched.spawn_reconciler();
    sched.spawn_schedule_watcher();
    modalities::spawn_detector(sched.clone(), db.clone());
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        // Nur die konfigurierten Rechner, nie ein Proxy aus HTTP_PROXY und Co.: sonst liefen Prompts
        // über fremde Systeme
        .no_proxy()
        // Engines leiten nicht weiter. Mit Weiterleitungen könnte ein 307 mit POST-Body von einem
        // Pfad, den die Blockliste durchlässt, auf einen gesperrten Verwaltungsendpunkt zeigen.
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let recorder = Arc::new(Recorder {
        vault: Vault::open(&db, &config.recording.key_file)?,
        cfg: config.recording,
    });
    // Aufzeichnungen nach ihrer Höchstdauer beenden, abgelaufene Bereitstellungen löschen
    let (sweep_db, sweep_recorder) = (db.clone(), recorder.clone());
    spawn_supervised("Aufzeichnungen aufräumen", move || {
        let (sweep_db, sweep_recorder) = (sweep_db.clone(), sweep_recorder.clone());
        async move {
            let mut interval = tokio::time::interval(Duration::from_secs(5));
            loop {
                interval.tick().await;
                if let Err(e) = sweep_db.sweep_recordings(&sweep_recorder.cfg) {
                    tracing::warn!(
                        "{}",
                        crate::l!(
                            "Aufzeichnungen aufräumen: {e:#}",
                            "cleaning up recordings: {e:#}"
                        )
                    );
                }
            }
        }
    });
    // Proben der Auslastung für das öffentliche Dashboard
    let (sample_db, sample_sched, dashboard) =
        (db.clone(), sched.clone(), config.dashboard.clone());
    spawn_supervised("Auslastung", move || {
        let (sample_db, sample_sched, dashboard) =
            (sample_db.clone(), sample_sched.clone(), dashboard.clone());
        async move {
            let mut interval =
                tokio::time::interval(Duration::from_secs(dashboard.sample_secs.max(1)));
            loop {
                interval.tick().await;
                let samples = sample_sched.samples(db::now());
                if let Err(e) = sample_db
                    .record_samples(&samples, dashboard.sample_secs.max(1))
                    .and_then(|_| sample_db.prune_samples(dashboard.retention_days))
                {
                    tracing::warn!(
                        "{}",
                        crate::l!(
                            "Auslastung nicht gespeichert: {e:#}",
                            "utilisation not stored: {e:#}"
                        )
                    );
                }
            }
        }
    });
    // Nutzung zusammenfassen: beim Start und jede Nacht kurz nach Mitternacht die Anfragen der
    // vergangenen Tage je Tag, abgelaufene Wochen je Woche (siehe rollup) und abgelaufene Monate
    // für die Seite Nutzung. Spätestens stündlich wird geprüft, falls die Uhr springt; dabei
    // werden auch die Nutzungsdaten gelöscht, deren Löschfrist abgelaufen ist (wenn
    // privacy.expire_usage eingeschaltet ist).
    if db.expire_usage_enabled() {
        tracing::info!(
            "{}",
            crate::l!(
                "Löschfrist: Nutzungsdaten werden nach {} Monaten gelöscht",
                "retention period: usage data is deleted after {} months",
                db::USAGE_RETENTION_MONTHS
            )
        );
    } else {
        tracing::info!(
            "{}",
            crate::l!(
                "Löschfrist aus: Nutzungsdaten werden nicht automatisch gelöscht",
                "retention period off: usage data is not deleted automatically"
            )
        );
    }
    let rollup_db = db.clone();
    spawn_supervised("Zusammenfassung der Nutzung", move || {
        let rollup_db = rollup_db.clone();
        async move {
            loop {
                let db = rollup_db.clone();
                match tokio::task::spawn_blocking(move || {
                    let t = chrono::Local::now();
                    let rolled = (db.roll_up_usage(t)?, db.aggregate_finished_months(t)?);
                    let expired = if db.expire_usage_enabled() {
                        db.expire_usage(t)?
                    } else {
                        0
                    };
                    Ok::<_, anyhow::Error>((rolled.0, rolled.1, expired))
                })
                .await
                {
                    Ok(Ok(((days, weeks), months, expired))) => {
                        if days + weeks > 0 {
                            tracing::info!(
                                "{}",
                                crate::l!(
                                    "Nutzung zusammengefasst: {days} Tage, {weeks} Wochen",
                                    "usage summarised: {days} days, {weeks} weeks"
                                )
                            );
                        }
                        for month in months {
                            tracing::info!(
                                "{}",
                                crate::l!(
                                    "Nutzung des Monats {month} zusammengefasst",
                                    "usage of the month {month} summarised"
                                )
                            );
                        }
                        if expired > 0 {
                            tracing::info!(
                                "{}",
                                crate::l!(
                                    "Löschfrist: {expired} Einträge der Nutzung älter als {} Monate gelöscht",
                                    "retention period: {expired} usage entries older than {} months deleted",
                                    db::USAGE_RETENTION_MONTHS
                                )
                            );
                        }
                    }
                    Ok(Err(e)) => tracing::warn!(
                        "{}",
                        crate::l!("Zusammenfassung der Nutzung: {e:#}", "usage summary: {e:#}")
                    ),
                    Err(e) => tracing::warn!(
                        "{}",
                        crate::l!("Zusammenfassung der Nutzung: {e}", "usage summary: {e}")
                    ),
                }
                let t = chrono::Local::now();
                let next = crate::dashboard::midnight(t.date_naive() + chrono::Days::new(1));
                let secs = (next - t.timestamp()).clamp(0, 3600) as u64 + 5;
                tokio::time::sleep(Duration::from_secs(secs)).await;
            }
        }
    });
    if config.ui.password_login {
        tracing::warn!(
            "{}",
            crate::l!(
                "ui.password_login ist veraltet; stattdessen \"password\" in auth.methods aufnehmen",
                "ui.password_login is deprecated; add \"password\" to auth.methods instead"
            )
        );
    }
    tracing::info!(
        "{}",
        crate::l!(
            "Anmeldung: {:?}, Registrierung: {:?}{}",
            "sign-in: {:?}, registration: {:?}{}",
            config.auth.methods,
            config.auth.registration,
            if config.auth.verify_email {
                crate::l!(" mit Bestätigung per Mail", " with confirmation by mail")
            } else {
                String::new()
            }
        )
    );
    let ui = Arc::new(config.ui.clone());
    let login = Arc::new(config.auth.clone());
    let directory = config
        .ldap
        .clone()
        .map(|cfg| Arc::new(ldap::Directory::new(cfg)));
    // Einmal täglich gleicht der Proxy die Konten mit dem Verzeichnis ab: wer
    // dort fehlt, wird deaktiviert und verliert damit Anmeldung, Sitzungen und Keys
    if let Some(dir) = directory.clone() {
        let reconcile_db = db.clone();
        spawn_supervised("LDAP-Abgleich", move || {
            let (dir, reconcile_db) = (dir.clone(), reconcile_db.clone());
            async move {
                // die erste Runde kurz nach dem Start, danach täglich
                tokio::time::sleep(Duration::from_secs(60)).await;
                loop {
                    match dir.reconcile(&reconcile_db).await {
                        Ok(r) if r == Default::default() => tracing::debug!(
                            "{}",
                            crate::l!(
                                "LDAP-Abgleich: alle Konten im Verzeichnis",
                                "LDAP comparison: all accounts in the directory"
                            )
                        ),
                        Ok(r) => tracing::info!(
                            "{}",
                            crate::l!(
                                "LDAP-Abgleich: {} Konten deaktiviert, {} wieder aktiviert",
                                "LDAP comparison: {} accounts deactivated, {} reactivated",
                                r.deactivated,
                                r.reactivated
                            )
                        ),
                        Err(e) => tracing::warn!(
                            "{}",
                            crate::l!("LDAP-Abgleich: {e:#}", "LDAP comparison: {e:#}")
                        ),
                    }
                    tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
                }
            }
        });
    }
    let auth = Arc::new(auth::Auth::new(
        &config.ui,
        config.auth.allows(config::Method::Passkey),
    )?);
    // Mails: fehlende Vorlagen anlegen, damit der Betreiber sie bearbeiten kann, und den
    // Postausgang abarbeiten. Ohne [mail] bleiben die Mails im Postausgang liegen.
    if let Some(cfg) = &config.mail {
        for path in db.templates().install()? {
            tracing::info!(
                "{}",
                crate::l!(
                    "Vorlage angelegt: {}",
                    "template created: {}",
                    path.display()
                )
            );
        }
        mail::spawn(db.clone(), mail::Sender::new(cfg)?);
    } else {
        tracing::info!(
            "{}",
            crate::l!(
                "kein Mailversand eingerichtet ([mail]); Mails bleiben im Postausgang",
                "no mail sending set up ([mail]); mails stay in the outbox"
            )
        );
    }
    let metrics_token = config.metrics.as_ref().map(|m| Arc::from(m.token()));
    let app = routes::router(AppState {
        db,
        ui,
        login,
        metrics_token,
        directory,
        auth,
        recorder,
        sched,
        http,
    });

    let listener = tokio::net::TcpListener::bind(&config.listen).await?;
    tracing::info!(
        "{}",
        crate::l!(
            "Omega AI Proxy lauscht auf {}",
            "Omega AI Proxy listening on {}",
            config.listen
        )
    );
    // ConnectInfo braucht die Anmeldung, um Fehlversuche je Clientadresse zu zählen
    let stopping = Arc::new(tokio::sync::Notify::new());
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown({
        let stopping = stopping.clone();
        async move { stopping.notified().await }
    });
    // Beim Stoppen (z. B. Update des Pakets) keine neuen Verbindungen, laufende Anfragen und
    // Streams dürfen fertig werden. Hängt eine zu lange, endet der Proxy nach der Frist trotzdem;
    // ihre Token werden beim Abbruch gebucht.
    tokio::select! {
        r = server => r?,
        _ = async {
            shutdown_signal().await;
            tracing::info!(
                "{}", crate::l!("beende: keine neuen Verbindungen, warte höchstens {} s auf laufende Anfragen", "shutting down: no new connections, waiting at most {} s for running requests",
                SHUTDOWN_GRACE.as_secs()
            ));
            stopping.notify_one();
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => tracing::warn!("{}", crate::l!("Frist abgelaufen, breche laufende Anfragen ab", "time is up, aborting running requests")),
    }
    Ok(())
}

/// Unter dem TimeoutStopSec von systemd (90 s), damit der Proxy selbst abbricht und bucht,
/// bevor systemd ihn hart beendet
const SHUTDOWN_GRACE: Duration = Duration::from_secs(60);

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("SIGTERM abfangen");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[tokio::test(start_paused = true)]
    async fn supervised_task_restarts_after_panic() {
        let runs = Arc::new(AtomicU32::new(0));
        let counter = runs.clone();
        spawn_supervised("Test", move || {
            let counter = counter.clone();
            async move {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    panic!("absichtlich");
                }
            }
        });
        tokio::time::sleep(Duration::from_secs(61)).await;
        assert_eq!(
            runs.load(Ordering::SeqCst),
            2,
            "nach dem Panic neu gestartet"
        );
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(
            runs.load(Ordering::SeqCst),
            2,
            "regulär beendet bleibt beendet"
        );
    }
}
