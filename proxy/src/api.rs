//! Verwaltungs-API unter /omega/api: dieselben Abläufe wie die Kommandozeile, als JSON. Angemeldet
//! wird mit einem Sitzungstoken (`Authorization: Bearer omega-session-…`), nicht mit einem
//! API-Key; nur das öffentliche Dashboard ist ohne Anmeldung erreichbar.

use std::{
    collections::VecDeque,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use anyhow::anyhow;
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    accounts::{Actor, Role, User},
    config::{Method, Registration},
    dashboard,
    db::Db,
    i18n::Lang,
    mail::Template,
    months,
    routes::AppState,
    service::{
        Fault, KeyInput, QuotaInput, ScheduleInput, Service, UserInput, UserPatch, invalid,
        not_found,
    },
};

type ApiResult = Result<Response, ApiError>;

/// Fehler der Dienstschicht als JSON mit passendem Statuscode
pub struct ApiError(anyhow::Error);

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // Was Nutzer lesen sollen, ist eine Fault; alles andere (Datenbank, Verzeichnis, Dateien)
        // kann Adressen und Interna enthalten und gehört nur ins Journal
        let status = match self.0.downcast_ref::<Fault>() {
            Some(Fault::Forbidden(_)) => StatusCode::FORBIDDEN,
            Some(Fault::NotFound(_)) => StatusCode::NOT_FOUND,
            Some(Fault::Invalid(_)) => StatusCode::BAD_REQUEST,
            None => StatusCode::INTERNAL_SERVER_ERROR,
        };
        if status == StatusCode::INTERNAL_SERVER_ERROR {
            tracing::error!(
                "{}",
                crate::l!("Verwaltungs-API: {:#}", "management API: {:#}", self.0)
            );
            return (status, Json(json!({ "error": crate::tr!("err.internal") }))).into_response();
        }
        (status, Json(json!({ "error": format!("{:#}", self.0) }))).into_response()
    }
}

fn ok(v: impl serde::Serialize) -> ApiResult {
    Ok(Json(v).into_response())
}

fn done() -> ApiResult {
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub fn router(state: AppState) -> Router<AppState> {
    let private = Router::new()
        .route("/me", get(me))
        .route("/me/gdpr/report", get(gdpr_self_report))
        .route("/me/auth", get(my_auth))
        .route("/me/password", post(change_password))
        .route("/me/theme", put(set_theme))
        .route("/me/language", put(set_language))
        .route("/me/totp", post(totp_begin).delete(totp_remove))
        .route("/me/totp/confirm", post(totp_confirm))
        .route("/me/passkeys/start", post(passkey_begin))
        .route("/me/passkeys/finish", post(passkey_finish))
        .route("/me/passkeys/{id}", delete(passkey_remove))
        .route("/me/recovery-codes", post(recovery_generate))
        .route("/me/enroll/finish", post(enroll_finish))
        .route("/me/confirm/passkey", post(confirm_passkey_begin))
        .route("/users/{username}/auth", delete(reset_auth))
        .route("/logout", post(logout))
        .route("/users", get(list_users).post(add_user))
        .route("/users/{username}", axum::routing::patch(update_user))
        .route("/users/{username}/password", post(set_password))
        .route("/directory", get(search_directory))
        .route("/groups", get(list_groups).post(create_group))
        .route("/groups/{name}", get(show_group).delete(delete_group))
        .route("/groups/{name}/members", post(add_members))
        .route("/groups/{name}/members/{username}", delete(remove_member))
        .route("/keys", get(list_keys).post(create_key))
        .route("/keys/{id}", delete(revoke_key))
        .route("/keys/{id}/quota", put(set_key_quota))
        .route("/models", get(models))
        .route("/uncensored", get(uncensored_overview))
        .route("/uncensored/models", put(mark_uncensored))
        .route(
            "/uncensored/lecturers/{username}",
            put(set_uncensored_permission),
        )
        .route("/quotas", get(list_quotas).post(create_quota))
        .route("/quotas/{id}", get(show_quota).delete(remove_quota))
        .route("/schedule", get(list_schedule).post(add_schedule))
        .route(
            "/schedule/{id}",
            put(update_schedule).delete(remove_schedule),
        )
        .route("/recordings", get(list_recordings).post(start_recording))
        .route("/recordings/stop", post(stop_recording))
        .route("/recordings/{id}/download", get(download_recording))
        .route("/sessions", get(list_sessions))
        .route("/sessions/{id}", delete(revoke_session))
        .route("/audit", get(audit))
        .route("/usage/prune", post(prune_usage))
        .route("/usage/daily", get(daily_usage))
        .route("/usage/top", get(top_users))
        .route("/usage/wait", get(queue_wait))
        .route("/usage/hourly", get(hourly_detail))
        .route("/usage/models", get(model_shares))
        .route("/usage/months", get(usage_months))
        .route("/usage/months/{month}", get(usage_month))
        .route("/status", get(status))
        .route("/nodes/{name}/pool", post(set_pool))
        .route("/gdpr/{username}", get(gdpr_preview))
        .route("/gdpr/{username}/report", get(gdpr_report))
        .route("/gdpr/{username}/delete", post(gdpr_delete))
        .route("/outbox", get(outbox))
        .layer(middleware::from_fn_with_state(state, session_auth))
        // Die größten Eingaben sind Mitgliederlisten und Passkey-Antworten
        .layer(DefaultBodyLimit::max(1024 * 1024));
    // Ohne Anmeldung erreichbar: nur kleine Eingaben, damit niemand den Speicher mit großen
    // Bodies füllt, die der Json-Extraktor vor dem Parsen vollständig liest
    Router::new()
        .route("/public/dashboard", get(public_dashboard))
        .route("/public/schedule", get(public_schedule))
        .route("/public/usage", get(public_usage))
        .route("/login", get(login_methods).post(login))
        .route("/login/totp", post(login_totp))
        .route("/login/recovery", post(login_recovery))
        .route("/login/magic", post(login_magic_request))
        .route("/login/magic/finish", post(login_magic_finish))
        .route("/login/register", post(register))
        .route("/login/confirm", post(register_confirm))
        .route("/login/passkey/start", post(login_passkey_start))
        .route("/login/passkey/finish", post(login_passkey_finish))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .merge(private)
        .fallback(|| async {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": crate::tr!("err.unknown_endpoint") })),
            )
        })
        .layer(middleware::from_fn(request_language))
}

/// Sprache der Anfrage aus `Accept-Language`; die Oberfläche schickt die des Kontos mit, sonst
/// gilt die der Installation. Fehlermeldungen und Beschreibungen entstehen in dieser Sprache.
async fn request_language(req: Request, next: Next) -> Response {
    let lang = req
        .headers()
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .and_then(Lang::from_accept_language)
        .unwrap_or_else(Lang::install);
    crate::i18n::scope(lang, next.run(req)).await
}

/// Die eingebauten Sprachen für die Auswahl in der Oberfläche
fn languages() -> Value {
    Lang::all()
        .map(|l| json!({ "code": l.code(), "name": l.name() }))
        .collect()
}

const COOKIE: &str = "omega_session";

/// Token aus dem Cookie der Oberfläche
fn cookie_token(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, value)| value.to_string())
}

/// Die aktuelle Sitzung, über die Kopfzeile Authorization (Skripte) oder das Cookie (Browser)
#[derive(Clone)]
struct SessionToken(String);

async fn session_auth(State(st): State<AppState>, mut req: Request, next: Next) -> Response {
    let unauthorized =
        |m: &str| (StatusCode::UNAUTHORIZED, Json(json!({ "error": m }))).into_response();
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|v| v.trim().to_string());
    let token = match bearer {
        Some(t) => t,
        None => {
            let Some(t) = cookie_token(req.headers()) else {
                return unauthorized(&crate::tr!("err.no_auth"));
            };
            // Gegen Cross-Site Request Forgery: Ein Cookie allein genügt für Änderungen nicht,
            // die Oberfläche schickt zusätzlich diese Kopfzeile, die fremde Seiten nicht setzen können.
            let safe = matches!(
                *req.method(),
                axum::http::Method::GET | axum::http::Method::HEAD
            );
            if !safe && req.headers().get("x-omega-csrf").is_none() {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": crate::tr!("err.csrf") })),
                )
                    .into_response();
            }
            t
        }
    };
    match st.db.session_user(&token) {
        Ok(Some(user)) => {
            // Bei der Registrierung geht nur das Einrichten der Anmeldung
            match st.db.session_enrolling(&token) {
                Ok(true)
                    if !ENROLLMENT_PATHS
                        .contains(&req.uri().path().trim_start_matches("/omega/api")) =>
                {
                    let error = crate::tr!("err.enroll_first");
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({ "error": error, "enroll": true })),
                    )
                        .into_response();
                }
                Ok(_) => {}
                Err(e) => return ApiError(e).into_response(),
            }
            req.extensions_mut().insert(Actor::User(user));
            req.extensions_mut().insert(SessionToken(token));
            next.run(req).await
        }
        Ok(None) => unauthorized(&crate::tr!("err.session_invalid")),
        Err(e) => ApiError(e).into_response(),
    }
}

