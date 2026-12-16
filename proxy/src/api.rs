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
        .route("/catalog", get(model_catalog).put(set_model_info))
        .route("/catalog/detect", post(detect_modalities))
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

/// Die letzten 24 Stunden; einen längeren Zeitraum zeigt das öffentliche Dashboard nicht.
/// Dazu die gerade geladenen Modelle und ob sie genutzt werden, damit man zum Ausprobieren ein
/// geladenes Modell nimmt, statt ein anderes zu verdrängen; uncensored Modelle ohne Namen.
async fn public_dashboard(State(st): State<AppState>) -> ApiResult {
    let mut v = serde_json::to_value(st.db.public_dashboard()?).map_err(anyhow::Error::from)?;
    v["nodes"] = st.sched.live_models(&st.db.uncensored_models()?);
    ok(v)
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
    let infos = st.db.model_infos()?;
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
            // Was das Modell versteht und erzeugt und wofür es da ist (Modellkatalog)
            let normalized = crate::engines::normalize_model(engine, &model);
            let info = infos
                .get(&format!("{}/{normalized}", engine.as_str()))
                .cloned()
                .unwrap_or_default();
            json!({ "engine": engine.as_str(), "model": model, "id": format!("{}/{model}", engine.as_str()), "nodes": nodes, "mb": mb, "uncensored": uncensored,
                    "input": info.input, "output": info.output, "purpose": info.purpose(crate::i18n::Lang::current()) })
        })
        .collect();
    ok(list)
}

// Modellkatalog (Administratoren)