/// Was eine Sitzung bei der Registrierung darf
const ENROLLMENT_PATHS: &[&str] = &[
    "/me",
    "/me/auth",
    "/me/totp",
    "/me/totp/confirm",
    "/me/passkeys/start",
    "/me/passkeys/finish",
    "/me/recovery-codes",
    "/me/enroll/finish",
    "/logout",
];

#[derive(Deserialize)]
struct LoginInput {
    username: String,
    password: String,
}

fn session_cookie(st: &AppState, value: &str, max_age: i64) -> String {
    // Hinter https immer Secure, auch wenn secure_cookie vergessen wurde
    let secure = if st.ui.secure_cookie || st.ui.public_url.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    format!("{COOKIE}={value}; Path=/omega; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}")
}

/// Welche Anmeldung der Proxy anbietet, für die Anmeldeseite
async fn login_methods(State(st): State<AppState>) -> ApiResult {
    let local = st.login.registration == Registration::Local;
    ok(json!({
        "methods": st.login.methods,
        "registration": st.login.registration,
        "verify_email": st.login.verify_email,
        "min_password_length": st.login.min_password_length,
        "totp_password": st.login.totp_password,
        // Bis first_admin registriert ist, darf sich niemand sonst registrieren
        "setup": local && st.db.first_admin_unregistered()?.is_some(),
        "subtitle": st.ui.subtitle(),
        "languages": languages(),
        "language": Lang::install(),
    }))
}

/// Verfahren, das laut [auth] nicht angeboten wird
fn not_offered(method: &str) -> ApiError {
    crate::service::forbidden(crate::tr!("err.not_offered", method = method)).into()
}

/// Passkey oder Authenticator-App eingerichtet, soweit [auth] sie erlaubt
fn enrolled(st: &AppState, methods: &crate::auth::Methods) -> bool {
    (st.login.allows(Method::Passkey) && !methods.passkeys.is_empty())
        || (st.login.allows(Method::Totp) && methods.totp)
}

/// Prüft ein neues Passwort gegen die Regeln aus [auth]
fn check_new_password(st: &AppState, password: &str) -> Result<(), ApiError> {
    let min = st.login.min_password_length;
    if password.chars().count() < min {
        return Err(invalid(crate::tr!("err.password_min", min = min)).into());
    }
    if password.len() > crate::service::MAX_PASSWORD_BYTES {
        return Err(invalid(crate::tr!("err.password_too_long")).into());
    }
    Ok(())
}

/// Sitzung für die Oberfläche anlegen und als Cookie setzen
/// Bei `enrolling` darf die Sitzung nur die Anmeldung einrichten (Registrierung).
fn start_session(st: &AppState, user: &User, method: &str, enrolling: bool, ip: &str) -> ApiResult {
    st.auth.throttle.succeeded_user(&user.username);
    st.auth.throttle.succeeded_ip(ip);
    let days = st.ui.session_days.clamp(1, 365);
    let note = if enrolling {
        crate::tr!("sessions.note_enroll")
    } else {
        crate::tr!("sessions.note_browser")
    };
    let (id, token) = st.db.create_session(user, days, &note)?;
    let max_age = if enrolling {
        st.db.start_enrollment(id)?;
        crate::accounts::ENROLLMENT_SECS
    } else {
        i64::from(days) * 86_400
    };
    st.db.audit(
        &user.username,
        "login",
        &crate::l!("Anmeldung mit {method}", "sign-in with {method}"),
    )?;
    // Ohne etwas einzurichten ist die Registrierung mit der ersten Sitzung abgeschlossen
    if !enrolling && st.db.mark_registered(user)? {
        let lang = st.db.language(user.id)?;
        let methods = st.auth.methods(&st.db, user)?;
        let list = lang.with(|| methods_list(st, user, &methods))?;
        lang.with(|| {
            st.db.notify(
                user.email.as_deref(),
                lang,
                Template::Registered,
                &[("username", &user.username), ("methods", &list)],
                None,
            )
        })?;
    }
    let cookie = session_cookie(st, &token, max_age);
    Ok((
        [(header::SET_COOKIE, cookie)],
        Json(json!({ "user": user, "enroll": enrolling })),
    )
        .into_response())
}

/// Ohne Passkey bzw. App oder ohne übrige Wiederherstellungscodes geht es erst nach dem
/// Einrichten weiter. Ist die Anmeldung mit Passwort erlaubt, sind beide freiwillig; erlaubt
/// [auth] keines von beiden, gibt es nichts einzurichten.
fn needs_enrollment(st: &AppState, user: &User) -> Result<bool, ApiError> {
    if st.login.allows(Method::Password) || !st.login.second_factor() {
        return Ok(false);
    }
    let methods = st.auth.methods(&st.db, user)?;
    Ok(!enrolled(st, &methods) || methods.recovery_codes == 0)
}

/// Gescheiterte Anmeldung: vermerken und je Konto und Clientadresse zählen; die Sperre wächst
/// mit jedem weiteren Versuch. Das Konto zählt nur bei Geheimnissen, die sich raten lassen
/// (Passwort, Code); sonst sperrte jeder Fremde ein Konto mit ein paar Anfragen ganz aus.
fn login_failed(
    st: &AppState,
    username: Option<&str>,
    ip: &str,
    method: &str,
    message: &str,
) -> ApiResult {
    if let Some(username) = username {
        st.auth.throttle.failed_user(username);
    }
    st.auth.throttle.failed_ip(ip);
    st.db.audit(
        username.unwrap_or(""),
        "login.failed",
        &crate::l!(
            "Anmeldung mit {method} gescheitert",
            "sign-in with {method} failed"
        ),
    )?;
    Ok((StatusCode::UNAUTHORIZED, Json(json!({ "error": message }))).into_response())
}

/// Nach zu vielen Fehlversuchen ist für dieses Konto oder diese Clientadresse eine Pause,
/// die mit jedem weiteren Versuch länger wird. Ohne Benutzernamen zählt nur die Adresse.
fn throttled(st: &AppState, username: Option<&str>, ip: &str) -> Option<Response> {
    let wait = username
        .and_then(|u| st.auth.throttle.blocked_user(u))
        .into_iter()
        .chain(st.auth.throttle.blocked_ip(ip))
        .max();
    too_many(wait)
}

/// 429 mit Wartezeit, falls gesperrt
fn too_many(wait: Option<Duration>) -> Option<Response> {
    wait.map(|d| {
        let message = crate::tr!("err.too_many", wait = in_future(d));
        (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, HeaderValue::from(d.as_secs().max(1)))],
            Json(json!({ "error": message })),
        )
            .into_response()
    })
}

/// Eine Zeitspanne für „bitte in … noch einmal versuchen“: „5 Minuten“, „2 Stunden“, „1 Tag“
fn in_future(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        return crate::tr!("wait.under_minute");
    }
    let (n, unit) = match secs.div_ceil(60) {
        mins if mins < 60 => (mins, "minutes"),
        _ if secs.div_ceil(3600) < 24 => (secs.div_ceil(3600), "hours"),
        _ => (secs.div_ceil(86_400), "days"),
    };
    let form = if n == 1 { "one" } else { "other" };
    crate::i18n::tr(&format!("wait.{unit}.{form}"), &[("n", &n)])
}

use crate::accounts::MAX_USERNAME;

/// Benutzername einer Anmeldung, so wie er gezählt und gesucht wird. Ein leerer Name zählte
/// sonst unter einem Schlüssel, den die Anmeldungen ohne Namen (Link, Passkey) mitprüfen.
fn login_name(raw: &str) -> Result<String, ApiError> {
    let username = raw.trim().to_lowercase();
    if username.is_empty() {
        return Err(crate::service::invalid(crate::tr!("err.username_missing")).into());
    }
    if username.len() > MAX_USERNAME {
        return Err(crate::service::invalid(crate::tr!("err.username_long")).into());
    }
    Ok(username)
}

/// Adresse des Clients. Der Proxy hängt hinter einem Reverse-Proxy auf demselben Rechner (oder,
/// im Container, einem aus `ui.trusted_proxies`); nur dessen Kopfzeilen sind vertrauenswürdig,
/// denn bei einer direkten Verbindung könnte der Client `X-Forwarded-For` frei erfinden. Der
/// Eintrag ganz rechts kommt vom Reverse-Proxy, alles links davon hat der Client selbst gesetzt.
fn client_ip(ui: &crate::config::UiConfig, headers: &HeaderMap, peer: SocketAddr) -> String {
    if ui.trusts(peer.ip()) {
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
            && let Some(last) = xff.rsplit(',').map(str::trim).find(|s| !s.is_empty())
        {
            return last.to_string();
        }
        if let Some(ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return ip.to_string();
        }
    }
    peer.ip().to_string()
}

/// Anmeldung mit Passwort. Konten mit eigenem Passwort in der Datenbank prüft der Proxy selbst,
/// alle anderen das Verzeichnis (LDAP); unbekannte Namen registriert das Verzeichnis nur mit
/// auth.registration = "ldap". Steht "password" in auth.methods, ergibt das Passwort allein eine
/// Sitzung. Sonst dient es nur dazu, Passkey oder Authenticator-App einzurichten: Wer schon eines
/// davon hat, kommt damit nicht hinein, und sein Passwort geht gar nicht erst ans Verzeichnis.
async fn login(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<LoginInput>,
) -> ApiResult {
    let username = login_name(&input.username)?;
    let ip = client_ip(&st.ui, &headers, peer);
    if let Some(r) = throttled(&st, Some(&username), &ip) {
        return Ok(r);
    }
    let existing = st.db.user_by_name(&username)?;
    let enrolled_already = match &existing {
        Some(u) => enrolled(&st, &st.auth.methods(&st.db, u)?),
        None => false,
    };
    let usable =
        st.login.allows(Method::Password) || (st.login.second_factor() && !enrolled_already);
    let own_password = match &existing {
        Some(u) => st.db.has_password(u)?,
        None => false,
    };
    let directory = st
        .directory
        .as_ref()
        .filter(|_| existing.is_some() || st.login.registration == Registration::Ldap);
    let mut user = None;
    let mut via_directory = false;
    if usable && own_password {
        user = st.db.check_password(&username, &input.password)?;
    } else if let Some(dir) = directory.filter(|_| usable) {
        match dir.authenticate(&username, &input.password).await {
            Ok(Some(person)) => {
                // Das Verzeichnis kann unter einer anderen Schreibweise (RFC 4518, ohne Akzente)
                // oder über ein anderes Attribut (Mail im user_filter) ein Konto finden, das unter
                // dem eingetippten Namen nicht zu sehen war. Für die Regel „wer eingerichtet ist,
                // kommt mit dem Passwort nicht hinein“ zählt das Konto, das die Sitzung bekäme.
                let found = st.db.user_by_name(&person.username)?;
                let refused = match &found {
                    Some(u) => {
                        !st.login.allows(Method::Password)
                            && enrolled(&st, &st.auth.methods(&st.db, u)?)
                    }
                    None => false,
                };
                if !refused {
                    user = st
                        .db
                        .directory_login(&person.username, person.email.as_deref())?;
                    via_directory = true;
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::error!("LDAP: {e:#}");
                let message = crate::tr!("err.directory_down");
                return Ok((
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": message })),
                )
                    .into_response());
            }
        }
    } else {
        // Gleich lange rechnen, ob es das Konto gibt oder nicht
        let _ = crate::accounts::hash_password(&input.password);
    }
    match user {
        Some(user) => {
            let enrolling = needs_enrollment(&st, &user)?;
            start_session(
                &st,
                &user,
                if via_directory { "LDAP" } else { "Passwort" },
                enrolling,
                &ip,
            )
        }
        // Wer schon eingerichtet ist, bekommt dieselbe Antwort wie bei einem falschen Passwort:
        // sonst ließe sich von außen prüfen, welche Konten eingerichtet sind
        None if !st.login.allows(Method::Password) => login_failed(
            &st,
            Some(&username),
            &ip,
            "Passwort",
            &crate::tr!("err.password_first_only"),
        ),
        None => login_failed(
            &st,
            Some(&username),
            &ip,
            "Passwort",
            &crate::tr!("err.password_wrong"),
        ),
    }
}

#[derive(Deserialize)]
struct RegisterInput {
    username: String,
    email: String,
    password: String,
}

/// Lokale Registrierung (auth.registration = "local"). Mit auth.verify_email entsteht das Konto
/// erst mit dem Link aus der Mail; sonst gleich, mit einer Sitzung wie nach der Anmeldung.
async fn register(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<RegisterInput>,
) -> ApiResult {
    if st.login.registration != Registration::Local {
        return Err(crate::service::forbidden(crate::tr!("err.registration_off")).into());
    }
    let username = login_name(&input.username)?;
    let email = input.email.trim().to_string();
    let ip = client_ip(&st.ui, &headers, peer);
    // Jede Registrierung kann eine Mail auslösen: gedrosselt wie die Anmeldelinks
    if let Some(r) =
        throttled(&st, None, &ip).or_else(|| too_many(st.auth.throttle.blocked_magic(&ip)))
    {
        return Ok(r);
    }
    check_new_password(&st, &input.password)?;
    st.db.check_registration(&username, &email)?;
    st.auth.throttle.magic_requested(&ip);
    let hash = crate::accounts::hash_password(&input.password)?;
    if st.login.verify_email {
        let token = st.db.pending_registration(&username, &email, &hash)?;
        // Wie beim Anmeldelink hinter #, damit es in keinem Log landet
        let link = format!("{}#/confirm/{token}", st.db.templates().url());
        let hours = (crate::accounts::REGISTRATION_SECS / 3600).to_string();
        st.db.notify(
            Some(&email),
            Lang::current(),
            Template::ConfirmEmail,
            &[("username", &username), ("link", &link), ("hours", &hours)],
            Some(crate::db::now() + crate::accounts::REGISTRATION_SECS),
        )?;
        st.db.audit(
            &username,
            "user.register.pending",
            &crate::l!(
                "Registrierung, wartet auf die Bestätigung per Mail",
                "registration, waiting for confirmation by mail"
            ),
        )?;
        return ok(json!({ "confirm": true }));
    }
    let user = st.db.register_local(&username, &email, &hash)?;
    let enrolling = needs_enrollment(&st, &user)?;
    start_session(&st, &user, "Registrierung", enrolling, &ip)
}

#[derive(Deserialize)]
struct RegisterConfirm {
    token: String,
    /// Das Passwort aus der Registrierung, siehe [`crate::db::Db::take_registration`]
    password: String,
}

/// Registrierung mit dem Link aus der Mail und dem Passwort bestätigen; danach ist man angemeldet
async fn register_confirm(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<RegisterConfirm>,
) -> ApiResult {
    let ip = client_ip(&st.ui, &headers, peer);
    if let Some(r) = throttled(&st, None, &ip) {
        return Ok(r);
    }
    if st.login.registration != Registration::Local {
        return Err(crate::service::forbidden(crate::tr!("err.registration_off")).into());
    }
    let Some((username, email, hash)) = st.db.take_registration(&input.token, &input.password)?
    else {
        st.auth.throttle.failed_ip(&ip);
        let message = crate::tr!("err.confirm_link_invalid");
        return Ok((StatusCode::UNAUTHORIZED, Json(json!({ "error": message }))).into_response());
    };
    // Inzwischen kann sich jemand anderes mit demselben Namen oder derselben Adresse
    // registriert haben; dann gilt diese Registrierung nicht mehr
    let user = st.db.register_local(&username, &email, &hash)?;
    let enrolling = needs_enrollment(&st, &user)?;
    start_session(&st, &user, "Bestätigungslink", enrolling, &ip)
}

#[derive(Deserialize)]
struct TotpLogin {
    username: String,
    /// Eigenes Passwort oder das aus dem Verzeichnis
    #[serde(default)]
    password: String,
    code: String,
}

/// Prüft das Passwort eines Kontos: das eigene aus der Datenbank, sonst bei Konten aus dem
/// Verzeichnis per LDAP. `None`, wenn das Verzeichnis nicht antwortet.
async fn password_ok(st: &AppState, user: &User, password: &str) -> Result<Option<bool>, ApiError> {
    if st.db.has_password(user)? {
        return Ok(Some(
            st.db
                .check_password(&user.username, password)?
                .is_some_and(|u| u.id == user.id),
        ));
    }
    let Some(dir) = st.directory.as_ref().filter(|_| user.source == "ldap") else {
        let _ = crate::accounts::hash_password(password);
        return Ok(Some(false));
    };
    match dir.authenticate(&user.username, password).await {
        Ok(person) => Ok(Some(person.is_some_and(|p| p.username == user.username))),
        Err(e) => {
            tracing::error!("LDAP: {e:#}");
            Ok(None)
        }
    }
}

async fn login_totp(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<TotpLogin>,
) -> ApiResult {
    if !st.login.allows(Method::Totp) {
        return Err(not_offered(&crate::tr!("totp.title")));
    }
    let username = login_name(&input.username)?;
    let ip = client_ip(&st.ui, &headers, peer);
    if let Some(r) = throttled(&st, Some(&username), &ip) {
        return Ok(r);
    }
    // Der Code allein sind 20 Bit: über viele Konten verteilt ließe er sich trotz der Grenzen je
    // Konto und Adresse erraten. Deshalb gehört das Passwort dazu (auth.totp_password, außer bei
    // unverschlüsseltem LDAP). Erst der Code, dann das
    // Passwort: Wer Codes rät, löst so keine Bindungen am Verzeichnis aus (und sperrt dort keine
    // Konten).
    let user = st
        .auth
        .totp_login(&st.db, &st.recorder.vault, &username, &input.code)?;
    let user = match user {
        Some(user) if !st.login.totp_password => Some(user),
        Some(user) => match password_ok(&st, &user, &input.password).await? {
            Some(true) => Some(user),
            Some(false) => None,
            None => {
                let message = crate::tr!("err.directory_down");
                return Ok((
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": message })),
                )
                    .into_response());
            }
        },
        None => None,
    };
    match user {
        Some(user) => {
            let enrolling = needs_enrollment(&st, &user)?;
            start_session(&st, &user, "Authenticator-App", enrolling, &ip)
        }
        None => login_failed(
            &st,
            Some(&username),
            &ip,
            "Authenticator-App",
            &if st.login.totp_password {
                crate::tr!("err.code_password_wrong")
            } else {
                crate::tr!("err.code_wrong")
            },
        ),
    }
}

#[derive(Deserialize)]
struct RecoveryLogin {
    username: String,
    code: String,
}

/// Anmeldung ohne Gerät; danach am besten gleich ein neues einrichten
async fn login_recovery(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<RecoveryLogin>,
) -> ApiResult {
    if !st.login.second_factor() {
        return Err(not_offered(&crate::tr!("login.recovery_code")));
    }
    let username = login_name(&input.username)?;
    let ip = client_ip(&st.ui, &headers, peer);
    if let Some(r) = throttled(&st, Some(&username), &ip) {
        return Ok(r);
    }
    match st.auth.recovery_login(&st.db, &username, &input.code)? {
        Some(user) => {
            let enrolling = needs_enrollment(&st, &user)?;
            start_session(&st, &user, "Wiederherstellungscode", enrolling, &ip)
        }
        None => login_failed(
            &st,
            Some(&username),
            &ip,
            "Wiederherstellungscode",
            &crate::tr!("err.recovery_wrong"),
        ),
    }
}

#[derive(Deserialize)]
struct MagicRequest {
    username: String,
}

/// Anmeldelink per Mail anfordern. Die Antwort ist immer dieselbe, damit sich so nicht
/// herausfinden lässt, welche Konten es gibt.
async fn login_magic_request(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<MagicRequest>,
) -> ApiResult {
    if !st.login.allows(Method::MagicLink) {
        return Err(not_offered(&crate::tr!("login.way_mail")));
    }
    let username = login_name(&input.username)?;
    let ip = client_ip(&st.ui, &headers, peer);
    // Der Link geht ans Postfach und lässt sich nicht raten: gedrosselt wird nur je Adresse
    if let Some(r) =
        throttled(&st, None, &ip).or_else(|| too_many(st.auth.throttle.blocked_magic(&ip)))
    {
        return Ok(r);
    }
    st.auth.throttle.magic_requested(&ip);
    if let Some((user, token)) = st.auth.magic_link_create(&st.db, &username)? {
        // Das Token steht hinter #, damit es nie in Logs von Reverse-Proxys landet und
        // Link-Scanner der Mailsysteme es nicht beim bloßen Abrufen verbrauchen
        let link = format!("{}#/magic/{token}", st.db.templates().url());
        let minutes = (crate::auth::MAGIC_LINK_SECS / 60).to_string();
        st.db.notify(
            user.email.as_deref(),
            st.db.language(user.id)?,
            Template::MagicLink,
            &[
                ("username", &user.username),
                ("link", &link),
                ("minutes", &minutes),
            ],
            Some(crate::db::now() + crate::auth::MAGIC_LINK_SECS),
        )?;
        st.db.audit(
            &user.username,
            "login.magic",
            &crate::l!(
                "Anmeldelink per Mail angefordert",
                "sign-in link requested by mail"
            ),
        )?;
    }
    done()
}

#[derive(Deserialize)]
struct MagicFinish {
    token: String,
}

async fn login_magic_finish(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<MagicFinish>,
) -> ApiResult {
    if !st.login.allows(Method::MagicLink) {
        return Err(not_offered(&crate::tr!("login.way_mail")));
    }
    let ip = client_ip(&st.ui, &headers, peer);
    if let Some(r) = throttled(&st, None, &ip) {
        return Ok(r);
    }
    match st.auth.magic_link_login(&st.db, &input.token)? {
        Some(user) => {
            let enrolling = needs_enrollment(&st, &user)?;
            start_session(&st, &user, "Magic Link", enrolling, &ip)
        }
        None => {
            st.auth.throttle.failed_ip(&ip);
            let message = crate::tr!("err.link_invalid");
            Ok((StatusCode::UNAUTHORIZED, Json(json!({ "error": message }))).into_response())
        }
    }
}

#[derive(Deserialize)]
struct PasskeyLoginStart {
    username: String,
}

async fn login_passkey_start(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<PasskeyLoginStart>,
) -> ApiResult {
    if !st.login.allows(Method::Passkey) {
        return Err(not_offered(&crate::tr!("login.way_passkey")));
    }
    let username = login_name(&input.username)?;
    let ip = client_ip(&st.ui, &headers, peer);
    // Ein Passkey lässt sich nicht raten; die Sperre des Kontos gilt hier nicht
    if let Some(r) = throttled(&st, None, &ip) {
        return Ok(r);
    }
    match st.auth.passkey_login_begin(&st.db, &username)? {
        Some((id, options)) => ok(json!({ "id": id, "options": options })),
        // Die Antwort verrät, ob es das Konto mit Passkey gibt; deshalb zählt sie für die
        // Adresse wie ein Fehlversuch, sonst ließen sich Konten unbegrenzt abfragen
        None => login_failed(
            &st,
            None,
            &ip,
            "Passkey",
            &crate::tr!("err.no_passkey_for", username = username),
        ),
    }
}

#[derive(Deserialize)]
struct PasskeyLoginFinish {
    id: String,
    credential: webauthn_rs::prelude::PublicKeyCredential,
}

async fn login_passkey_finish(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<PasskeyLoginFinish>,
) -> ApiResult {
    if !st.login.allows(Method::Passkey) {
        return Err(not_offered(&crate::tr!("login.way_passkey")));
    }
    let ip = client_ip(&st.ui, &headers, peer);
    if let Some(r) = throttled(&st, None, &ip) {
        return Ok(r);
    }
    match st
        .auth
        .passkey_login_finish(&st.db, &input.id, &input.credential)?
    {
        Some(user) => {
            let enrolling = needs_enrollment(&st, &user)?;
            start_session(&st, &user, "Passkey", enrolling, &ip)
        }
        None => {
            st.auth.throttle.failed_ip(&ip);
            Ok((
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": crate::tr!("err.passkey_retry") })),
            )
                .into_response())
        }
    }
}

// Eigene Anmeldeverfahren

/// Mail an die Person, dass sich ihre Anmeldung geändert hat. Während der Registrierung nicht;
/// dafür kommt an ihrem Ende eine Mail mit allem, was eingerichtet ist.
fn security_notice(
    st: &AppState,
    user: &User,
    token: Option<&SessionToken>,
    by: &str,
    change: &dyn Fn() -> String,
) -> Result<(), ApiError> {
    if let Some(t) = token
        && st.db.session_enrolling(&t.0)?
    {
        return Ok(());
    }
    let lang = st.db.language(user.id)?;
    lang.with(|| {
        let time = lang.datetime(crate::db::now());
        st.db.notify(
            user.email.as_deref(),
            lang,
            Template::Security,
            &[
                ("username", &user.username),
                ("change", &change()),
                ("by", by),
                ("time", &time),
            ],
            None,
        )
    })?;
    Ok(())
}

/// Eingerichtete Anmeldeverfahren als Aufzählung für Mails
fn methods_list(
    st: &AppState,
    user: &User,
    methods: &crate::auth::Methods,
) -> Result<String, ApiError> {
    let mut lines = Vec::new();
    if st.login.allows(Method::Password) {
        lines.push(if user.source == "ldap" && !st.db.has_password(user)? {
            format!("- {}", crate::tr!("mail.method_password_dir"))
        } else {
            format!("- {}", crate::tr!("mail.method_password"))
        });
    }
    if st.login.allows(Method::Passkey) {
        for p in &methods.passkeys {
            lines.push(format!(
                "- {}",
                crate::tr!("mail.method_passkey", name = p.name)
            ));
        }
    }
    if st.login.allows(Method::Totp) && methods.totp {
        lines.push(format!("- {}", crate::tr!("mail.method_totp")));
    }
    if st.login.allows(Method::MagicLink) && user.email.is_some() {
        lines.push(format!("- {}", crate::tr!("mail.method_magic")));
    }
    if methods.recovery_codes > 0 {
        lines.push(format!(
            "- {}",
            crate::tr!("mail.method_recovery", n = methods.recovery_codes)
        ));
    }
    Ok(lines.join("\n"))
}

fn signed_in(actor: &Actor) -> Result<&User, ApiError> {
    match actor {
        Actor::User(u) => Ok(u),
        Actor::System => Err(crate::service::forbidden(crate::tr!("err.signed_in_only")).into()),
    }
}

async fn my_auth(State(st): State<AppState>, Extension(actor): Extension<Actor>) -> ApiResult {
    ok(st.auth.methods(&st.db, signed_in(&actor)?)?)
}

async fn totp_begin(State(st): State<AppState>, Extension(actor): Extension<Actor>) -> ApiResult {
    if !st.login.allows(Method::Totp) {
        return Err(not_offered(&crate::tr!("totp.title")));
    }
    ok(st
        .auth
        .totp_begin(&st.db, &st.recorder.vault, signed_in(&actor)?)
        .map_err(|e| invalid(format!("{e:#}")))?)
}

#[derive(Deserialize)]
struct CodeInput {
    code: String,
}

async fn totp_confirm(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Extension(token): Extension<SessionToken>,
    Json(input): Json<CodeInput>,
) -> ApiResult {
    let user = signed_in(&actor)?;
    if !st
        .auth
        .totp_confirm(&st.db, &st.recorder.vault, user, &input.code)?
    {
        return Err(invalid(crate::tr!("err.totp_mismatch")).into());
    }
    security_notice(&st, user, Some(&token), &user.username, &|| {
        crate::tr!("mail.change.totp_added")
    })?;
    done()
}

async fn totp_remove(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Extension(token): Extension<SessionToken>,
) -> ApiResult {
    let user = signed_in(&actor)?;
    if st.auth.totp_remove(&st.db, user)? {
        // Meist ist das Gerät weg; andere Sitzungen darauf sollen nicht weiterlaufen
        st.db.revoke_other_sessions(user, Some(&token.0))?;
        security_notice(&st, user, Some(&token), &user.username, &|| {
            crate::tr!("mail.change.totp_removed")
        })?;
    }
    done()
}

#[derive(Deserialize)]
struct PasskeyName {
    name: String,
}

async fn passkey_begin(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(input): Json<PasskeyName>,
) -> ApiResult {
    if !st.login.allows(Method::Passkey) {
        return Err(not_offered(&crate::tr!("login.way_passkey")));
    }
    let (id, options) = st
        .auth
        .passkey_begin(&st.db, signed_in(&actor)?, &input.name)
        .map_err(|e| invalid(format!("{e:#}")))?;
    ok(json!({ "id": id, "options": options }))
}

#[derive(Deserialize)]
struct PasskeyFinish {
    id: String,
    credential: webauthn_rs::prelude::RegisterPublicKeyCredential,
}

async fn passkey_finish(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Extension(token): Extension<SessionToken>,
    Json(input): Json<PasskeyFinish>,
) -> ApiResult {
    let user = signed_in(&actor)?;
    let name = st
        .auth
        .passkey_finish(&st.db, user, &input.id, &input.credential)
        .map_err(|e| invalid(format!("{e:#}")))?;
    security_notice(&st, user, Some(&token), &user.username, &|| {
        crate::tr!("mail.change.passkey_added", name = name)
    })?;
    done()
}

async fn passkey_remove(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Extension(token): Extension<SessionToken>,
    Path(id): Path<i64>,
) -> ApiResult {
    let user = signed_in(&actor)?;
    let Some(name) = st.auth.passkey_remove(&st.db, user, id)? else {
        return Err(crate::service::not_found(crate::tr!("err.no_own_passkey", id = id)).into());
    };
    st.db.revoke_other_sessions(user, Some(&token.0))?;
    security_notice(&st, user, Some(&token), &user.username, &|| {
        crate::tr!("mail.change.passkey_removed", name = name)
    })?;
    done()
}

async fn recovery_generate(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Extension(token): Extension<SessionToken>,
) -> ApiResult {
    let user = signed_in(&actor)?;
    if !enrolled(&st, &st.auth.methods(&st.db, user)?) {
        return Err(invalid(crate::tr!("err.setup_first")).into());
    }
    let codes = st.auth.recovery_generate(&st.db, user)?;
    security_notice(&st, user, Some(&token), &user.username, &|| {
        crate::tr!("mail.change.recovery")
    })?;
    ok(json!({ "codes": codes }))
}

/// Registrierung abschließen: aus der eingeschränkten Sitzung wird eine gewöhnliche
async fn enroll_finish(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Extension(token): Extension<SessionToken>,
) -> ApiResult {
    let methods = st.auth.methods(&st.db, signed_in(&actor)?)?;
    if !enrolled(&st, &methods) {
        return Err(invalid(crate::tr!("err.setup_first")).into());
    }
    if methods.recovery_codes == 0 {
        return Err(invalid(crate::tr!("err.recovery_first")).into());
    }
    let days = st.ui.session_days.clamp(1, 365);
    st.db.finish_enrollment(&token.0, days)?;
    st.db.audit(
        actor.name(),
        "user.enroll",
        &crate::l!("Registrierung abgeschlossen", "registration completed"),
    )?;
    // Beim ersten Mal die Bestätigung der Registrierung, danach (etwa nach dem Zurücksetzen)
    // ein Hinweis, dass die Anmeldung neu eingerichtet ist
    let user = signed_in(&actor)?;
    if st.db.mark_registered(user)? {
        let lang = st.db.language(user.id)?;
        let list = lang.with(|| methods_list(&st, user, &methods))?;
        lang.with(|| {
            st.db.notify(
                user.email.as_deref(),
                lang,
                Template::Registered,
                &[("username", &user.username), ("methods", &list)],
                None,
            )
        })?;
    } else {
        security_notice(&st, user, None, &user.username, &|| {
            let list = methods_list(&st, user, &methods).unwrap_or_default();
            crate::tr!("mail.change.reenrolled", list = list)
        })?;
    }
    Ok((
        [(
            header::SET_COOKIE,
            session_cookie(&st, &token.0, i64::from(days) * 86_400),
        )],
        StatusCode::NO_CONTENT,
    )
        .into_response())
}

/// Administratoren: Authenticator-App und Passkeys einer Person entfernen, etwa nach Verlust des Handys
async fn reset_auth(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(username): Path<String>,
) -> ApiResult {
    actor.require(Role::Admin)?;
    let user = st.db.user_by_name(&username)?.ok_or_else(|| {
        crate::service::not_found(crate::tr!("err.no_user_name", username = username))
    })?;
    st.auth.reset(&st.db, actor.name(), &user)?;
    security_notice(&st, &user, None, actor.name(), &|| {
        crate::tr!("mail.change.reset")
    })?;
    done()
}

#[derive(Deserialize)]
struct DirectoryQuery {
    q: String,
}

/// Personen im Verzeichnis (LDAP), zum Aufnehmen in Gruppen, Kontingente und den Zeitplan
async fn search_directory(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<DirectoryQuery>,
) -> ApiResult {
    actor.require(Role::Lecturer)?;
    let Some(dir) = &st.directory else {
        return Err(crate::service::not_found(crate::tr!("err.no_directory")).into());
    };
    if q.q.trim().chars().count() < 2 {
        return ok(Vec::<crate::ldap::Person>::new());
    }
    ok(dir.search_people(&q.q).await?)
}

/// Prüft Benutzernamen ohne Konto gegen das Verzeichnis und liefert sie in dessen Schreibweise;
/// unbekannte werden abgewiesen. Mit `create` bekommen gefundene Personen ein Konto (Rolle User,
/// E-Mail aus dem Verzeichnis), weil etwa ein Kontingent eines braucht. Ohne Verzeichnis bleiben
/// die Namen, wie sie sind. Zu Personen ohne Konto kommt die Adresse aus dem Verzeichnis mit.
async fn from_directory(
    st: &AppState,
    actor: &Actor,
    names: &[String],
    create: bool,
) -> Result<Vec<(String, Option<String>)>, ApiError> {
    let names: Vec<&str> = names
        .iter()
        .map(|n| n.trim())
        .filter(|n| !n.is_empty())
        .collect();
    let Some(dir) = st
        .directory
        .as_ref()
        .filter(|_| actor.role() >= Role::Lecturer)
    else {
        return Ok(names.into_iter().map(|n| (n.to_string(), None)).collect());
    };
    let mut missing = Vec::new();
    for name in &names {
        if st.db.user_by_name(name)?.is_none() {
            missing.push(*name);
        }
    }
    if missing.is_empty() {
        return Ok(names.into_iter().map(|n| (n.to_string(), None)).collect());
    }
    let found = dir.find_many(&missing).await?;
    let unknown: Vec<&str> = missing
        .iter()
        .zip(&found)
        .filter(|(_, p)| p.is_none())
        .map(|(n, _)| *n)
        .collect();
    if !unknown.is_empty() {
        return Err(invalid(crate::tr!(
            "err.not_in_directory",
            names = unknown.join(", ")
        ))
        .into());
    }
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        match missing
            .iter()
            .position(|m| *m == name)
            .and_then(|i| found[i].as_ref())
        {
            Some(person) => {
                if create && st.db.user_by_name(&person.username)?.is_none() {
                    st.db.create_user(
                        actor.name(),
                        &person.username,
                        person.email.as_deref(),
                        Role::User,
                    )?;
                }
                out.push((person.username.clone(), person.email.clone()));
            }
            None => out.push((name.to_string(), None)),
        }
    }
    Ok(out)
}