async fn model_catalog(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> ApiResult {
    ok(Service::new(&st.db, &actor).model_catalog(&st.sched)?)
}

async fn set_model_info(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Json(input): Json<crate::service::ModelInfoInput>,
) -> ApiResult {
    Service::new(&st.db, &actor).set_model_info(&st.sched, &input)?;
    done()
}

async fn detect_modalities(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> ApiResult {
    let found = Service::new(&st.db, &actor)
        .detect_modalities(&st.sched)
        .await?;
    ok(json!({ "detected": found }))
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

/// Seite des Audit-Logs: `q` sucht in Wer, Vorgang und Details, `match` nennt dazu Vorgänge
/// und Akteure mit Komma getrennt (die Oberfläche schickt die, deren Beschriftung passt).
#[derive(Deserialize)]
struct AuditQuery {
    limit: Option<u32>,
    offset: Option<u32>,
    q: Option<String>,
    #[serde(rename = "match")]
    codes: Option<String>,
}

#[derive(Deserialize)]
struct PruneInput {
    older_than_days: u32,
}

async fn audit(
    State(st): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<AuditQuery>,
) -> ApiResult {
    let search = q.q.as_deref().unwrap_or("").trim();
    let codes: Vec<String> = q
        .codes
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(String::from)
        .collect();
    ok(Service::new(&st.db, &actor).audit(
        search,
        &codes,
        q.limit.unwrap_or(100).min(10_000),
        q.offset.unwrap_or(0),
    )?)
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
    use crate::{
        auth::tests::{ORIGIN, SoftPasskey, totp_code},
        testkit::TestProxy,
    };

    #[test]
    fn login_names_are_never_empty() {
        // Ein leerer Name zählte unter dem Schlüssel, den Link und Passkey mitprüfen
        assert_eq!(login_name("  Mueller ").ok().as_deref(), Some("mueller"));
        assert!(login_name("").is_err());
        assert!(login_name("   ").is_err());
        assert!(login_name(&"x".repeat(MAX_USERNAME + 1)).is_err());
        assert!(login_name(&"x".repeat(MAX_USERNAME)).is_ok());
    }

    #[test]
    fn wait_times_are_rounded_up() {
        let de = |secs| Lang::DE.with(|| in_future(Duration::from_secs(secs)));
        assert_eq!(de(0), "einer Minute");
        assert_eq!(de(59), "einer Minute");
        assert_eq!(de(60), "1 Minute");
        assert_eq!(de(61), "2 Minuten");
        assert_eq!(de(3540), "59 Minuten");
        assert_eq!(de(3600), "1 Stunde");
        assert_eq!(de(3601), "2 Stunden");
        assert_eq!(de(6 * 3600), "6 Stunden");
        assert_eq!(de(30 * 3600), "2 Tagen");
    }

    #[test]
    fn client_address_only_from_trusted_proxies() {
        let ui = crate::config::UiConfig::default();
        let headers = |pairs: &[(&'static str, &str)]| {
            let mut h = HeaderMap::new();
            for (k, v) in pairs {
                h.insert(*k, v.parse().unwrap());
            }
            h
        };
        let local: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let remote: SocketAddr = "192.0.2.7:5000".parse().unwrap();
        // Der Reverse-Proxy hängt die Adresse rechts an; was links steht, hat der Client gesetzt
        let xff = headers(&[("x-forwarded-for", "10.9.9.9, 198.51.100.4 ")]);
        assert_eq!(client_ip(&ui, &xff, local), "198.51.100.4");
        assert_eq!(
            client_ip(&ui, &xff, remote),
            "192.0.2.7",
            "direkt: nichts glauben"
        );
        let real = headers(&[("x-forwarded-for", " , "), ("x-real-ip", " 198.51.100.5")]);
        assert_eq!(client_ip(&ui, &real, local), "198.51.100.5");
        assert_eq!(client_ip(&ui, &HeaderMap::new(), local), "127.0.0.1");
        // Ein Reverse-Proxy aus dem Container-Netz
        let docker = crate::config::UiConfig {
            trusted_proxies: vec!["192.0.2.0/24".into()],
            ..ui
        };
        assert_eq!(client_ip(&docker, &xff, remote), "198.51.100.4");
        let other: SocketAddr = "203.0.113.1:5000".parse().unwrap();
        assert_eq!(client_ip(&docker, &xff, other), "203.0.113.1");
    }

    #[test]
    fn session_cookie_is_found_among_others() {
        let mut h = HeaderMap::new();
        h.append(
            header::COOKIE,
            "theme=dark; omega_sessionx=nein".parse().unwrap(),
        );
        assert_eq!(cookie_token(&h), None);
        h.append(
            header::COOKIE,
            "a=1;  omega_session=abc ; b=2".parse().unwrap(),
        );
        assert_eq!(cookie_token(&h).as_deref(), Some("abc"));
    }

    // Abläufe über HTTP mit dem ganzen Router

    const MAIL: &str = "[mail]\nsmtp_server = \"127.0.0.1\"\nsmtp_port = 1\n\
                        encryption = \"none\"\nfrom = \"Omega <noreply@example.org>\"\n";

    /// Anfrage an die Verwaltungs-API, wie ein Skript mit Sitzungstoken
    async fn api(
        p: &TestProxy,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (status, _, value) = p
            .call(method, &format!("/omega/api{path}"), token, body)
            .await;
        (status, value)
    }

    #[tokio::test]
    async fn model_catalog_detects_and_takes_manual_settings() {
        let p = TestProxy::start("").await;
        let (admin, anna) = (
            p.session("admin", Role::Admin),
            p.session("anna", Role::User),
        );
        let (admin, anna) = (Some(admin.as_str()), Some(anna.as_str()));
        // Nur Administratoren pflegen den Katalog
        assert_eq!(
            api(&p, "GET", "/catalog", anna, None).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(&p, "POST", "/catalog/detect", anna, None).await.0,
            StatusCode::FORBIDDEN
        );
        let edit = json!({ "model": "ollama/qwen3:0.6b", "input": ["text"], "output": ["text"], "purposes": { "de": "x" } });
        assert_eq!(
            api(&p, "PUT", "/catalog", anna, Some(edit)).await.0,
            StatusCode::FORBIDDEN
        );

        // Erkennung: Ollama über /api/show; llama-server nur, solange das Modell geladen ist
        crate::modalities::detect(&p.state.sched, &p.state.db, false)
            .await
            .unwrap();
        assert!(p.engine.seen("/props").iter().all(|s| s.query.is_none()));
        let (status, list) = api(&p, "GET", "/catalog", admin, None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let find = |list: &Value, id: &str| {
            list.as_array()
                .unwrap()
                .iter()
                .find(|m| m["id"] == id)
                .cloned()
                .unwrap()
        };
        let qwen = find(&list, "ollama/qwen3:0.6b");
        assert_eq!(qwen["input"], json!(["text"]));
        assert_eq!(qwen["output"], json!(["text"]));
        assert_eq!(qwen["manual"], false);
        assert_eq!(qwen["detected"]["via"], "ollama");
        assert_eq!(qwen["detected"]["raw"], "completion, tools, thinking");
        let llama = find(&list, "llamacpp/smollm2-135m");
        assert_eq!(llama["input"], json!([]));
        assert!(llama["detected"].is_null());

        // Geladen meldet llama-server die Modalitäten
        let key = p.key("client", true);
        let (status, _, _) = p
            .call(
                "POST",
                "/llamacpp/v1/chat/completions",
                Some(&key),
                Some(json!({ "model": "smollm2-135m", "messages": [{ "role": "user", "content": "Hi" }] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        let (status, r) = api(&p, "POST", "/catalog/detect", admin, None).await;
        assert_eq!(status, StatusCode::OK, "{r}");
        let llama = find(
            &api(&p, "GET", "/catalog", admin, None).await.1,
            "llamacpp/smollm2-135m",
        );
        assert_eq!(llama["input"], json!(["text", "image"]));
        assert_eq!(llama["detected"]["raw"], "vision: true, audio: false");

        // Von Hand: Reihenfolge egal, Unbekanntes und Leeres abgelehnt, Zweck begrenzt
        let set = |body: Value| api(&p, "PUT", "/catalog", admin, Some(body));
        for bad in [
            json!({ "model": "ollama/qwen3:0.6b", "input": ["text", "smell"], "output": ["text"] }),
            json!({ "model": "ollama/qwen3:0.6b", "input": [], "output": ["text"] }),
            json!({ "model": "ollama/qwen3:0.6b", "input": ["text"], "output": null }),
            json!({ "model": "ollama/qwen3:0.6b", "input": null, "output": null, "purposes": { "de": "x".repeat(121) } }),
            json!({ "model": "ollama/qwen3:0.6b", "input": null, "output": null, "purposes": { "xx": "Zweck" } }),
        ] {
            assert_eq!(set(bad.clone()).await.0, StatusCode::BAD_REQUEST, "{bad}");
        }
        assert_eq!(
            set(json!({ "model": "ollama/gibt-es-nicht", "input": null, "output": null }))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let ok = set(
            json!({ "model": "ollama/qwen3:0.6b", "input": ["image", "text"], "output": ["text"],
                             "purposes": { "de": "  Übungen  ", "en": "Exercises" } }),
        )
        .await;
        assert_eq!(ok.0, StatusCode::NO_CONTENT, "{}", ok.1);
        assert!(audited(&p, "admin", "model.info"));

        // Alle sehen es in /models, Clients in /v1/models
        let (_, models) = api(&p, "GET", "/models", anna, None).await;
        let qwen = find(&models, "ollama/qwen3:0.6b");
        assert_eq!(qwen["input"], json!(["text", "image"]));
        assert_eq!(qwen["purpose"], "Übungen");
        let (_, _, v1) = p
            .call("GET", "/openai-api/v1/models", Some(&key), None)
            .await;
        let entry = v1["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == "ollama/qwen3:0.6b")
            .unwrap();
        assert_eq!(
            entry["architecture"]["input_modalities"],
            json!(["text", "image"])
        );
        assert_eq!(entry["description"], "Übungen");

        // Zurück auf die Erkennung; eine erneute Erkennung ändert dann auch die Angabe
        set(json!({ "model": "ollama/qwen3:0.6b", "input": null, "output": null, "purposes": { "de": "Übungen" } })).await;
        let qwen = find(
            &api(&p, "GET", "/catalog", admin, None).await.1,
            "ollama/qwen3:0.6b",
        );
        assert_eq!(
            (qwen["input"].clone(), qwen["manual"].clone()),
            (json!(["text"]), json!(false))
        );
    }

    /// Ein Browser: merkt sich das Sitzungs-Cookie und schickt es samt CSRF-Kopfzeile mit
    struct Browser<'a> {
        p: &'a TestProxy,
        cookie: Option<String>,
        csrf: bool,
        /// Clientadresse, wie sie der Reverse-Proxy in X-Forwarded-For meldet
        ip: Option<&'a str>,
    }

    impl<'a> Browser<'a> {
        fn new(p: &'a TestProxy) -> Self {
            Self {
                p,
                cookie: None,
                csrf: true,
                ip: None,
            }
        }

        fn from(p: &'a TestProxy, ip: &'a str) -> Self {
            Self {
                ip: Some(ip),
                ..Self::new(p)
            }
        }

        async fn send(
            &mut self,
            method: &str,
            path: &str,
            body: Option<Value>,
        ) -> (StatusCode, HeaderMap, Value) {
            let mut req = self.p.http.request(
                method.parse().unwrap(),
                format!("{}/omega/api{path}", self.p.url),
            );
            if let Some(c) = &self.cookie {
                req = req.header(header::COOKIE, format!("{COOKIE}={c}"));
                if self.csrf {
                    req = req.header("x-omega-csrf", "1");
                }
            }
            if let Some(ip) = self.ip {
                req = req.header("x-forwarded-for", ip);
            }
            if let Some(b) = body {
                req = req.json(&b);
            }
            let r = req.send().await.unwrap();
            let status = r.status();
            let headers = r.headers().clone();
            if let Some(set) = headers.get(header::SET_COOKIE) {
                let value = set.to_str().unwrap().split(';').next().unwrap();
                let value = value.strip_prefix("omega_session=").unwrap();
                self.cookie = (!value.is_empty()).then(|| value.to_string());
            }
            let bytes = r.bytes().await.unwrap();
            let value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
            (status, headers, value)
        }

        async fn call(
            &mut self,
            method: &str,
            path: &str,
            body: Option<Value>,
        ) -> (StatusCode, Value) {
            let (status, _, value) = self.send(method, path, body).await;
            (status, value)
        }
    }

    /// Mails an diese Adresse im Postausgang (Betreff, Text), auch solche mit Anmeldelink
    fn mails(p: &TestProxy, to: &str) -> Vec<(String, String)> {
        let conn = p.db().conn();
        let mut stmt = conn
            .prepare("SELECT subject, body FROM outbox WHERE to_addr = ?1 ORDER BY id")
            .unwrap();
        stmt.query_map([to], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Token aus dem Link der letzten Mail an diese Adresse, etwa nach `#/confirm/`
    fn token_from_mail(p: &TestProxy, to: &str, marker: &str) -> String {
        let (_, body) = mails(p, to)
            .into_iter()
            .rev()
            .find(|(_, body)| body.contains(marker))
            .unwrap_or_else(|| panic!("keine Mail mit {marker} an {to}"));
        let token: String = body
            .split(marker)
            .nth(1)
            .unwrap()
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        assert_eq!(token.len(), 64);
        token
    }

    /// Aktueller Zeitschritt der Authenticator-App. Kurz vor seinem Ende wird der nächste
    /// abgewartet, damit Test und Proxy beim folgenden Schritt im selben rechnen.
    async fn totp_step() -> i64 {
        loop {
            let now = crate::db::now();
            if now % 30 < 22 {
                return now / 30;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    fn audited(p: &TestProxy, actor: &str, action: &str) -> bool {
        p.db()
            .audit_log(1000)
            .unwrap()
            .iter()
            .any(|(_, a, act, _)| a == actor && act == action)
    }

    #[tokio::test]
    async fn password_login_cookie_csrf_and_logout() {
        let p = TestProxy::start("[auth]\nmethods = [\"password\"]\n").await;
        p.db()
            .set_password("system", "admin", "richtig-lang")
            .unwrap();
        let login = |name: &str, password: &str| json!({ "username": name, "password": password });

        let mut b = Browser::new(&p);
        let (status, wrong) = b
            .call("POST", "/login", Some(login("admin", "falsch")))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(b.cookie.is_none());
        assert!(audited(&p, "admin", "login.failed"));
        let (status, unknown) = b
            .call("POST", "/login", Some(login("niemand", "falsch")))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            unknown, wrong,
            "unbekannte Konten antworten wie falsche Passwörter"
        );
        let (status, _) = b.call("POST", "/login", Some(login("  ", "x"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Der Name wird wie beim Anlegen normalisiert
        let (status, headers, v) = b
            .send("POST", "/login", Some(login(" Admin ", "richtig-lang")))
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["user"]["username"], "admin");
        assert_eq!(v["enroll"], false);
        let cookie = headers[header::SET_COOKIE].to_str().unwrap();
        for attr in [
            "HttpOnly",
            "SameSite=Strict",
            "Path=/omega",
            "Max-Age=604800",
        ] {
            assert!(cookie.contains(attr), "{attr} fehlt: {cookie}");
        }
        assert!(
            !cookie.contains("Secure"),
            "unter http://localhost ohne Secure"
        );
        assert!(audited(&p, "admin", "login"));

        // Lesen geht mit dem Cookie allein, Ändern nur mit der Kopfzeile gegen CSRF
        let (status, me) = b.call("GET", "/me", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me["user"]["username"], "admin");
        assert_eq!(me["enrolling"], false);
        assert_eq!(me["has_password"], true);
        b.csrf = false;
        let (status, v) = b
            .call("POST", "/groups", Some(json!({ "name": "ohne" })))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        assert_eq!(
            b.call("POST", "/logout", None).await.0,
            StatusCode::FORBIDDEN
        );
        assert!(p.db().group_by_name("ohne").unwrap().is_none());
        b.csrf = true;
        let (status, _) = b
            .call("POST", "/groups", Some(json!({ "name": "mit" })))
            .await;
        assert_eq!(status, StatusCode::CREATED);

        // Ohne gültige Sitzung nichts; ein API-Key ist keine Sitzung
        assert_eq!(
            api(&p, "GET", "/me", None, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        let key = p.key("admin", false);
        for token in ["omega-session-unsinn", key.as_str()] {
            assert_eq!(
                api(&p, "GET", "/me", Some(token), None).await.0,
                StatusCode::UNAUTHORIZED
            );
        }
        // Unbekannte Endpunkte: 404, auch ohne Anmeldung
        assert_eq!(
            api(&p, "GET", "/gibtsnicht", None, None).await.0,
            StatusCode::NOT_FOUND
        );

        // Abmelden löscht das Cookie und widerruft die Sitzung; andere Sitzungen bleiben
        let other = p.session("admin", Role::Admin);
        let old = b.cookie.clone();
        let (status, headers, _) = b.send("POST", "/logout", None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        assert!(b.cookie.is_none());
        b.cookie = old;
        assert_eq!(b.call("GET", "/me", None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            api(&p, "GET", "/me", Some(&other), None).await.0,
            StatusCode::OK
        );

        // Hinter https immer Secure, und die Dauer aus ui.session_days
        let p = TestProxy::start(
            "[ui]\npublic_url = \"https://ai.example.org\"\nsession_days = 2\n\
             [auth]\nmethods = [\"password\"]\n",
        )
        .await;
        p.db()
            .set_password("system", "admin", "richtig-lang")
            .unwrap();
        let (status, headers, _) = Browser::new(&p)
            .send("POST", "/login", Some(login("admin", "richtig-lang")))
            .await;
        assert_eq!(status, StatusCode::OK);
        let cookie = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(
            cookie.contains("; Secure") && cookie.contains("Max-Age=172800"),
            "{cookie}"
        );
    }

    #[tokio::test]
    async fn local_registration_confirms_by_mail_and_requires_enrollment() {
        let p = TestProxy::start(&format!(
            "[auth]\nmethods = [\"passkey\", \"totp\"]\nregistration = \"local\"\n\
             verify_email = true\nmin_password_length = 10\n{MAIL}"
        ))
        .await;
        let register = |name: &str, email: &str, password: &str| json!({ "username": name, "email": email, "password": password });
        let mut s = Browser::new(&p);
        let (status, v) = s.call("GET", "/login", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["setup"], true, "erst muss sich first_admin registrieren");
        assert_eq!(v["verify_email"], true);
        assert_eq!(v["registration"], "local");
        assert_eq!(v["min_password_length"], 10);
        assert_eq!(v["methods"], json!(["passkey", "totp"]));

        let anna = register("anna", "anna@example.org", "lang-genug-1");
        assert_eq!(
            s.call("POST", "/login/register", Some(anna.clone()))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        for bad in [
            register("admin", "admin@example.org", "kurz"),
            register("Admin!", "admin@example.org", "lang-genug-1"),
            register("admin", "keine-adresse", "lang-genug-1"),
            register("", "admin@example.org", "lang-genug-1"),
        ] {
            let (status, v) = s.call("POST", "/login/register", Some(bad.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {v}");
        }
        assert!(mails(&p, "admin@example.org").is_empty());
        let (status, v) = s
            .call(
                "POST",
                "/login/register",
                Some(register("admin", "admin@example.org", "lang-genug-1")),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v, json!({ "confirm": true }));
        assert!(s.cookie.is_none(), "noch keine Sitzung");
        let token = token_from_mail(&p, "admin@example.org", "#/confirm/");
        let admin = p.db().user_by_name("admin").unwrap().unwrap();
        assert!(!p.db().has_password(&admin).unwrap(), "erst mit dem Link");

        let confirm = |token: &str, password: &str| json!({ "token": token, "password": password });
        let (status, _) = s
            .call(
                "POST",
                "/login/confirm",
                Some(confirm(&token, "falsch-falsch")),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "falsches Passwort");
        let (status, _) = s
            .call(
                "POST",
                "/login/confirm",
                Some(confirm("unsinn", "lang-genug-1")),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "unbekannter Link");
        let (status, headers, v) = s
            .send(
                "POST",
                "/login/confirm",
                Some(confirm(&token, "lang-genug-1")),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["enroll"], true);
        let cookie = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(
            cookie.contains("Max-Age=3600"),
            "Einrichten ist befristet: {cookie}"
        );
        let (status, _) = Browser::new(&p)
            .call(
                "POST",
                "/login/confirm",
                Some(confirm(&token, "lang-genug-1")),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "jeder Link nur einmal");
        assert_eq!(
            Browser::new(&p).call("GET", "/login", None).await.1["setup"],
            false
        );

        // Bei der Registrierung geht nur das Einrichten der Anmeldung
        for path in ["/keys", "/users", "/groups", "/sessions"] {
            let (status, v) = s.call("GET", path, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
            assert_eq!(v["enroll"], true, "{path}");
        }
        let (status, me) = s.call("GET", "/me", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me["enrolling"], true);
        let (status, methods) = s.call("GET", "/me/auth", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            methods,
            json!({ "totp": false, "passkeys": [], "recovery_codes": 0 })
        );
        assert_eq!(
            s.call("POST", "/me/enroll/finish", None).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            s.call("POST", "/me/recovery-codes", None).await.0,
            StatusCode::BAD_REQUEST
        );

        let (status, setup) = s.call("POST", "/me/totp", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            setup["uri"]
                .as_str()
                .unwrap()
                .starts_with("otpauth://totp/")
        );
        assert!(setup["qr_svg"].as_str().unwrap().contains("<svg"));
        let secret = setup["secret"].as_str().unwrap().to_string();
        let code = |step: i64| json!({ "code": totp_code(&secret, step) });
        let (status, _) = s
            .call(
                "POST",
                "/me/totp/confirm",
                Some(json!({ "code": "000000" })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Bestätigt mit dem vorigen Schritt, damit die nächsten beiden Codes frei sind
        let step = totp_step().await;
        assert_eq!(
            s.call("POST", "/me/totp/confirm", Some(code(step - 1)))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        let (status, v) = s.call("POST", "/me/enroll/finish", None).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "erst mit Wiederherstellungscodes: {v}"
        );
        let (status, v) = s.call("POST", "/me/recovery-codes", None).await;
        assert_eq!(status, StatusCode::OK);
        let codes: Vec<String> = serde_json::from_value(v["codes"].clone()).unwrap();
        assert_eq!(codes.len(), crate::auth::RECOVERY_CODES);
        let before = mails(&p, "admin@example.org").len();
        assert_eq!(before, 1, "beim Einrichten keine Hinweise einzeln");
        let (status, headers, _) = s.send("POST", "/me/enroll/finish", None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=604800")
        );
        assert_eq!(s.call("GET", "/keys", None).await.0, StatusCode::OK);
        assert_eq!(s.call("GET", "/me", None).await.1["enrolling"], false);
        assert_eq!(
            mails(&p, "admin@example.org").len(),
            2,
            "Mail zur abgeschlossenen Registrierung"
        );
        assert_eq!(
            s.call("POST", "/logout", None).await.0,
            StatusCode::NO_CONTENT
        );

        // Eingerichtet: Das Passwort allein reicht nicht mehr, und die Antwort verrät das nicht
        let mut a = Browser::new(&p);
        let password = |name: &str| json!({ "username": name, "password": "lang-genug-1" });
        let (status, refused) = a.call("POST", "/login", Some(password("admin"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, unknown) = a.call("POST", "/login", Some(password("niemand"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(refused, unknown);

        // App und Passwort; der Code ist verbraucht, auch wenn das Passwort falsch war
        let totp = |code: String, password: &str| json!({ "username": "admin", "password": password, "code": code });
        let (status, _) = a
            .call(
                "POST",
                "/login/totp",
                Some(totp("123456".into(), "lang-genug-1")),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = a
            .call(
                "POST",
                "/login/totp",
                Some(totp(totp_code(&secret, step), "falsch")),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = a
            .call(
                "POST",
                "/login/totp",
                Some(totp(totp_code(&secret, step), "lang-genug-1")),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "derselbe Code nur einmal");
        let (status, v) = a
            .call(
                "POST",
                "/login/totp",
                Some(totp(totp_code(&secret, step + 1), "lang-genug-1")),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["enroll"], false);
        assert!(a.cookie.is_some());
        assert_eq!(a.call("GET", "/keys", None).await.0, StatusCode::OK);

        // Wiederherstellungscodes, jeder nur einmal, auch in anderer Schreibweise
        let recovery = |code: &str| json!({ "username": "admin", "code": code });
        let mut r = Browser::new(&p);
        assert_eq!(
            r.call("POST", "/login/recovery", Some(recovery("AAAA-BBBB-CCCC")))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let (status, v) = r
            .call(
                "POST",
                "/login/recovery",
                Some(recovery(&codes[0].to_lowercase())),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["enroll"], false, "es bleiben genug Codes");
        assert_eq!(
            r.call("POST", "/login/recovery", Some(recovery(&codes[0])))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(r.call("GET", "/me/auth", None).await.1["recovery_codes"], 9);
        // Anmeldelinks gibt es hier nicht
        assert_eq!(
            r.call("POST", "/login/magic", Some(json!({ "username": "admin" })))
                .await
                .0,
            StatusCode::FORBIDDEN
        );

        // Danach dürfen sich andere registrieren
        assert_eq!(
            Browser::new(&p)
                .call("POST", "/login/register", Some(anna))
                .await
                .1,
            json!({ "confirm": true })
        );
        assert_eq!(mails(&p, "anna@example.org").len(), 1);
    }

    #[tokio::test]
    async fn registration_without_mail_and_with_password_login() {
        let p = TestProxy::start(
            "[auth]\nmethods = [\"passkey\", \"totp\", \"password\"]\n\
             registration = \"local\"\ntotp_password = false\n",
        )
        .await;
        // first_admin hat sich hier nicht registriert, aber ein Passwort
        p.db()
            .set_password("system", "admin", "admin-passwort")
            .unwrap();
        let dora =
            json!({ "username": "dora", "email": "dora@example.org", "password": "dora-passwort" });
        let mut c = Browser::new(&p);
        let (status, v) = c.call("POST", "/login/register", Some(dora.clone())).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(
            v["enroll"], false,
            "mit Passwort-Anmeldung ist nichts einzurichten"
        );
        assert!(c.cookie.is_some());
        let (status, me) = c.call("GET", "/me", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me["has_password"], true);
        assert_eq!(me["user"]["role"], "user");
        assert_eq!(
            mails(&p, "dora@example.org").len(),
            1,
            "Mail zur Registrierung"
        );
        // Name und Adresse sind vergeben
        let (status, _) = Browser::new(&p)
            .call("POST", "/login/register", Some(dora))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let other = json!({ "username": "dora2", "email": "DORA@example.org", "password": "dora-passwort" });
        assert_eq!(
            Browser::new(&p)
                .call("POST", "/login/register", Some(other))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let (status, _) = Browser::new(&p)
            .call(
                "POST",
                "/login/confirm",
                Some(json!({ "token": "x", "password": "y" })),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            c.call("POST", "/me/recovery-codes", None).await.0,
            StatusCode::BAD_REQUEST,
            "erst App oder Passkey"
        );

        // App ohne Passwort (auth.totp_password = false)
        let (_, setup) = c.call("POST", "/me/totp", None).await;
        let secret = setup["secret"].as_str().unwrap().to_string();
        let step = totp_step().await;
        let (status, _) = c
            .call(
                "POST",
                "/me/totp/confirm",
                Some(json!({ "code": totp_code(&secret, step - 1) })),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            mails(&p, "dora@example.org").len(),
            2,
            "Hinweis auf die neue App"
        );
        assert_eq!(
            c.call("POST", "/me/totp", None).await.0,
            StatusCode::BAD_REQUEST,
            "schon eingerichtet"
        );
        let mut t = Browser::new(&p);
        let (status, _) = t
            .call(
                "POST",
                "/login/totp",
                Some(json!({ "username": "dora", "code": totp_code(&secret, step) })),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = Browser::new(&p)
            .call(
                "POST",
                "/login/totp",
                Some(json!({ "username": "dora", "code": "000000" })),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Mit erlaubtem Passwort geht es trotz App
        let mut pw = Browser::new(&p);
        let (status, _) = pw
            .call(
                "POST",
                "/login",
                Some(json!({ "username": "dora", "password": "dora-passwort" })),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        // App entfernen beendet die anderen Sitzungen
        assert_eq!(
            c.call("DELETE", "/me/totp", None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(t.call("GET", "/me", None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            pw.call("GET", "/me", None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(c.call("GET", "/me/auth", None).await.1["totp"], false);
        assert_eq!(
            mails(&p, "dora@example.org").len(),
            3,
            "Hinweis auf die entfernte App"
        );
        assert_eq!(
            c.call("DELETE", "/me/totp", None).await.0,
            StatusCode::NO_CONTENT,
            "auch ohne App"
        );
        assert_eq!(mails(&p, "dora@example.org").len(), 3);
    }

    #[tokio::test]
    async fn methods_not_offered_are_refused() {
        let pk = json!({ "username": "admin" });
        let p = TestProxy::start("[auth]\nregistration = \"none\"\n").await;
        let register =
            json!({ "username": "emil", "email": "emil@example.org", "password": "emil-passwort" });
        assert_eq!(
            api(&p, "POST", "/login/register", None, Some(register))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let confirm = json!({ "token": "x", "password": "y" });
        assert_eq!(
            api(&p, "POST", "/login/confirm", None, Some(confirm))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(api(&p, "GET", "/login", None, None).await.1["setup"], false);
        let magic = json!({ "username": "admin" });
        assert_eq!(
            api(&p, "POST", "/login/magic", None, Some(magic.clone()))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let finish = json!({ "token": "x" });
        assert_eq!(
            api(&p, "POST", "/login/magic/finish", None, Some(finish))
                .await
                .0,
            StatusCode::FORBIDDEN
        );

        let p = TestProxy::start("[auth]\nmethods = [\"passkey\", \"password\"]\n").await;
        let admin = p.session("admin", Role::Admin);
        let totp = json!({ "username": "admin", "code": "123456" });
        assert_eq!(
            api(&p, "POST", "/login/totp", None, Some(totp)).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(&p, "POST", "/me/totp", Some(&admin), None).await.0,
            StatusCode::FORBIDDEN
        );

        let p = TestProxy::start("[auth]\nmethods = [\"totp\", \"password\"]\n").await;
        let admin = p.session("admin", Role::Admin);
        assert_eq!(
            api(&p, "POST", "/login/passkey/start", None, Some(pk.clone()))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let finish = json!({ "id": "x", "credential": {} });
        let (status, _) = api(&p, "POST", "/login/passkey/finish", None, Some(finish)).await;
        assert!(matches!(status.as_u16(), 403 | 422), "{status}");
        let name = json!({ "name": "Laptop" });
        assert_eq!(
            api(&p, "POST", "/me/passkeys/start", Some(&admin), Some(name))
                .await
                .0,
            StatusCode::FORBIDDEN
        );

        let p = TestProxy::start("[auth]\nmethods = [\"password\"]\n").await;
        let admin = p.session("admin", Role::Admin);
        let recovery = json!({ "username": "admin", "code": "x" });
        assert_eq!(
            api(&p, "POST", "/login/recovery", None, Some(recovery))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(&p, "POST", "/me/totp", Some(&admin), None).await.0,
            StatusCode::FORBIDDEN
        );
        // Ohne zweiten Faktor gibt es nichts einzurichten
        p.db()
            .set_password("system", "admin", "admin-passwort")
            .unwrap();
        let (status, v) = api(
            &p,
            "POST",
            "/login",
            None,
            Some(json!({ "username": "admin", "password": "admin-passwort" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["enroll"], false);
    }

    #[tokio::test]
    async fn passkeys_over_the_api() {
        let p = TestProxy::start("").await;
        let admin = p.session("admin", Role::Admin);
        let admin = Some(admin.as_str());
        let mut key = SoftPasskey::new(ORIGIN, 21);
        let start = |name: &str| json!({ "name": name });

        assert_eq!(
            api(&p, "POST", "/me/passkeys/start", admin, Some(start("  ")))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let (status, reg) = api(
            &p,
            "POST",
            "/me/passkeys/start",
            admin,
            Some(start("Laptop")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reg["options"]["publicKey"]["rp"]["id"], "localhost");
        let finish = |id: &Value, credential: Value| json!({ "id": id, "credential": credential });
        let wrong = finish(&json!("abgelaufen"), key.create(&reg["options"]));
        assert_eq!(
            api(&p, "POST", "/me/passkeys/finish", admin, Some(wrong))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let mut evil = SoftPasskey::new("http://evil.example.org", 22);
        let foreign = finish(&reg["id"], evil.create(&reg["options"]));
        assert_eq!(
            api(&p, "POST", "/me/passkeys/finish", admin, Some(foreign))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let (_, reg) = api(
            &p,
            "POST",
            "/me/passkeys/start",
            admin,
            Some(start("Laptop")),
        )
        .await;
        let good = finish(&reg["id"], key.create(&reg["options"]));
        assert_eq!(
            api(&p, "POST", "/me/passkeys/finish", admin, Some(good.clone()))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            api(&p, "POST", "/me/passkeys/finish", admin, Some(good))
                .await
                .0,
            StatusCode::BAD_REQUEST,
            "nur einmal"
        );
        let (_, methods) = api(&p, "GET", "/me/auth", admin, None).await;
        assert_eq!(methods["passkeys"][0]["name"], "Laptop");
        assert_eq!(methods["passkeys"].as_array().unwrap().len(), 1);

        // Anmeldung mit Passkey; ohne Wiederherstellungscodes geht es erst ans Einrichten
        let user = |name: &str| json!({ "username": name });
        let mut b = Browser::new(&p);
        assert_eq!(
            b.call("POST", "/login/passkey/start", Some(user("niemand")))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let (status, opts) = b
            .call("POST", "/login/passkey/start", Some(user("admin")))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            opts["options"]["publicKey"]["allowCredentials"][0]["id"],
            json!(crate::auth::tests::b64u(&key.cred_id))
        );
        let tampered = finish(&opts["id"], key.get(&opts["options"], true));
        assert_eq!(
            b.call("POST", "/login/passkey/finish", Some(tampered))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let again = finish(&opts["id"], key.get(&opts["options"], false));
        assert_eq!(
            b.call("POST", "/login/passkey/finish", Some(again)).await.0,
            StatusCode::UNAUTHORIZED,
            "Challenge verbraucht"
        );
        let (_, opts) = b
            .call("POST", "/login/passkey/start", Some(user("admin")))
            .await;
        let (status, v) = b
            .call(
                "POST",
                "/login/passkey/finish",
                Some(finish(&opts["id"], key.get(&opts["options"], false))),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["enroll"], true, "ohne Wiederherstellungscodes");
        assert_eq!(b.call("GET", "/keys", None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(
            b.call("POST", "/me/recovery-codes", None).await.0,
            StatusCode::OK
        );
        assert_eq!(
            b.call("POST", "/me/enroll/finish", None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(b.call("GET", "/keys", None).await.0, StatusCode::OK);
        let (_, methods) = b.call("GET", "/me/auth", None).await;
        assert!(methods["passkeys"][0]["last_used_at"].is_i64());
        let mut b = Browser::new(&p);
        let (_, opts) = b
            .call("POST", "/login/passkey/start", Some(user("admin")))
            .await;
        let (status, v) = b
            .call(
                "POST",
                "/login/passkey/finish",
                Some(finish(&opts["id"], key.get(&opts["options"], false))),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["enroll"], false);

        // Ein uncensored Key braucht bei Lecturern die Bestätigung mit dem Passkey
        let grant = json!({ "uncensored": true });
        assert_eq!(
            api(
                &p,
                "PUT",
                "/uncensored/lecturers/dozent",
                admin,
                Some(grant.clone())
            )
            .await
            .0,
            StatusCode::BAD_REQUEST,
            "noch kein Konto"
        );
        let dozent = p.session("dozent", Role::Lecturer);
        let dozent = Some(dozent.as_str());
        assert_eq!(
            api(
                &p,
                "PUT",
                "/uncensored/lecturers/dozent",
                dozent,
                Some(grant.clone())
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(
                &p,
                "PUT",
                "/uncensored/lecturers/dozent",
                admin,
                Some(grant)
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        let unc = |confirm: Value| json!({ "name": "pentest", "uncensored": true, "purpose": "Übung zu Prompt Injection", "confirm": confirm });
        assert_eq!(
            api(&p, "POST", "/keys", dozent, Some(unc(Value::Null)))
                .await
                .0,
            StatusCode::BAD_REQUEST,
            "erst einrichten"
        );
        assert_eq!(
            api(&p, "POST", "/me/confirm/passkey", dozent, None).await.0,
            StatusCode::BAD_REQUEST
        );
        let mut dkey = SoftPasskey::new(ORIGIN, 23);
        let (_, reg) = api(
            &p,
            "POST",
            "/me/passkeys/start",
            dozent,
            Some(start("Handy")),
        )
        .await;
        let cred = finish(&reg["id"], dkey.create(&reg["options"]));
        assert_eq!(
            api(&p, "POST", "/me/passkeys/finish", dozent, Some(cred))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            api(&p, "POST", "/keys", dozent, Some(unc(Value::Null)))
                .await
                .0,
            StatusCode::FORBIDDEN,
            "ohne Bestätigung"
        );
        let (status, _) = api(&p, "POST", "/keys", dozent, Some(unc(json!("unsinn")))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, ch) = api(&p, "POST", "/me/confirm/passkey", dozent, None).await;
        assert_eq!(status, StatusCode::OK);
        let bad = finish(&ch["id"], dkey.get(&ch["options"], true));
        assert_eq!(
            api(&p, "POST", "/keys", dozent, Some(unc(bad))).await.0,
            StatusCode::BAD_REQUEST
        );
        assert!(audited(&p, "dozent", "confirm.failed"));
        // Der Passkey einer anderen Person bestätigt nichts
        let (_, ch) = api(&p, "POST", "/me/confirm/passkey", dozent, None).await;
        let foreign = finish(&ch["id"], key.get(&ch["options"], false));
        assert_eq!(
            api(&p, "POST", "/keys", dozent, Some(unc(foreign))).await.0,
            StatusCode::BAD_REQUEST
        );
        let (_, ch) = api(&p, "POST", "/me/confirm/passkey", dozent, None).await;
        let ok = finish(&ch["id"], dkey.get(&ch["options"], false));
        let (status, v) = api(&p, "POST", "/keys", dozent, Some(unc(ok))).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");

        // Entfernen: nur eigene, und die anderen Sitzungen enden
        let (_, methods) = api(&p, "GET", "/me/auth", dozent, None).await;
        let pid = methods["passkeys"][0]["id"].as_i64().unwrap();
        let second = p.session("dozent", Role::Lecturer);
        assert_eq!(
            api(&p, "DELETE", "/me/passkeys/99999", dozent, None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            api(&p, "DELETE", &format!("/me/passkeys/{pid}"), admin, None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            api(&p, "DELETE", &format!("/me/passkeys/{pid}"), dozent, None)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            api(&p, "GET", "/me", Some(&second), None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(api(&p, "GET", "/me", dozent, None).await.0, StatusCode::OK);
        assert_eq!(
            api(&p, "POST", "/me/confirm/passkey", dozent, None).await.0,
            StatusCode::BAD_REQUEST
        );

        // Zurücksetzen durch Administratoren: Passkeys weg, Sitzungen beendet, Hinweis per Mail
        p.db()
            .create_user("system", "bert", Some("bert@example.org"), Role::User)
            .unwrap();
        let bert = p.session("bert", Role::User);
        let mut bkey = SoftPasskey::new(ORIGIN, 24);
        let (_, reg) = api(
            &p,
            "POST",
            "/me/passkeys/start",
            Some(&bert),
            Some(start("Handy")),
        )
        .await;
        let cred = finish(&reg["id"], bkey.create(&reg["options"]));
        assert_eq!(
            api(&p, "POST", "/me/passkeys/finish", Some(&bert), Some(cred))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        let mails_before = mails(&p, "bert@example.org").len();
        assert_eq!(
            api(&p, "DELETE", "/users/admin/auth", Some(&bert), None)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(&p, "DELETE", "/users/niemand/auth", admin, None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            api(&p, "DELETE", "/users/bert/auth", admin, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            api(&p, "GET", "/me", Some(&bert), None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(mails(&p, "bert@example.org").len(), mails_before + 1);
        assert_eq!(
            api(&p, "POST", "/login/passkey/start", None, Some(user("bert")))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert!(audited(&p, "admin", "auth.reset"));
    }

    #[tokio::test]
    async fn magic_link_is_sent_once_and_works_once() {
        let p = TestProxy::start(&format!("[auth]\nmethods = [\"magic_link\"]\n{MAIL}")).await;
        p.db()
            .create_user("system", "anna", Some("anna@example.org"), Role::User)
            .unwrap();
        let admin = p.session("admin", Role::Admin);
        let anna = json!({ "username": "anna" });
        assert_eq!(
            api(&p, "POST", "/login/magic", None, Some(anna.clone()))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(mails(&p, "anna@example.org").len(), 1);
        // Gleich danach kein zweiter Link; unbekannte Konten antworten gleich
        assert_eq!(
            api(&p, "POST", "/login/magic", None, Some(anna)).await.0,
            StatusCode::NO_CONTENT
        );
        let nobody = json!({ "username": "niemand" });
        assert_eq!(
            api(&p, "POST", "/login/magic", None, Some(nobody)).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(mails(&p, "anna@example.org").len(), 1);
        // Im Postausgang der Verwaltung steht der Link nicht
        let (status, outbox) = api(&p, "GET", "/outbox", Some(&admin), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(outbox[0]["to"], "anna@example.org");
        assert_eq!(outbox[0]["body"], "");

        let token = token_from_mail(&p, "anna@example.org", "#/magic/");
        let finish = |token: &str| json!({ "token": token });
        assert_eq!(
            api(
                &p,
                "POST",
                "/login/magic/finish",
                None,
                Some(finish("falsch"))
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        let mut b = Browser::new(&p);
        let (status, v) = b
            .call("POST", "/login/magic/finish", Some(finish(&token)))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["user"]["username"], "anna");
        assert_eq!(v["enroll"], false);
        assert_eq!(b.call("GET", "/me", None).await.0, StatusCode::OK);
        assert_eq!(
            api(
                &p,
                "POST",
                "/login/magic/finish",
                None,
                Some(finish(&token))
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED,
            "nur einmal"
        );

        // Je Clientadresse nur eine begrenzte Zahl von Links
        let mut c = Browser::from(&p, "198.51.100.20");
        for _ in 0..60 {
            assert_eq!(
                c.call("POST", "/login/magic", Some(json!({ "username": "anna" })))
                    .await
                    .0,
                StatusCode::NO_CONTENT
            );
        }
        let (status, headers, _) = c
            .send("POST", "/login/magic", Some(json!({ "username": "anna" })))
            .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(headers.contains_key(header::RETRY_AFTER));
        // Das sperrt aber keine Anmeldungen von dort
        let (status, _) = c
            .call("POST", "/login/magic/finish", Some(finish("falsch")))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn failed_sign_ins_are_throttled_per_account_and_address() {
        let p = TestProxy::start("").await;
        p.user("anna", Role::User);
        let totp = |name: &str| json!({ "username": name, "password": "x", "code": "000000" });
        let mut a = Browser::from(&p, "203.0.113.1");
        let mut statuses = Vec::new();
        for _ in 0..7 {
            statuses.push(
                a.call("POST", "/login/totp", Some(totp("admin")))
                    .await
                    .0
                    .as_u16(),
            );
        }
        assert_eq!(statuses, [401, 401, 401, 401, 401, 429, 429]);
        let (_, headers, _) = a.send("POST", "/login/totp", Some(totp("admin"))).await;
        let retry: u64 = headers[header::RETRY_AFTER]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((1..=3600).contains(&retry), "{retry}");
        // Die Sperre gilt dem Konto, auch von anderswo; andere Konten bleiben frei
        let mut b = Browser::from(&p, "203.0.113.2");
        assert_eq!(
            b.call("POST", "/login/totp", Some(totp("admin"))).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            b.call(
                "POST",
                "/login/recovery",
                Some(json!({ "username": "admin", "code": "x" }))
            )
            .await
            .0,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            a.call("POST", "/login/totp", Some(totp("anna"))).await.0,
            StatusCode::UNAUTHORIZED
        );
        // Ein Passkey lässt sich nicht raten: dafür gilt die Sperre des Kontos nicht
        let pk = json!({ "username": "admin" });
        assert_eq!(
            b.call("POST", "/login/passkey/start", Some(pk.clone()))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );

        // Über viele Namen verteilt sperrt die Adresse
        let mut c = Browser::from(&p, "203.0.113.3");
        let mut statuses = Vec::new();
        for i in 0..27 {
            let body = json!({ "username": format!("name{i}"), "code": "x" });
            statuses.push(
                c.call("POST", "/login/recovery", Some(body))
                    .await
                    .0
                    .as_u16(),
            );
        }
        assert!(statuses[..25].iter().all(|s| *s == 401), "{statuses:?}");
        assert!(statuses[25..].iter().all(|s| *s == 429), "{statuses:?}");
        for (path, body) in [
            ("/login/passkey/start", pk.clone()),
            ("/login/totp", totp("anna")),
            (
                "/login/passkey/finish",
                json!({ "id": "x", "credential": {} }),
            ),
        ] {
            let (status, v) = c.call("POST", path, Some(body)).await;
            assert!(matches!(status.as_u16(), 429 | 422), "{path}: {status} {v}");
        }
        // Gezählt wird der Eintrag des Reverse-Proxys, nicht was der Client davor schreibt
        let mut spoofed = Browser::from(&p, "203.0.113.3, 203.0.113.4");
        assert_eq!(
            spoofed
                .call("POST", "/login/totp", Some(totp("anna")))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let mut behind = Browser::from(&p, "203.0.113.4, 203.0.113.3");
        assert_eq!(
            behind
                .call("POST", "/login/totp", Some(totp("anna")))
                .await
                .0,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn admin_only_endpoints_refuse_users_and_lecturers() {
        let p = TestProxy::start("").await;
        let admin = p.session("admin", Role::Admin);
        let anna = p.session("anna", Role::User);
        let dozent = p.session("dozent", Role::Lecturer);
        let admin_only: Vec<(&str, &str, Option<Value>)> = vec![
            ("GET", "/users", None),
            (
                "POST",
                "/users",
                Some(json!({ "username": "neu", "role": "user" })),
            ),
            ("PATCH", "/users/anna", Some(json!({ "blocked": true }))),
            (
                "POST",
                "/users/admin/password",
                Some(json!({ "password": "neues-passwort" })),
            ),
            ("DELETE", "/users/anna/auth", None),
            ("GET", "/audit", None),
            ("GET", "/status", None),
            ("GET", "/outbox", None),
            ("GET", "/usage/daily", None),
            ("GET", "/usage/top", None),
            ("GET", "/usage/wait", None),
            ("GET", "/usage/hourly", None),
            ("GET", "/usage/models", None),
            ("GET", "/usage/months", None),
            ("GET", "/usage/months/2001-01", None),
            (
                "POST",
                "/usage/prune",
                Some(json!({ "older_than_days": 30 })),
            ),
            ("GET", "/gdpr/anna", None),
            ("GET", "/gdpr/anna/report", None),
            ("POST", "/gdpr/anna/delete", Some(json!({ "confirm": "x" }))),
            ("POST", "/nodes/n1/pool", Some(json!({ "in_pool": false }))),
            ("GET", "/uncensored", None),
            (
                "PUT",
                "/uncensored/models",
                Some(json!({ "model": "ollama/qwen3:0.6b", "uncensored": true })),
            ),
            (
                "PUT",
                "/uncensored/lecturers/dozent",
                Some(json!({ "uncensored": true })),
            ),
            (
                "POST",
                "/schedule",
                Some(json!({ "kind": "window", "models": ["ollama/qwen3:0.6b"] })),
            ),
        ];
        for (method, path, body) in &admin_only {
            for token in [&anna, &dozent] {
                let (status, v) = api(&p, method, path, Some(token), body.clone()).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {v}");
            }
        }
        assert!(!p.db().user_by_name("anna").unwrap().unwrap().blocked);
        assert!(p.db().user_by_name("neu").unwrap().is_none());

        let admin = Some(admin.as_str());
        for path in [
            "/users",
            "/audit?limit=5",
            "/status",
            "/outbox",
            "/usage/daily?days=3",
            "/usage/top?days=3&limit=3",
            "/usage/wait",
            "/usage/hourly",
            "/usage/models",
            "/usage/months",
            "/gdpr/anna",
            "/uncensored",
            "/sessions",
        ] {
            let (status, v) = api(&p, "GET", path, admin, None).await;
            assert_eq!(status, StatusCode::OK, "{path}: {v}");
        }
        assert_eq!(
            api(&p, "GET", "/usage/months", admin, None).await.1,
            json!([])
        );
        let (status, nodes) = api(&p, "GET", "/status", admin, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(nodes["nodes"][0]["name"], "n1");
        assert!(nodes["nodes"][0]["engines"].is_array());
        let (status, headers, report) = p
            .call("GET", "/omega/api/gdpr/anna/report", admin, None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        assert!(
            headers[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("default-src 'none'")
        );
        assert!(report.as_str().unwrap().contains("anna"));
        for (method, path, body) in [
            ("GET", "/usage/months/2001-01", None),
            ("GET", "/usage/months/kein-monat", None),
            ("GET", "/gdpr/niemand", None),
            ("GET", "/gdpr/niemand/report", None),
            (
                "POST",
                "/gdpr/niemand/delete",
                Some(json!({ "confirm": "x" })),
            ),
            ("DELETE", "/users/niemand/auth", None),
            ("PATCH", "/users/niemand", Some(json!({ "role": "user" }))),
            (
                "POST",
                "/users/niemand/password",
                Some(json!({ "password": "neues-passwort" })),
            ),
            ("DELETE", "/sessions/99999", None),
            ("GET", "/gibtsnicht", None),
        ] {
            let (status, v) = api(&p, method, path, admin, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {v}");
        }
        // Löschen nach DSGVO: nur mit dem Bestätigungswort, nie Administratoren
        let wrong = json!({ "confirm": "falsch" });
        assert_eq!(
            api(&p, "POST", "/gdpr/anna/delete", admin, Some(wrong))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let (status, _) = api(
            &p,
            "POST",
            "/gdpr/admin/delete",
            admin,
            Some(json!({ "confirm": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(p.db().user_by_name("anna").unwrap().is_some());
        // Rechner aus dem Pool nehmen und zurück
        let out = json!({ "in_pool": false, "reason": "Wartung" });
        let (status, v) = api(&p, "POST", "/nodes/n1/pool", admin, Some(out.clone())).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v, json!({ "node": "n1", "in_pool": false }));
        assert_eq!(
            api(&p, "POST", "/nodes/n9/pool", admin, Some(out)).await.0,
            StatusCode::NOT_FOUND
        );
        let back = json!({ "in_pool": true });
        assert_eq!(
            api(&p, "POST", "/nodes/n1/pool", admin, Some(back)).await.0,
            StatusCode::OK
        );
        let (status, v) = api(
            &p,
            "POST",
            "/usage/prune",
            admin,
            Some(json!({ "older_than_days": 30 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["deleted"], 0);

        // Ohne Anmeldung nur das öffentliche Dashboard und die Anmeldeseite
        for path in [
            "/public/dashboard",
            "/public/schedule",
            "/public/usage?days=3",
            "/login",
        ] {
            assert_eq!(
                api(&p, "GET", path, None, None).await.0,
                StatusCode::OK,
                "{path}"
            );
        }
        assert!(
            !api(&p, "GET", "/login", None, None).await.1["languages"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            api(&p, "GET", "/users", None, None).await.0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn groups_quotas_keys_sessions_and_recordings() {
        let p = TestProxy::start("").await;
        let admin = p.session("admin", Role::Admin);
        let anna = p.session("anna", Role::User);
        let dozent = p.session("dozent", Role::Lecturer);
        let dozent2 = p.session("dozent2", Role::Lecturer);
        let (admin, anna, dozent, dozent2) = (
            Some(admin.as_str()),
            Some(anna.as_str()),
            Some(dozent.as_str()),
            Some(dozent2.as_str()),
        );

        // Gruppen
        let group = json!({ "name": "ki-2026" });
        assert_eq!(
            api(&p, "POST", "/groups", dozent, Some(group.clone()))
                .await
                .0,
            StatusCode::CREATED
        );
        assert_eq!(
            api(&p, "POST", "/groups", dozent, Some(group)).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            api(
                &p,
                "POST",
                "/groups",
                anna,
                Some(json!({ "name": "meine" }))
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let members = json!({ "usernames": ["anna", " "] });
        assert_eq!(
            api(
                &p,
                "POST",
                "/groups/ki-2026/members",
                dozent2,
                Some(members.clone())
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let (status, added) =
            api(&p, "POST", "/groups/ki-2026/members", dozent, Some(members)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(added, json!([{ "username": "anna", "result": "New" }]));
        let (status, g) = api(&p, "GET", "/groups/ki-2026", dozent, None).await;
        assert_eq!(status, StatusCode::OK, "{g}");
        assert_eq!(
            api(&p, "GET", "/groups/gibtsnicht", dozent, None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            api(&p, "GET", "/groups", dozent, None).await.0,
            StatusCode::OK
        );

        // Kontingente
        let quota = json!({ "name": "praktikum", "group": "ki-2026", "tokens": { "day": 100000 },
            "requests": { "hour": 100 }, "models": ["ollama/smollm2:135m"], "note": "KI" });
        let (status, q) = api(&p, "POST", "/quotas", dozent, Some(quota)).await;
        assert_eq!(status, StatusCode::CREATED, "{q}");
        let qid = q["id"].as_i64().unwrap();
        let (status, _) = api(
            &p,
            "POST",
            "/quotas",
            dozent,
            Some(json!({ "name": "x", "foo": 1 })),
        )
        .await;
        assert!(status.is_client_error(), "unbekanntes Feld: {status}");
        let (status, quotas) = api(&p, "GET", "/quotas", anna, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(quotas[0]["name"], "praktikum");
        assert_eq!(
            api(&p, "GET", &format!("/quotas/{qid}"), anna, None)
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            api(&p, "GET", "/quotas/99999", admin, None).await.0,
            StatusCode::NOT_FOUND
        );

        // Keys
        let (status, k) = api(
            &p,
            "POST",
            "/keys",
            anna,
            Some(json!({ "name": "laptop", "quota_id": qid })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{k}");
        assert!(k["key"].as_str().unwrap().starts_with("omega-"));
        let kid = k["id"].as_i64().unwrap();
        assert_eq!(
            api(&p, "POST", "/keys", anna, Some(json!({ "name": "frei" })))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let super_key = json!({ "name": "s", "is_super": true });
        assert_eq!(
            api(&p, "POST", "/keys", anna, Some(super_key)).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(&p, "POST", "/keys", anna, Some(json!({ "name": 1 })))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            api(
                &p,
                "PUT",
                &format!("/keys/{kid}/quota"),
                anna,
                Some(json!({ "quota_id": null }))
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(
                &p,
                "PUT",
                &format!("/keys/{kid}/quota"),
                anna,
                Some(json!({ "quota_id": qid }))
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            api(&p, "DELETE", &format!("/keys/{kid}"), dozent2, None)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let (status, models) = api(&p, "GET", "/models", anna, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            models
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["id"] == "ollama/smollm2:135m")
        );

        // Aufzeichnung über die API; herunterladen darf nur, wem der Key gehört
        let start = json!({ "key_id": kid, "count": 1 });
        assert_eq!(
            api(&p, "POST", "/recordings", admin, Some(start.clone()))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let (status, r) = api(&p, "POST", "/recordings", anna, Some(start)).await;
        assert_eq!(status, StatusCode::CREATED, "{r}");
        let rid = r["id"].as_i64().unwrap();
        let key = k["key"].as_str().unwrap();
        let ask = json!({ "model": "smollm2:135m", "prompt": "Hi", "stream": false });
        let (status, _, _) = p
            .call("POST", "/ollama/api/generate", Some(key), Some(ask))
            .await;
        assert_eq!(status, StatusCode::OK);
        let mut ready = false;
        for _ in 0..100 {
            let (_, recs) = api(&p, "GET", "/recordings", anna, None).await;
            if recs[0]["phase"] == "ready" {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ready, "die Aufzeichnung ist nach einer Anfrage fertig");
        let download = format!("/omega/api/recordings/{rid}/download");
        assert_eq!(
            p.call("GET", &download, dozent, None).await.0,
            StatusCode::FORBIDDEN
        );
        let (status, headers, body) = p.call("GET", &download, anna, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/x-ndjson");
        assert!(
            headers[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .contains(&format!("aufzeichnung-{rid}.jsonl"))
        );
        let line: Value = serde_json::from_str(
            body.as_str()
                .unwrap_or(&body.to_string())
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(line["model"], "smollm2:135m");
        assert_eq!(
            api(&p, "GET", "/recordings/99999/download", anna, None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let (status, k2) = api(
            &p,
            "POST",
            "/keys",
            anna,
            Some(json!({ "name": "debug", "quota_id": qid })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let stop = json!({ "key_id": k2["id"] });
        assert_eq!(
            api(
                &p,
                "POST",
                "/recordings",
                anna,
                Some(json!({ "key_id": k2["id"], "count": 5 }))
            )
            .await
            .0,
            StatusCode::CREATED
        );
        assert_eq!(
            api(&p, "POST", "/recordings/stop", anna, Some(stop.clone()))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            api(&p, "POST", "/recordings/stop", anna, Some(stop))
                .await
                .0,
            StatusCode::NOT_FOUND
        );

        // Sitzungen: eigene widerrufen, gesperrte Konten verlieren ihre
        let (status, sessions) = api(&p, "GET", "/sessions", anna, None).await;
        assert_eq!(status, StatusCode::OK);
        let sid = sessions[0]["id"].as_i64().unwrap();
        assert_eq!(
            api(&p, "DELETE", &format!("/sessions/{sid}"), dozent, None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            api(&p, "DELETE", &format!("/sessions/{sid}"), anna, None)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            api(&p, "GET", "/me", anna, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        let anna = p.session("anna", Role::User);
        let anna = Some(anna.as_str());
        let (status, v) = api(
            &p,
            "PATCH",
            "/users/anna",
            admin,
            Some(json!({ "blocked": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(
            api(&p, "GET", "/me", anna, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            api(
                &p,
                "PATCH",
                "/users/anna",
                admin,
                Some(json!({ "blocked": false }))
            )
            .await
            .0,
            StatusCode::OK
        );
        let anna = p.session("anna", Role::User);
        let anna = Some(anna.as_str());
        let (status, log) = api(&p, "GET", "/audit?limit=500", admin, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            log.as_array()
                .unwrap()
                .iter()
                .any(|e| e["actor"] == "dozent")
        );
        // Seitenweise und mit Suche, wie die Oberfläche blättert
        let all = log.as_array().unwrap();
        let (_, second) = api(&p, "GET", "/audit?limit=1&offset=1", admin, None).await;
        assert_eq!(second.as_array().unwrap(), &all[1..2]);
        let (_, found) = api(&p, "GET", "/audit?limit=500&q=dozent", admin, None).await;
        let found = found.as_array().unwrap();
        assert!(!found.is_empty() && found.len() < all.len());
        let (_, by_code) = api(
            &p,
            "GET",
            "/audit?limit=500&q=xyz-nirgends&match=login,%20",
            admin,
            None,
        )
        .await;
        assert!(
            by_code
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["action"] == "login")
        );

        // Konten anlegen und Passwörter setzen
        let (status, u) = api(
            &p,
            "POST",
            "/users",
            admin,
            Some(json!({ "username": "neu", "role": "user" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{u}");
        let pw = json!({ "password": "neues-passwort" });
        assert_eq!(
            api(&p, "POST", "/users/neu/password", anna, Some(pw.clone()))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(
                &p,
                "POST",
                "/users/neu/password",
                admin,
                Some(json!({ "password": "kurz" }))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            api(&p, "POST", "/users/neu/password", admin, Some(pw))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert!(
            p.db()
                .check_password("neu", "neues-passwort")
                .unwrap()
                .is_some()
        );

        // Zeitplan nur für Administratoren
        let window = json!({ "kind": "window", "models": ["ollama/qwen3:0.6b"], "until": "+60s" });
        assert_eq!(
            api(&p, "POST", "/schedule", dozent, Some(window.clone()))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let (status, e) = api(&p, "POST", "/schedule", admin, Some(window.clone())).await;
        assert_eq!(status, StatusCode::CREATED, "{e}");
        let path = format!("/schedule/{}", e["id"]);
        // Den ganzen Plan sehen nur Administratoren, alle anderen den öffentlichen
        assert_eq!(
            api(&p, "GET", "/schedule", anna, None).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(&p, "GET", "/schedule", admin, None).await.0,
            StatusCode::OK
        );
        assert_eq!(
            api(&p, "PUT", &path, admin, Some(window)).await.0,
            StatusCode::OK
        );
        assert_eq!(
            api(&p, "DELETE", &path, dozent, None).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(&p, "DELETE", &path, admin, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            api(&p, "DELETE", &path, admin, None).await.0,
            StatusCode::NOT_FOUND
        );

        // Aufräumen in der richtigen Reihenfolge
        assert_eq!(
            api(&p, "DELETE", "/groups/ki-2026/members/anna", dozent2, None)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(&p, "DELETE", "/groups/ki-2026/members/anna", dozent, None)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            api(&p, "DELETE", "/groups/ki-2026/members/anna", dozent, None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let quota = format!("/quotas/{qid}");
        assert_eq!(
            api(&p, "DELETE", &quota, anna, None).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(&p, "DELETE", "/groups/ki-2026", dozent, None).await.0,
            StatusCode::BAD_REQUEST,
            "Gruppe mit Kontingent"
        );
        assert_eq!(
            api(&p, "DELETE", &quota, dozent, None).await.0,
            StatusCode::BAD_REQUEST,
            "Kontingent mit Keys"
        );
        for id in [kid, k2["id"].as_i64().unwrap()] {
            assert_eq!(
                api(&p, "DELETE", &format!("/keys/{id}"), anna, None)
                    .await
                    .0,
                StatusCode::NO_CONTENT
            );
        }
        assert_eq!(
            api(&p, "DELETE", &quota, dozent, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            api(&p, "DELETE", &quota, dozent, None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            api(&p, "DELETE", "/groups/ki-2026", dozent2, None).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            api(&p, "DELETE", "/groups/ki-2026", dozent, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            api(&p, "DELETE", "/groups/ki-2026", dozent, None).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn own_theme_language_password_and_report() {
        let p = TestProxy::start("[auth]\nmethods = [\"password\"]\n").await;
        p.db()
            .create_user("system", "anna", Some("anna@example.org"), Role::User)
            .unwrap();
        p.db()
            .set_password("system", "anna", "anna-passwort")
            .unwrap();
        let mut b = Browser::new(&p);
        let login = |password: &str| json!({ "username": "anna", "password": password });
        assert_eq!(
            b.call("POST", "/login", Some(login("anna-passwort")))
                .await
                .0,
            StatusCode::OK
        );

        assert_eq!(
            b.call("PUT", "/me/theme", Some(json!({ "theme": "light" })))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(b.call("GET", "/me", None).await.1["theme"], "light");
        assert_eq!(
            b.call("PUT", "/me/theme", Some(json!({ "theme": "dark" })))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(b.call("GET", "/me", None).await.1["theme"], "dark");
        assert_eq!(
            b.call("PUT", "/me/theme", Some(json!({ "theme": "lila" })))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );

        let (status, v) = b
            .call("PUT", "/me/language", Some(json!({ "language": "en" })))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v, json!({ "language": "en", "language_setting": "en" }));
        let me = b.call("GET", "/me", None).await.1;
        assert_eq!(me["language"], "en");
        assert_eq!(me["language_setting"], "en");
        assert!(
            me["languages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l["code"] == "de")
        );
        let (status, v) = b
            .call("PUT", "/me/language", Some(json!({ "language": " " })))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["language_setting"], Value::Null);
        assert_eq!(v["language"], me["install_language"]);
        assert_eq!(
            b.call("PUT", "/me/language", Some(json!({ "language": "xx" })))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );

        // Eigenes Passwort nur mit dem bisherigen; danach enden die anderen Sitzungen
        let other = p
            .db()
            .create_session(&p.user("anna", Role::User), 1, "Test")
            .unwrap()
            .1;
        let change = |password: &str, current: Option<&str>| json!({ "password": password, "current": current });
        let cases = [
            change("neues-passwort-1", Some("falsch-falsch")),
            change("neues-passwort-1", None),
            change("kurz", Some("anna-passwort")),
        ];
        for body in cases {
            let (status, v) = b.call("POST", "/me/password", Some(body.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {v}");
        }
        // Die erste Anmeldung hat die Registrierung per Mail bestätigt
        assert_eq!(mails(&p, "anna@example.org").len(), 1);
        let (status, _) = b
            .call(
                "POST",
                "/me/password",
                Some(change("neues-passwort-1", Some("anna-passwort"))),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            api(&p, "GET", "/me", Some(&other), None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(b.call("GET", "/me", None).await.0, StatusCode::OK);
        assert_eq!(
            mails(&p, "anna@example.org").len(),
            2,
            "Hinweis auf das neue Passwort"
        );
        assert_eq!(
            api(&p, "POST", "/login", None, Some(login("anna-passwort")))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            api(&p, "POST", "/login", None, Some(login("neues-passwort-1")))
                .await
                .0,
            StatusCode::OK
        );

        // Die eigene Auskunft, als eigenständige Seite
        let (status, headers, report) = b.send("GET", "/me/gdpr/report", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert!(report.as_str().unwrap().contains("anna@example.org"));
    }
}