async fn logout(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Extension(token): Extension<SessionToken>,
) -> ApiResult {
    if let (Actor::User(user), Some(id)) = (&actor, st.db.session_id(&token.0)?) {
        st.db.revoke_session(user, id)?;
    }
    Ok((
        [(header::SET_COOKIE, session_cookie(&st, "", 0))],
        StatusCode::NO_CONTENT,
    )
        .into_response())
}

/// Die letzten 24 Stunden; einen längeren Zeitraum zeigt das öffentliche Dashboard nicht
async fn public_dashboard(State(st): State<AppState>) -> ApiResult {
    ok(st.db.public_dashboard()?)
}

async fn public_schedule(State(st): State<AppState>) -> ApiResult {
    ok(st.db.public_schedule()?)
}

/// Anfragen und Token aller Nutzer je Tag, aggregiert ohne Personen; dieselben Werte wie die
/// Admin-Seite Nutzung, deshalb auch ohne Anmeldung als Ansicht des öffentlichen Dashboards
async fn public_usage(State(st): State<AppState>, Query(q): Query<DaysQuery>) -> ApiResult {
    ok(st
        .db
        .daily_usage(q.days.unwrap_or(30).clamp(1, 365), chrono::Local::now())?)
}

async fn me(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Extension(token): Extension<SessionToken>,
) -> ApiResult {
    let mut me = serde_json::to_value(Service::new(&st.db, &actor).personal_dashboard()?)
        .map_err(anyhow::Error::from)?;
    me["directory"] = json!(st.directory.is_some());
    me["enrolling"] = json!(st.db.session_enrolling(&token.0)?);
    me["auth"] = json!({
        "methods": st.login.methods,
        "registration": st.login.registration,
        "min_password_length": st.login.min_password_length,
    });
    if let Actor::User(user) = &actor {
        me["has_password"] = json!(st.db.has_password(user)?);
    }
    me["subtitle"] = json!(st.ui.subtitle());
    // Mit Löschfrist gilt ein neues Kontingent höchstens so viele Monate
    me["quota_max_months"] = json!(
        st.db
            .expire_usage_enabled()
            .then_some(crate::quota::MAX_MONTHS)
    );
    if let Actor::User(user) = &actor {
        me["theme"] = json!(st.db.theme(user)?);
        // Eigene Wahl (oder null) und was gilt; die Oberfläche lädt danach ihre Texte
        let setting = st.db.language_setting(user.id)?;
        me["language_setting"] = json!(setting);
        me["language"] = json!(setting.unwrap_or_else(Lang::install));
    }
    me["install_language"] = json!(Lang::install());
    me["languages"] = languages();
    ok(me)
}

#[derive(Deserialize)]
struct LanguageInput {
    /// Code wie "en"; null für die Sprache der Installation
    language: Option<String>,
}

/// Sprache von Oberfläche und Mails für den angemeldeten Benutzer
async fn set_language(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(input): Json<LanguageInput>,
) -> ApiResult {
    let user = signed_in(&actor)?;
    let lang = match input
        .language
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        None => None,
        Some(code) => Some(
            Lang::parse(code)
                .ok_or_else(|| invalid(crate::tr!("err.unknown_language", code = code)))?,
        ),
    };
    st.db.set_language(user, lang)?;
    let effective = lang.unwrap_or_else(Lang::install);
    ok(json!({ "language": effective, "language_setting": lang }))
}

#[derive(Deserialize)]
struct ThemeInput {
    theme: String,
}

/// Darstellung der Oberfläche für den angemeldeten Benutzer
async fn set_theme(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(input): Json<ThemeInput>,
) -> ApiResult {
    let light = match input.theme.as_str() {
        "light" => true,
        "dark" => false,
        _ => return Err(invalid(crate::tr!("err.theme")).into()),
    };
    st.db.set_theme(signed_in(&actor)?, light)?;
    done()
}

// Benutzer

async fn list_users(State(st): State<AppState>, Extension(actor): Extension<Actor>) -> ApiResult {
    ok(Service::new(&st.db, &actor).list_users()?)
}

async fn add_user(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(mut input): Json<UserInput>,
) -> ApiResult {
    // Mit Verzeichnis kommen Schreibweise und E-Mail-Adresse von dort, soweit die Person darin
    // steht; registrieren sich alle über das Verzeichnis, gibt es keine Konten außerhalb.
    if let Some(dir) = st
        .directory
        .as_ref()
        .filter(|_| actor.role() >= Role::Admin)
    {
        match dir.find(&input.username).await? {
            Some(person) => {
                input.username = person.username;
                input.email = input
                    .email
                    .filter(|e| !e.trim().is_empty())
                    .or(person.email);
            }
            // Registrieren sich alle über das Verzeichnis, fängt das Tippfehler ab
            None if st.login.registration == Registration::Ldap => {
                return Err(invalid(crate::tr!(
                    "err.not_in_directory_short",
                    name = input.username
                ))
                .into());
            }
            None => {}
        }
    }
    let user = Service::new(&st.db, &actor).add_user(&input)?;
    if st.directory.is_some() && st.login.registration == Registration::Ldap {
        st.db.set_source(&user.username, "ldap")?;
    }
    Ok((StatusCode::CREATED, Json(user)).into_response())
}

async fn update_user(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(username): Path<String>,
    Json(patch): Json<UserPatch>,
) -> ApiResult {
    ok(Service::new(&st.db, &actor).update_user(&username, &patch)?)
}

#[derive(Deserialize)]
struct PasswordInput {
    password: String,
    /// Das bisherige Passwort, beim Ändern des eigenen
    current: Option<String>,
}

/// Passwort eines Kontos setzen (Administratoren); das eigene geht über /me/password
async fn set_password(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(username): Path<String>,
    Json(input): Json<PasswordInput>,
) -> ApiResult {
    Service::new(&st.db, &actor).set_password(
        &username,
        &input.password,
        input.current.as_deref(),
        st.login.min_password_length,
    )?;
    done()
}

/// Eigenes Passwort ändern oder (bei einem Konto ohne) festlegen. Die anderen Sitzungen enden.
async fn change_password(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Extension(token): Extension<SessionToken>,
    Json(input): Json<PasswordInput>,
) -> ApiResult {
    let user = signed_in(&actor)?;
    Service::new(&st.db, &actor).set_password(
        &user.username,
        &input.password,
        input.current.as_deref(),
        st.login.min_password_length,
    )?;
    st.db.revoke_other_sessions(user, Some(&token.0))?;
    security_notice(&st, user, Some(&token), &user.username, &|| {
        crate::tr!("mail.change.password")
    })?;
    done()
}

// Gruppen

#[derive(Deserialize)]
struct NameInput {
    name: String,
}

#[derive(Deserialize)]
struct MembersInput {
    usernames: Vec<String>,
}

async fn list_groups(State(st): State<AppState>, Extension(actor): Extension<Actor>) -> ApiResult {
    ok(Service::new(&st.db, &actor).list_groups()?)
}

async fn create_group(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(input): Json<NameInput>,
) -> ApiResult {
    Ok((
        StatusCode::CREATED,
        Json(Service::new(&st.db, &actor).create_group(&input.name)?),
    )
        .into_response())
}

async fn show_group(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(name): Path<String>,
) -> ApiResult {
    ok(Service::new(&st.db, &actor).show_group(&name)?)
}

async fn delete_group(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(name): Path<String>,
) -> ApiResult {
    Service::new(&st.db, &actor).delete_group(&name)?;
    done()
}

async fn add_members(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(name): Path<String>,
    Json(input): Json<MembersInput>,
) -> ApiResult {
    // Erst die Berechtigung, dann das Verzeichnis: wer die Gruppe nicht verwaltet, bekommt 403
    Service::new(&st.db, &actor).managed_group(&name)?;
    let people = from_directory(&st, &actor, &input.usernames, false).await?;
    let added = Service::new(&st.db, &actor).add_members(&name, &people)?;
    ok(added
        .into_iter()
        .map(|(u, a)| json!({ "username": u, "result": a }))
        .collect::<Vec<_>>())
}

async fn remove_member(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path((name, username)): Path<(String, String)>,
) -> ApiResult {
    Service::new(&st.db, &actor).remove_member(&name, &username)?;
    done()
}

// Keys

#[derive(Deserialize)]
struct QuotaChoice {
    quota_id: Option<i64>,
}

async fn list_keys(State(st): State<AppState>, Extension(actor): Extension<Actor>) -> ApiResult {
    ok(Service::new(&st.db, &actor).list_keys()?)
}

/// Ein uncensored Key braucht bei Usern und Lecturern eine Bestätigung mit Passkey oder
/// Authenticator-App (Feld `confirm`); wer keines davon eingerichtet hat, richtet es zuerst ein.
/// Fehlversuche zählen wie bei der Anmeldung gegen das Konto.
async fn create_key(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(mut body): Json<Value>,
) -> ApiResult {
    let confirmation = body
        .as_object_mut()
        .and_then(|o| o.remove("confirm"))
        .filter(|c| !c.is_null());
    let input: KeyInput = serde_json::from_value(body)
        .map_err(|e| invalid(crate::tr!("err.invalid_input", e = e)))?;
    let svc = Service::new(&st.db, &actor);
    let mut confirmed = None;
    if input.uncensored && svc.uncensored_key_needs_confirmation() {
        let user = signed_in(&actor)?;
        if !st.auth.methods(&st.db, user)?.any() {
            return Err(invalid(crate::tr!("err.unc_setup_first")).into());
        }
        let Some(confirmation) = confirmation else {
            return Err(crate::service::forbidden(crate::tr!("err.unc_confirm")).into());
        };
        if let Some(r) = too_many(st.auth.throttle.blocked_user(&user.username)) {
            return Ok(r);
        }
        let confirmation: crate::auth::Confirmation = serde_json::from_value(confirmation)
            .map_err(|_| invalid(crate::tr!("err.confirm_expected")))?;
        match st
            .auth
            .confirm(&st.db, &st.recorder.vault, user, &confirmation)?
        {
            Some(how) => confirmed = Some(how),
            None => {
                st.auth.throttle.failed_user(&user.username);
                st.db.audit(
                    &user.username,
                    "confirm.failed",
                    &crate::l!(
                        "Bestätigung eines uncensored Keys gescheitert",
                        "confirmation of an uncensored key failed"
                    ),
                )?;
                return Err(invalid(crate::tr!("err.confirm_rejected")).into());
            }
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(svc.create_key(&input, confirmed)?),
    )
        .into_response())
}

/// Bestätigung mit Passkey beginnen, etwa für einen uncensored Key
async fn confirm_passkey_begin(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> ApiResult {
    let user = signed_in(&actor)?;
    match st.auth.confirm_passkey_begin(&st.db, user)? {
        Some((id, options)) => ok(json!({ "id": id, "options": options })),
        None => Err(invalid(crate::tr!("err.no_passkey")).into()),
    }
}

async fn revoke_key(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> ApiResult {
    Service::new(&st.db, &actor).revoke_key(id)?;
    done()
}

async fn set_key_quota(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    Json(input): Json<QuotaChoice>,
) -> ApiResult {
    Service::new(&st.db, &actor).set_key_quota(id, input.quota_id)?;
    done()
}

/// Angebotene Modelle je Schnittstelle, für die Auswahl in Kontingenten und im Zeitplan
/// Alle Modelle mit ihren Rechnern, für Kontingente, Zeitplan und die Endpunkte unter „Meine
/// Keys“; für alle Angemeldeten, die Namen stehen ohnehin im öffentlichen Dashboard und Zeitplan
/// Uncensored Modelle fehlen, wenn der Aufrufer sie nicht sehen darf (siehe [`crate::uncensored`]).
async fn models(State(st): State<AppState>, Extension(actor): Extension<Actor>) -> ApiResult {
    let sees = Service::new(&st.db, &actor).sees_uncensored()?;
    let marked = st.db.uncensored_models()?;
    let list: Vec<Value> = st
        .sched
        .catalog_entries()
        .into_iter()
        .filter_map(|(engine, model, nodes)| {
            let id = format!("{}/{model}", engine.as_str());
            let uncensored = marked.contains(&id);
            (sees || !uncensored).then_some((engine, model, nodes, uncensored))
        })
        .map(|(engine, model, nodes, uncensored)| {
            // Erwarteter Speicher je Rechner; er kann sich unterscheiden (Vorgaben je Rechner)
            let mb: serde_json::Map<String, Value> =
                nodes.iter().map(|(n, mb)| (n.clone(), json!(mb))).collect();
            let nodes: Vec<&String> = nodes.iter().map(|(n, _)| n).collect();
            json!({ "engine": engine.as_str(), "model": model, "id": format!("{}/{model}", engine.as_str()), "nodes": nodes, "mb": mb, "uncensored": uncensored })
        })
        .collect();
    ok(list)
}

// Uncensored (Administratoren)

async fn uncensored_overview(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> ApiResult {
    ok(Service::new(&st.db, &actor).uncensored_overview()?)
}

#[derive(Deserialize)]
struct UncensoredMark {
    model: String,
    uncensored: bool,
}

async fn mark_uncensored(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(input): Json<UncensoredMark>,
) -> ApiResult {
    Service::new(&st.db, &actor).mark_uncensored(&input.model, input.uncensored)?;
    done()
}

#[derive(Deserialize)]
struct UncensoredPermission {
    uncensored: bool,
}

async fn set_uncensored_permission(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(username): Path<String>,
    Json(input): Json<UncensoredPermission>,
) -> ApiResult {
    Service::new(&st.db, &actor).set_uncensored_permission(&username, input.uncensored)?;
    done()
}

// Kontingente

async fn list_quotas(State(st): State<AppState>, Extension(actor): Extension<Actor>) -> ApiResult {
    ok(Service::new(&st.db, &actor).list_quotas()?)
}

async fn create_quota(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(mut input): Json<QuotaInput>,
) -> ApiResult {
    if let Some(user) = &input.user {
        input.user = from_directory(&st, &actor, std::slice::from_ref(user), true)
            .await?
            .pop()
            .map(|(name, _)| name);
    }
    Ok((
        StatusCode::CREATED,
        Json(Service::new(&st.db, &actor).create_quota(&st.sched, &input)?),
    )
        .into_response())
}

async fn show_quota(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> ApiResult {
    ok(Service::new(&st.db, &actor).show_quota(id)?)
}

async fn remove_quota(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> ApiResult {
    Service::new(&st.db, &actor).remove_quota(id)?;
    done()
}

// Zeitplan

async fn list_schedule(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> ApiResult {
    ok(Service::new(&st.db, &actor).list_schedule()?)
}

/// Personen der exklusiven Nutzung brauchen ein Konto
async fn schedule_users(
    st: &AppState,
    actor: &Actor,
    input: &mut ScheduleInput,
) -> Result<(), ApiError> {
    // Den Zeitplan pflegen Administratoren; für andere legt das Verzeichnis keine Konten an,
    // bevor der Service die Anfrage ohnehin ablehnt
    if actor.role() < Role::Admin {
        return Ok(());
    }
    if let ScheduleInput::Exclusive { users, .. } = input {
        *users = from_directory(st, actor, users, true)
            .await?
            .into_iter()
            .map(|(name, _)| name)
            .collect();
    }
    Ok(())
}

async fn add_schedule(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(mut input): Json<ScheduleInput>,
) -> ApiResult {
    schedule_users(&st, &actor, &mut input).await?;
    Ok((
        StatusCode::CREATED,
        Json(Service::new(&st.db, &actor).add_schedule(&st.sched, &input)?),
    )
        .into_response())
}

async fn update_schedule(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
    Json(mut input): Json<ScheduleInput>,
) -> ApiResult {
    schedule_users(&st, &actor, &mut input).await?;
    ok(Service::new(&st.db, &actor).update_schedule(&st.sched, id, &input)?)
}

async fn remove_schedule(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> ApiResult {
    Service::new(&st.db, &actor).remove_schedule(id)?;
    done()
}

// Aufzeichnungen

#[derive(Deserialize)]
struct RecordingStart {
    key_id: i64,
    count: u32,
}

#[derive(Deserialize)]
struct RecordingStop {
    key_id: i64,
}

async fn list_recordings(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> ApiResult {
    ok(Service::new(&st.db, &actor).list_recordings()?)
}

async fn start_recording(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(input): Json<RecordingStart>,
) -> ApiResult {
    let r = Service::new(&st.db, &actor).start_recording(
        input.key_id,
        input.count,
        &st.recorder.cfg,
        &st.recorder.vault,
    )?;
    Ok((StatusCode::CREATED, Json(r)).into_response())
}

async fn stop_recording(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(input): Json<RecordingStop>,
) -> ApiResult {
    ok(Service::new(&st.db, &actor).stop_recording(input.key_id, &st.recorder.cfg)?)
}

/// Liefert die Aufzeichnung als JSONL. Ist alles abgeschickt, wird sie zehn Minuten später
/// gelöscht; ob die Daten angekommen sind, sieht der Server nicht, so bleibt Zeit für einen
/// neuen Versuch. Bricht der Download vorher ab, bleibt sie bis zum Ende der Frist erhalten.
async fn download_recording(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> ApiResult {
    let lines = Service::new(&st.db, &actor).recording_lines(id, &st.recorder.vault)?;
    let stream = Download {
        lines: lines.into_iter().map(|l| Bytes::from(l + "\n")).collect(),
        done: Some((st.db.clone(), actor, id)),
    };
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-ndjson".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"aufzeichnung-{id}.jsonl\""),
            ),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

struct Download {
    lines: VecDeque<Bytes>,
    done: Option<(Arc<Db>, Actor, i64)>,
}

impl Stream for Download {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(line) = self.lines.pop_front() {
            return Poll::Ready(Some(Ok(line)));
        }
        // Alles abgeschickt: zum Löschen vormerken
        if let Some((db, actor, id)) = self.done.take()
            && let Err(e) = Service::new(&db, &actor).recording_downloaded(id, true)
        {
            tracing::warn!(
                "{}",
                crate::l!(
                    "Aufzeichnung {id} nicht gelöscht: {e:#}",
                    "recording {id} not deleted: {e:#}"
                )
            );
        }
        Poll::Ready(None)
    }
}

// Sitzungen

async fn list_sessions(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> ApiResult {
    ok(Service::new(&st.db, &actor).list_sessions()?)
}

async fn revoke_session(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<i64>,
) -> ApiResult {
    Service::new(&st.db, &actor).revoke_session(id)?;
    done()
}

// Betrieb

#[derive(Deserialize)]
struct LimitQuery {
    limit: Option<u32>,
}

#[derive(Deserialize)]
struct PruneInput {
    older_than_days: u32,
}

async fn audit(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<LimitQuery>,
) -> ApiResult {
    ok(Service::new(&st.db, &actor).audit(q.limit.unwrap_or(100).min(10_000))?)
}

async fn prune_usage(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(input): Json<PruneInput>,
) -> ApiResult {
    let deleted = Service::new(&st.db, &actor).prune_usage(input.older_than_days)?;
    ok(json!({ "deleted": deleted }))
}

#[derive(Deserialize)]
struct DaysQuery {
    days: Option<u32>,
}

/// Anfragen und Token aller Nutzer je Tag, für die Seite Nutzung
async fn daily_usage(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<DaysQuery>,
) -> ApiResult {
    actor.require(Role::Admin)?;
    ok(st
        .db
        .daily_usage(q.days.unwrap_or(30).clamp(1, 365), chrono::Local::now())?)
}

#[derive(Deserialize)]
struct TopQuery {
    days: Option<u32>,
    limit: Option<i64>,
}

/// Die Top-Nutzer nach Anfragen und nach Token, für die Seite Nutzung
async fn top_users(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<TopQuery>,
) -> ApiResult {
    actor.require(Role::Admin)?;
    ok(st.db.top_users(
        q.days.unwrap_or(30).clamp(1, 365),
        q.limit.unwrap_or(10).clamp(1, 50),
    )?)
}

/// Minimale, maximale, mittlere und Median-Wartezeit in der Warteschlange, für die Seite Nutzung
async fn queue_wait(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<DaysQuery>,
) -> ApiResult {
    actor.require(Role::Admin)?;
    ok(st.db.queue_wait(q.days.unwrap_or(30).clamp(1, 365))?)
}

/// Ladezeit, beantwortete Anfragen und generierte Token je Modell, für die Seite Nutzung
async fn model_shares(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<DaysQuery>,
) -> ApiResult {
    actor.require(Role::Admin)?;
    ok(st.db.model_shares(q.days.unwrap_or(30).clamp(1, 365))?)
}

/// Die Monate mit Übersicht, der jüngste zuerst, für die Auswahl auf der Seite Nutzung
async fn usage_months(State(st): State<AppState>, Extension(actor): Extension<Actor>) -> ApiResult {
    actor.require(Role::Admin)?;
    ok(st.db.usage_months()?)
}

/// Die Übersicht eines abgelaufenen Monats ("2026-10") samt Top-Liste. Die Top-Liste kommt aus
/// den Anfrage-Metadaten und ihren Zusammenfassungen und fehlt (`null`), wenn es für den Monat
/// keine mehr gibt.
async fn usage_month(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(month): Path<String>,
) -> ApiResult {
    actor.require(Role::Admin)?;
    let (Some(first), Some(usage)) = (months::month_start(&month), st.db.usage_month(&month)?)
    else {
        return Err(not_found(crate::tr!("err.no_month", month = month)).into());
    };
    let until = dashboard::midnight(first + chrono::Months::new(1));
    let top = st
        .db
        .top_users_between(dashboard::midnight(first), until, 10)?;
    let top = (!top.by_requests.is_empty()).then_some(top);
    let mut body = serde_json::to_value(usage).map_err(anyhow::Error::from)?;
    body["top"] = serde_json::to_value(top).map_err(anyhow::Error::from)?;
    ok(body)
}

/// Anfragen, Token und Wartezeit je Stunde und Tag, für die Detailansicht der Seite Nutzung
async fn hourly_detail(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<DaysQuery>,
) -> ApiResult {
    actor.require(Role::Admin)?;
    ok(st
        .db
        .hourly_detail(q.days.unwrap_or(30).clamp(1, 365), chrono::Local::now())?)
}

/// Zustand der Rechner und Engines samt empfohlenen Einstellungen (Administratoren)
/// Was über die Person gespeichert ist, als JSON (für die Vorschau vor einer Löschung)
// Die DSGVO-Auskunft liest Nutzungs- und Audit-Tafel und hält dabei die eine
// SQLite-Verbindung über Sekunden. Auf dem Blocking-Pool kann sie die Async-Welt
// (Anfragen, Scheduler) nicht aufhalten, sondern nur kurz die Datenbank.
async fn gdpr_preview(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(username): Path<String>,
) -> ApiResult {
    let db = st.db.clone();
    let report = {
        let lang = Lang::current();
        tokio::task::spawn_blocking(move || {
            lang.with(|| Service::new(&db, &actor).gdpr_preview(&username))
        })
    }
    .await
    .map_err(|e| {
        ApiError(anyhow::anyhow!(crate::l!(
            "Auskunft-Task: {e}",
            "report task: {e}"
        )))
    })??;
    ok(report)
}

/// Druckbare Auskunft; eine eigenständige Seite ohne Skripte und ohne externe Quellen
async fn gdpr_report(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(username): Path<String>,
) -> ApiResult {
    let db = st.db.clone();
    let report = {
        let lang = Lang::current();
        tokio::task::spawn_blocking(move || {
            lang.with(|| Service::new(&db, &actor).gdpr_report(&username))
        })
    }
    .await
    .map_err(|e| {
        ApiError(anyhow::anyhow!(crate::l!(
            "Auskunft-Task: {e}",
            "report task: {e}"
        )))
    })??;
    Ok(report_page(&report))
}

/// Dieselbe Auskunft, aber immer nur über die angemeldete Person
async fn gdpr_self_report(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> ApiResult {
    let db = st.db.clone();
    let report = {
        let lang = Lang::current();
        tokio::task::spawn_blocking(move || {
            lang.with(|| Service::new(&db, &actor).gdpr_self_report())
        })
    }
    .await
    .map_err(|e| {
        ApiError(anyhow::anyhow!(crate::l!(
            "Auskunft-Task: {e}",
            "report task: {e}"
        )))
    })??;
    Ok(report_page(&report))
}

fn report_page(report: &crate::gdpr::Report) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        crate::gdpr::render_html(report),
    )
        .into_response()
}

#[derive(Deserialize)]
struct GdprDeleteInput {
    confirm: String,
}

async fn gdpr_delete(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(username): Path<String>,
    Json(input): Json<GdprDeleteInput>,
) -> ApiResult {
    // Auch das Löschen kaskadiert durch die großen Tafeln — auf dem Blocking-Pool (siehe oben)
    let db = st.db.clone();
    let lang = Lang::current();
    let deleted = tokio::task::spawn_blocking(move || {
        lang.with(|| Service::new(&db, &actor).gdpr_delete(&username, &input.confirm))
    })
    .await
    .map_err(|e| ApiError(anyhow!(crate::l!("Lösch-Task: {e}", "deletion task: {e}"))))??;
    ok(deleted)
}

#[derive(Deserialize)]
struct PoolInput {
    in_pool: bool,
    #[serde(default)]
    reason: String,
}

/// Rechner von Hand aus dem Pool nehmen oder wieder aufnehmen; wirkt sofort
async fn set_pool(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(name): Path<String>,
    Json(input): Json<PoolInput>,
) -> ApiResult {
    let nodes: Vec<String> = st.sched.nodes.iter().map(|n| n.name.clone()).collect();
    let svc = Service::new(&st.db, &actor);
    if input.in_pool {
        svc.return_to_pool(&nodes, &name)?;
    } else {
        svc.take_out_of_pool(&nodes, &name, &input.reason)?;
    }
    st.sched.apply_schedule().await;
    ok(json!({ "node": name, "in_pool": input.in_pool }))
}

async fn status(State(st): State<AppState>, Extension(actor): Extension<Actor>) -> ApiResult {
    actor.require(Role::Admin)?;
    let mut snapshot = st.sched.snapshot();
    if let Some(nodes) = snapshot.get_mut("nodes").and_then(Value::as_array_mut) {
        for (i, node) in nodes.iter_mut().enumerate() {
            let engines: Vec<Value> = st
                .sched
                .engine_report(i)
                .into_iter()
                .map(|(engine, settings, issues)| json!({ "engine": engine.as_str(), "settings": settings, "issues": issues }))
                .collect();
            node["engines"] = Value::Array(engines);
        }
    }
    ok(snapshot)
}

async fn outbox(State(st): State<AppState>, Extension(actor): Extension<Actor>) -> ApiResult {
    actor.require(Role::Admin)?;
    let mails: Vec<Value> = st
        .db
        .outbox()?
        .into_iter()
        .map(|m| {
            json!({
                "ts": m.ts, "to": m.to, "subject": m.subject, "body": m.body,
                "attempts": m.attempts, "error": m.error,
            })
        })
        .collect();
    ok(mails)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_names_are_never_empty() {
        // Ein leerer Name zählte unter dem Schlüssel, den Link und Passkey mitprüfen
        assert_eq!(login_name("  Mueller ").ok().as_deref(), Some("mueller"));
        assert!(login_name("").is_err());
        assert!(login_name("   ").is_err());
        assert!(login_name(&"x".repeat(MAX_USERNAME + 1)).is_err());
        assert!(login_name(&"x".repeat(MAX_USERNAME)).is_ok());
    }
}
