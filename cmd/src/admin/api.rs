//! The admin JSON API + embedded dashboard.
//!
//! Auth: operators are users of their own Cognito pool (`ADMIN_COGNITO_*`),
//! separate from the product's; the `admin_user` row keys to it by subject.
//! A sign-in yields a random bearer token in an in-memory map, delivered as an
//! HttpOnly cookie. Bind it to localhost or put TLS in front for anything
//! reachable.

use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{hosts, incus, incus_driver, placement, Admin};
use crate::store::{self, Host};
use crate::web::ApiError;

const COOKIE: &str = "admin_session";

/// What this service is and whether it can still hear the bus.
async fn statusz(axum::extract::State(state): axum::extract::State<Admin>) -> Json<Value> {
    let hosts = crate::store::list_hosts(&state.db).await.map(|h| h.len()).unwrap_or(0);
    let slots: usize = state.slots.lock().await.values().map(|v| v.len()).sum();
    Json(json!({
        "service": "admin",
        "bus": { "connected": crate::bus::connected() },
        "hosts": hosts,
        "slots": slots,
    }))
}

pub fn router(state: Admin) -> Router {
    Router::new()
        .route("/", get(|| async { Html(super::ui::HTML) }))
        // The same two every other service answers, so a probe, a dashboard or
        // a person checking "is the bus up" does not need to know which service
        // it is talking to. Unauthenticated on purpose: a liveness probe has no
        // session, and neither says anything an operator login would protect.
        // The product's favicon, so a tab of each is told apart by title alone.
        .route("/favicon.png", get(|| async {
            (
                [(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "public, max-age=86400")],
                include_bytes!("../../assets/favicon.png").as_slice(),
            )
        }))
        .route("/healthz", get(|| async { "ok" }))
        .route("/statusz", get(statusz))
        .route("/admin/api/login", post(login))
        .route("/admin/api/claim", post(claim))
        .route("/admin/api/logout", post(logout))
        .route("/admin/api/session", get(session))
        // Everything else under /admin/api needs a signed-in operator, checked
        // here — before a body is parsed or a handler runs — so nothing about
        // the admin API answers anyone else. Handlers still call `require`
        // for the operator's name; this is the gate in front of them.
        .merge(
            Router::new()
            .route("/admin/api/overview", get(overview))
            .route("/admin/api/services", get(services))
            .route("/admin/api/hosts", get(list_hosts).post(create_host))
            .route("/admin/api/hosts/{id}", axum::routing::put(update_host).delete(delete_host))
            .route("/admin/api/hosts/{id}/sync", post(sync_host))
            .route("/admin/api/hosts/{id}/slots", get(host_slots))
            .route("/admin/api/hosts/{id}/slots/{slot}/kill", post(kill_slot))
            .route("/admin/api/vms", get(list_vms).post(create_vm))
            .route("/admin/api/vms/deploy", post(deploy_all))
            .route("/admin/api/vms/{id}", axum::routing::delete(delete_vm))
            .route("/admin/api/vms/{id}/deploy", post(deploy_vm))
            .route("/admin/api/vms/{id}/slots", axum::routing::put(put_vm_slots))
            .route("/admin/api/vms/{id}/stop", post(stop_vm))
            .route("/admin/api/vms/{id}/start", post(start_vm))
            .route("/admin/api/accounts/{id}/connected-logins", axum::routing::put(put_account_connected_logins))
            .route("/admin/api/accounts/{id}/modules", axum::routing::put(put_account_modules))
            .route("/admin/api/accounts/{id}/models", get(get_account_models).put(put_account_models))
            .route("/admin/api/accounts/{id}/mfa", axum::routing::delete(reset_account_mfa))
            .route("/admin/api/accounts/{id}/password-reset", post(send_password_reset))
            .route("/admin/api/support", get(support_inbox))
            .route("/admin/api/support/slack", axum::routing::put(put_support_slack))
            .route("/admin/api/support/slack/test", post(test_support_slack))
            .route("/admin/api/support/image/{id}", get(support_image))
            .route("/admin/api/support/{id}", get(support_chat))
            .route("/admin/api/support/{id}/reply", post(support_reply))
            .route("/admin/api/support/{id}/status", post(support_status))
            .route("/admin/api/routing", get(get_routing).put(put_routing))
            .route("/admin/api/models", get(get_models).put(put_models))
            .route("/admin/api/models/available", get(available_models))
            .route("/admin/api/websearch", get(get_websearch).put(put_websearch))
            .route("/admin/api/jev", get(get_jev).put(put_jev))
            .route("/admin/api/alerts", get(get_alerts))
            .route("/admin/api/alerts/{event}", axum::routing::put(put_alert))
            .route("/admin/api/alerts/{event}/test", post(test_alert))
            .route("/admin/api/features", get(get_features).put(put_features))
            .route("/admin/api/accounts", get(list_accounts))
            .route("/admin/api/accounts/{id}", axum::routing::delete(delete_account))
            .route("/admin/api/waitlist", get(list_waitlist))
            .route("/admin/api/schedule", get(schedule))
            .route("/admin/api/waitlist/invite", post(invite_signup))
            .route("/admin/api/waitlist/{id}/approve", post(approve_waitlist))
            .route("/admin/api/waitlist/{id}/remind", post(remind_waitlist))
            .route("/admin/api/waitlist/{id}/decline", post(decline_waitlist))
            .route("/admin/api/waitlist/{id}/credit", axum::routing::put(put_signup_credit))
            .route("/admin/api/waitlist/{id}", axum::routing::delete(delete_waitlist))
            .route("/admin/api/accounts/{id}/kinds", axum::routing::put(put_account_kinds))
            .route("/admin/api/accounts/{id}/rate", axum::routing::put(put_account_rate))
            .route("/admin/api/accounts/{id}/credits", post(grant_credits))
            .route("/admin/api/debug/runs", get(debug_runs))
            .route("/admin/api/debug/run/{id}", get(debug_run))
            .route("/admin/api/executions", get(recent_executions))
            .route("/admin/api/executions/{id}/log", get(execution_log))
            .route("/admin/api/executions/{id}/stop", post(stop_execution))
            .route("/admin/api/plans", get(admin_plans))
            .route("/admin/api/plans/{id}", get(admin_plan).put(put_admin_plan))
            .route("/admin/api/plans/{id}/require", axum::routing::put(put_plan_require))
            .route("/admin/api/plans/{id}/run", post(run_plan))
            .route("/admin/api/route-log", get(route_log))
                .route_layer(middleware::from_fn_with_state(state.clone(), signed_in)),
        )
        .layer(middleware::from_fn(harden_headers))
        .with_state(state)
}

/// The same headers the website sends. The page's own script and event
/// handlers are inline, so scripts still need 'unsafe-inline'; what the policy
/// does hold is where a script may come from otherwise, what it may connect to
/// and what may frame the console — so a slip in escaping cannot ship anything
/// off to another origin.
async fn harden_headers(req: Request<Body>, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self' 'unsafe-inline' https://cdn.jsdelivr.net; \
             style-src 'self' 'unsafe-inline' https://fonts.googleapis.com https://cdn.jsdelivr.net; \
             font-src 'self' https://fonts.gstatic.com data:; img-src 'self' data:; connect-src 'self'; \
             frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
    );
    res
}

// ---- auth ------------------------------------------------------------------

fn token_from(headers: &HeaderMap) -> Option<String> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|c| c.trim().strip_prefix(&format!("{COOKIE}=")).map(str::to_string))
}

/// The gate on every protected admin route: a live operator session, or 401
/// before anything else happens.
async fn signed_in(State(state): State<Admin>, req: Request<Body>, next: Next) -> Response {
    if require(&state, req.headers()).await.is_err() {
        return ApiError(StatusCode::UNAUTHORIZED, "sign in".into()).into_response();
    }
    next.run(req).await
}

async fn require(state: &Admin, headers: &HeaderMap) -> Result<String, ApiError> {
    let tok = token_from(headers).ok_or(ApiError(StatusCode::UNAUTHORIZED, "sign in".into()))?;
    session_email(state, &tok).await.ok_or(ApiError(StatusCode::UNAUTHORIZED, "sign in".into()))
}

/// How long a sign-in to the console lasts: the cookie's life and the row's.
const SESSION_HOURS: i64 = 24;

/// Whose session a cookie token is. The map in memory answers first; a token
/// it does not know is looked up in `admin_session`, which is what survives a
/// deploy or a restart of this process, and remembered from then on.
async fn session_email(state: &Admin, tok: &str) -> Option<String> {
    if let Some(email) = state.sessions.lock().await.get(tok).cloned() {
        return Some(email);
    }
    let email = store::admin_session_email(&state.db, &store::sha256_hex(tok)).await.ok().flatten()?;
    state.sessions.lock().await.insert(tok.to_string(), email.clone());
    Some(email)
}

/// Sign `email` in: a new token, remembered here and in the database, and the
/// cookie that carries it. A database that cannot be written still signs them
/// in for the life of this process, as it always did.
async fn start_session(state: &Admin, email: &str) -> String {
    let tok = uuid_token();
    if let Err(e) = store::create_admin_session(&state.db, &store::sha256_hex(&tok), email, SESSION_HOURS).await {
        tracing::warn!("admin session not saved (it will not survive a restart): {e:#}");
    }
    state.sessions.lock().await.insert(tok.clone(), email.to_string());
    format!("{COOKIE}={tok}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}", SESSION_HOURS * 3600)
}

#[derive(Deserialize)]
struct Login {
    email: String,
    password: String,
}

/// The operator a dev box signs in as (`dev_login_allowed`).
const DEV_OPERATOR: &str = "test@huntwell.test";

/// A dev box (`HUNTWELL_DEV`, never production) has no operators' Cognito
/// pool, so email `test` with no password signs in as `DEV_OPERATOR`, made
/// on first use. Like the app's `web::auth::dev_login`.
pub fn dev_login_allowed() -> bool {
    crate::config::is_dev() && !crate::config::is_production()
}

async fn login(
    State(state): State<Admin>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    Json(req): Json<Login>,
) -> Result<impl IntoResponse, ApiError> {
    if dev_login_allowed() && req.email.trim().eq_ignore_ascii_case("test") && req.password.is_empty() {
        store::upsert_admin_user(&state.db, DEV_OPERATOR, "dev").await.map_err(internal)?;
        tracing::warn!("admin dev sign-in as {DEV_OPERATOR}, without a password");
        let cookie = start_session(&state, DEV_OPERATOR).await;
        return Ok(([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))));
    }
    // The peer itself: nothing sits in front of the admin.
    let ip = peer.ip().to_string();
    crate::throttle::ADMIN_LOGIN_FAILURES.check(&ip).map_err(|wait| {
        ApiError(StatusCode::TOO_MANY_REQUESTS, format!("too many attempts — try again in {} minutes", wait.div_ceil(60).max(1)))
    })?;
    let email = req.email.trim().to_lowercase();
    // The pool is asked whether or not the row exists, so an unknown email
    // costs the same time as a wrong password and the reply does not say
    // which it was. Then the row: being in the operators' pool is necessary,
    // being recorded as an operator here is what makes it sufficient.
    let signed_in = crate::cognito::sign_in_full_in(crate::cognito::PoolKind::Admins, &email, &req.password).await;
    let known = store::admin_user_sub(&state.db, &email).await.map_err(internal)?;
    let sub = match (signed_in, known) {
        (Ok(crate::cognito::SignIn::Done { sub, .. }), Some(bound)) if bound.is_empty() || bound == sub => sub,
        (Ok(crate::cognito::SignIn::MfaRequired { .. }), _) => {
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                "this operator has two-factor on in the pool, which the console cannot answer yet — turn it off in Cognito".into(),
            ));
        }
        (Err(e), _) if e.to_string() == crate::cognito::UNAVAILABLE => {
            return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, e.to_string()));
        }
        _ => {
            crate::throttle::ADMIN_LOGIN_FAILURES.note(&ip);
            return Err(ApiError(StatusCode::UNAUTHORIZED, "email or password is incorrect".into()));
        }
    };
    // A row from before the pool binds on first sign-in, like an account's.
    store::upsert_admin_user(&state.db, &email, &sub).await.map_err(internal)?;
    let cookie = start_session(&state, &email).await;
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))))
}

async fn logout(State(state): State<Admin>, headers: HeaderMap) -> impl IntoResponse {
    if let Some(tok) = token_from(&headers) {
        state.sessions.lock().await.remove(&tok);
        let _ = store::delete_admin_session(&state.db, &store::sha256_hex(&tok)).await;
    }
    let cookie = format!("{COOKIE}=; Path=/; HttpOnly; Max-Age=0");
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true})))
}

async fn session(State(state): State<Admin>, headers: HeaderMap) -> Json<Value> {
    let who = match token_from(&headers) {
        Some(tok) => session_email(&state, &tok).await,
        None => None,
    };
    // `setupRequired` is what turns the sign-in card into the first-run form.
    Json(json!({ "email": who, "setupRequired": crate::setup::required(), "devLogin": dev_login_allowed() }))
}

#[derive(serde::Deserialize)]
struct Claim {
    #[serde(rename = "setupKey")]
    setup_key: String,
    email: String,
    password: String,
}

/// Claim an unclaimed control plane: create the first operator.
///
/// Guarded by the key printed at boot, and by there being no operator — both,
/// not either. The count is re-checked here rather than trusted from `arm()`,
/// so two people racing this form cannot both create an account.
async fn claim(State(state): State<Admin>, Json(req): Json<Claim>) -> Result<impl IntoResponse, ApiError> {
    if !crate::setup::required() {
        return Err(ApiError(StatusCode::CONFLICT, "this control plane already has an operator".into()));
    }
    if !crate::setup::matches(&req.setup_key) {
        // Deliberately the same shape as a bad password: nothing here should
        // tell an attacker whether they got the format right.
        return Err(ApiError(StatusCode::UNAUTHORIZED, "that setup key is not right".into()));
    }
    let email = req.email.trim().to_lowercase();
    if !email.contains('@') {
        return Err(ApiError(StatusCode::BAD_REQUEST, "an email address is required".into()));
    }
    if req.password.chars().count() < 12 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "the password must be at least 12 characters".into()));
    }
    if store::count_admin_users(&state.db).await.map_err(internal)? > 0 {
        crate::setup::disarm();
        return Err(ApiError(StatusCode::CONFLICT, "this control plane already has an operator".into()));
    }
    crate::identity::check_password_strength(&req.password).map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?;
    // The operator is made in the operators' pool first; only then is there a
    // row, so a failure cannot leave an operator who can never sign in.
    let sub = crate::cognito::create_user_in(crate::cognito::PoolKind::Admins, &email, &req.password)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e.to_string()))?;
    store::upsert_admin_user(&state.db, &email, &sub).await.map_err(internal)?;
    // The key's whole life is this moment. Burn it before replying, so a
    // retried request cannot make a second account.
    crate::setup::disarm();
    tracing::info!("control plane claimed by {email}");

    // Signed in straight away: they just proved who they are twice over, and
    // bouncing them to a login form to retype the password they chose one
    // second ago is friction with nothing behind it.
    let cookie = start_session(&state, &email).await;
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true, "email": email }))))
}

fn uuid_token() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

fn internal(e: anyhow::Error) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

// ---- hosts -----------------------------------------------------------------

#[derive(Deserialize)]
struct HostReq {
    name: String,
    /// The Incus API, e.g. https://10.0.0.1:8443.
    #[serde(default)]
    endpoint: String,
    /// One-time, from `sys incus token`. Only on create; never stored.
    #[serde(default)]
    token: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "d_status")]
    status: String,
    #[serde(default = "d_image")]
    base_image: String,
    #[serde(default = "d_priority")]
    priority: i32,
    #[serde(default = "d_max_vms")]
    max_vms: i32,
    #[serde(default = "d_vm_cpu")]
    vm_cpu: i32,
    #[serde(default = "d_vm_memory")]
    vm_memory: String,
    #[serde(default = "d_vm_disk")]
    vm_disk: String,
    #[serde(default = "d_vm_slots")]
    vm_slots: i32,
    #[serde(default)]
    ingress_domain: String,
    #[serde(default = "d_edge")]
    edge_scheme: String,
    #[serde(default)]
    edge_port: i32,
    #[serde(default)]
    notes: String,
}
fn default_true() -> bool {
    true
}
fn d_status() -> String {
    "Active".into()
}
fn d_image() -> String {
    "huntwell".into()
}
fn d_priority() -> i32 {
    100
}
fn d_max_vms() -> i32 {
    3
}
fn d_vm_cpu() -> i32 {
    8
}
fn d_vm_memory() -> String {
    "16GiB".into()
}
fn d_vm_disk() -> String {
    "60GiB".into()
}
fn d_vm_slots() -> i32 {
    10
}
fn d_edge() -> String {
    "https".into()
}

/// A host's name is its Incus remote, so it has to be one.
/// A hostname the edge will answer for: labels of letters, digits and hyphens.
/// It is written into the Caddyfile as a site address and sent to Cloudflare
/// as a DNS name, so anything else — a space, a brace, a newline — is refused
/// rather than becoming configuration.
pub fn valid_domain(d: &str) -> bool {
    d.is_empty()
        || ((1..=253).contains(&d.len())
            && d.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && label.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                    && !label.starts_with('-')
                    && !label.ends_with('-')
            }))
}

fn valid_host_name(name: &str) -> bool {
    (1..=60).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && name != "local"
}

/// Incus size quantities: `16GiB`, `512MiB`, `60GB`.
fn valid_size(v: &str) -> bool {
    let v = v.trim();
    let digits = v.chars().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && matches!(&v[digits..], "KiB" | "MiB" | "GiB" | "TiB" | "KB" | "MB" | "GB" | "TB")
}

impl HostReq {
    fn validate(&self) -> Result<(), ApiError> {
        let bad = |m: &str| Err(ApiError(StatusCode::BAD_REQUEST, m.to_string()));
        if !matches!(self.status.as_str(), "Active" | "Draining" | "Offline") {
            return bad("status must be Active, Draining or Offline");
        }
        if !matches!(self.edge_scheme.as_str(), "https" | "http" | "cloudflare") {
            return bad("edge must be https, http or cloudflare");
        }
        if !valid_domain(self.ingress_domain.trim()) {
            return bad("the domain is a hostname such as app.example.com — lowercase letters, digits, hyphens and dots");
        }
        if !valid_size(&self.vm_memory) || !valid_size(&self.vm_disk) {
            return bad("VM memory and disk are Incus sizes, e.g. 16GiB and 60GiB");
        }
        if !(1..=512).contains(&self.vm_cpu) || !(1..=50).contains(&self.vm_slots) || self.max_vms < 0 {
            return bad("vCPUs 1–512, slots 1–50, VM limit 0 or more");
        }
        Ok(())
    }

    fn into_host(self, host_id: i64) -> Host {
        Host {
            host_id,
            name: self.name.trim().to_string(),
            enabled: self.enabled,
            pool_size: 0,
            notes: self.notes,
            last_error: None,
            last_seen_at: None,
            created_at: chrono::Utc::now(),
            endpoint: self.endpoint.trim().trim_end_matches('/').to_string(),
            status: self.status,
            base_image: self.base_image.trim().to_string(),
            priority: self.priority,
            max_vms: self.max_vms,
            vm_cpu: self.vm_cpu,
            vm_memory: self.vm_memory.trim().to_string(),
            vm_disk: self.vm_disk.trim().to_string(),
            vm_slots: self.vm_slots,
            ingress_domain: self.ingress_domain.trim().to_string(),
            edge_scheme: self.edge_scheme,
            edge_port: self.edge_port,
            arch: String::new(),
            incus_version: String::new(),
            cpu_total: 0,
            memory_total_mb: 0,
        }
    }
}

async fn list_hosts(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let hosts_list = store::list_hosts(&state.db).await.map_err(internal)?;
    let vms = store::list_vms(&state.db).await.map_err(internal)?;
    let snapshot = store::pool_execution_snapshot(&state.db).await.map_err(internal)?;
    let cache = state.slots.lock().await;
    let rows: Vec<Value> = hosts_list
        .iter()
        .map(|h| {
            let slots = cache.get(&h.host_id);
            let ready = slots.map(|p| p.iter().filter(|x| x.ready).count()).unwrap_or(0);
            let busy = snapshot.iter().filter(|r| r.host_id == h.host_id).count();
            let mine: Vec<&store::Vm> = vms.iter().filter(|v| v.host_id == h.host_id).collect();
            json!({
                "host": h, "local": hosts::is_local(h), "vms": mine,
                "slots_ready": ready, "slots_busy": busy,
                "slots_seen": slots.map(|p| p.len()).unwrap_or(0),
            })
        })
        .collect();
    Ok(Json(json!({ "hosts": rows })))
}

/// Add a bare-metal host: trust it with its token, then record it. Trust first
/// so a bad endpoint or a spent token is refused with Incus's own words, and no
/// row is left behind for a host the control plane cannot reach.
async fn create_host(State(state): State<Admin>, headers: HeaderMap, Json(req): Json<HostReq>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let name = req.name.trim();
    if !valid_host_name(name) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "a host name is its Incus remote: lowercase letters, digits and hyphens, e.g. yak-02".into(),
        ));
    }
    req.validate()?;
    let token = req.token.clone();
    let mut h = req.into_host(0);
    hosts::register(&h, &token).await.map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    let id = match store::create_host(&state.db, &h).await {
        Ok(id) => id,
        Err(e) => {
            // The trust was made for a row that will not exist; undo it.
            incus::remove_remote(h.remote()).await;
            return Err(ApiError(StatusCode::CONFLICT, format!("{e:#}")));
        }
    };
    h.host_id = id;
    hosts::reconcile_host(&state, &h).await;
    Ok(Json(json!({ "host_id": id })))
}

async fn update_host(
    State(state): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<HostReq>,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    req.validate()?;
    let existing = find_host(&state, id).await?;
    let mut h = req.into_host(id);
    // The name is the Incus remote the certificate is registered under.
    h.name = existing.name.clone();
    h.pool_size = existing.pool_size;
    if hosts::is_local(&existing) {
        h.endpoint = String::new();
    }
    store::update_host(&state.db, &h).await.map_err(internal)?;
    hosts::reconcile_host(&state, &h).await;
    // A changed domain or edge must reach Caddy now, not at the next provision.
    if !hosts::is_local(&h) {
        if let Err(e) = incus_driver::sync_edge(&state.db, &h).await {
            return Err(ApiError(StatusCode::BAD_GATEWAY, format!("saved, but the edge was not updated: {e:#}")));
        }
    }
    Ok(Json(json!({ "ok": true })))
}

async fn delete_host(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let h = find_host(&state, id).await?;
    store::delete_host(&state.db, id).await.map_err(|e| ApiError(StatusCode::CONFLICT, format!("{e:#}")))?;
    let _ = hosts::forget_host(&state, &h).await;
    state.slots.lock().await.remove(&id);
    Ok(Json(json!({ "ok": true })))
}

async fn sync_host(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let h = find_host(&state, id).await?;
    hosts::reconcile_host(&state, &h).await;
    let refreshed = store::get_host(&state.db, id).await.map_err(internal)?;
    Ok(Json(json!({ "host": refreshed })))
}

async fn find_host(state: &Admin, id: i64) -> Result<Host, ApiError> {
    store::get_host(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "no such host".into()))
}

// ── VMs ─────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct VmReq {
    role: String,
    /// Omit for a worker to let placement pick the host; the app VM names one.
    #[serde(default)]
    host_id: Option<i64>,
    #[serde(default)]
    slots: Option<i32>,
    #[serde(default)]
    cpu: Option<i32>,
    #[serde(default)]
    memory: Option<String>,
    #[serde(default)]
    disk: Option<String>,
}

async fn list_vms(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let vms = store::list_vms(&state.db).await.map_err(internal)?;
    let hosts_list = store::list_hosts(&state.db).await.map_err(internal)?;
    let busy = state.busy.lock().await;
    let rows: Vec<Value> = vms
        .iter()
        .map(|v| {
            let host = hosts_list.iter().find(|h| h.host_id == v.host_id).map(|h| h.name.as_str()).unwrap_or("?");
            json!({ "vm": v, "host": host, "busy": busy.contains(&v.vm_id) })
        })
        .collect();
    let build_dir = incus_driver::build_dir();
    Ok(Json(json!({ "vms": rows, "build_dir": build_dir })))
}

/// Provision a VM. Returns at once: a VM takes minutes to boot, so the work
/// runs in the background and the console follows the row's status.
async fn create_vm(State(state): State<Admin>, headers: HeaderMap, Json(req): Json<VmReq>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let role = incus_driver::Role::parse(&req.role).map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    let host = match req.host_id {
        Some(id) => find_host(&state, id).await?,
        None if role == incus_driver::Role::Worker => hosts::pick_for_placement(&state)
            .await
            .map_err(|e| ApiError(StatusCode::CONFLICT, format!("{e:#}")))?,
        None => return Err(ApiError(StatusCode::BAD_REQUEST, "choose the host the app VM runs on".into())),
    };
    if hosts::is_local(&host) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "the local dev host runs no VMs".into()));
    }
    if host.status != "Active" || !host.enabled {
        return Err(ApiError(StatusCode::CONFLICT, format!("host '{}' is {} — it takes no new VMs", host.name, host.status)));
    }
    let name = match role {
        incus_driver::Role::App => incus_driver::APP_VM.to_string(),
        incus_driver::Role::Worker => store::next_worker_name(&state.db, &host.name).await.map_err(internal)?,
    };
    let memory = req.memory.unwrap_or_else(|| host.vm_memory.clone());
    let disk = req.disk.unwrap_or_else(|| host.vm_disk.clone());
    if !valid_size(&memory) || !valid_size(&disk) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "memory and disk are Incus sizes, e.g. 16GiB".into()));
    }
    let vm = store::create_vm(
        &state.db,
        host.host_id,
        &name,
        role.as_str(),
        req.slots.unwrap_or(host.vm_slots).clamp(1, 50),
        req.cpu.unwrap_or(host.vm_cpu).clamp(1, 512),
        &memory,
        &disk,
    )
    .await
    .map_err(|e| ApiError(StatusCode::CONFLICT, format!("{e:#}")))?;

    let vm_id = vm.vm_id;
    in_background(&state, vm_id, "provision", move |state| async move {
        incus_driver::provision(&state.db, &host, &vm).await.map(|_| ())
    })
    .await?;
    Ok(Json(json!({ "vm_id": vm_id, "name": name, "status": "Provisioning" })))
}

async fn deploy_vm(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let (host, vm) = find_vm(&state, id).await?;
    in_background(&state, id, "deploy", move |state| async move {
        incus_driver::deploy(&state.db, &host, &vm).await.map(|_| ())
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

/// A release, in one request: every running VM onto the build folder's
/// current executables.
async fn deploy_all(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let vms = store::list_vms(&state.db).await.map_err(internal)?;
    let mut started = Vec::new();
    for vm in vms.into_iter().filter(|v| v.status == "Running") {
        let Ok(Some(host)) = store::get_host(&state.db, vm.host_id).await else { continue };
        let name = vm.name.clone();
        let vm_id = vm.vm_id;
        if in_background(&state, vm_id, "deploy", move |state| async move {
            incus_driver::deploy(&state.db, &host, &vm).await.map(|_| ())
        })
        .await
        .is_ok()
        {
            started.push(name);
        }
    }
    Ok(Json(json!({ "deploying": started })))
}

#[derive(Deserialize)]
struct SlotsReq {
    slots: i32,
}

async fn put_vm_slots(
    State(state): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<SlotsReq>,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let (host, vm) = find_vm(&state, id).await?;
    incus_driver::set_slots(&state.db, &host, &vm, req.slots)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    hosts::reconcile_host(&state, &host).await;
    Ok(Json(json!({ "ok": true })))
}

async fn stop_vm(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let (host, vm) = find_vm(&state, id).await?;
    incus_driver::stop(&state.db, &host, &vm).await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    hosts::reconcile_host(&state, &host).await;
    Ok(Json(json!({ "ok": true })))
}

async fn start_vm(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let (host, vm) = find_vm(&state, id).await?;
    in_background(&state, id, "start", move |state| async move { incus_driver::start(&state.db, &host, &vm).await })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_vm(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let (host, vm) = find_vm(&state, id).await?;
    if state.busy.lock().await.contains(&id) {
        return Err(ApiError(StatusCode::CONFLICT, format!("{} is busy with another operation", vm.name)));
    }
    incus_driver::delete(&state.db, &host, &vm).await.map_err(|e| ApiError(StatusCode::CONFLICT, format!("{e:#}")))?;
    hosts::reconcile_host(&state, &host).await;
    Ok(Json(json!({ "ok": true })))
}

async fn find_vm(state: &Admin, id: i64) -> Result<(Host, store::Vm), ApiError> {
    let vm = store::get_vm(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "no such VM".into()))?;
    let host = find_host(state, vm.host_id).await?;
    Ok((host, vm))
}

/// Run a long VM operation off the request, one at a time per VM.
///
/// Refused while another is in flight: two deploys pushing and renaming the
/// same executables at once can leave a VM running neither build.
async fn in_background<F, Fut>(state: &Admin, vm_id: i64, what: &'static str, op: F) -> Result<(), ApiError>
where
    F: FnOnce(Admin) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    if !state.busy.lock().await.insert(vm_id) {
        return Err(ApiError(StatusCode::CONFLICT, "that VM is busy with another operation — wait for it to finish".into()));
    }
    let state = state.clone();
    tokio::spawn(async move {
        let outcome = op(state.clone()).await;
        if let Err(e) = &outcome {
            tracing::warn!(vm_id, "{what} failed: {e:#}");
            let _ = store::set_vm_status(&state.db, vm_id, "Failed", &incus_driver::redact_urls(&format!("{what}: {e:#}"))).await;
        } else {
            tracing::info!(vm_id, "{what} finished");
        }
        state.busy.lock().await.remove(&vm_id);
    });
    Ok(())
}

async fn host_slots(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let snapshot = store::pool_execution_snapshot(&state.db).await.map_err(internal)?;
    let cache = state.slots.lock().await;
    let slots: Vec<Value> = cache
        .get(&id)
        .map(|slots| {
            slots.iter()
                .map(|p| {
                    let run = snapshot.iter().find(|r| r.host_id == id && r.slot_name == p.name);
                    json!({ "name": p.name, "ready": p.ready, "node": p.node,
                            "execution_id": run.map(|r| r.execution_id) })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(json!({ "slots": slots })))
}

async fn kill_slot(
    State(state): State<Admin>,
    headers: HeaderMap,
    Path((id, slot)): Path<(i64, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let h = store::get_host(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "no such host".into()))?;
    hosts::kill_slot(&state, &h, &slot).await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    Ok(Json(json!({ "ok": true })))
}

// ---- routing ---------------------------------------------------------------

async fn get_routing(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let strategy = store::get_setting(&state.db, "routing_strategy").await.map_err(internal)?.unwrap_or_else(|| "round_robin".into());
    let pinned_host = store::get_setting(&state.db, "pinned_host_id").await.map_err(internal)?;
    let pinned_slot = store::get_setting(&state.db, "pinned_slot").await.map_err(internal)?;
    let free = placement::free_slots(&state).await.map_err(internal)?;
    Ok(Json(json!({
        "strategy": strategy,
        "pinned_host_id": pinned_host,
        "pinned_slot": pinned_slot,
        "free_slots": free.iter().map(|(h, p)| json!({"host_id": h, "slot": p})).collect::<Vec<_>>(),
    })))
}

/// Which model each agent stage uses, and what is on offer.
///
/// Stored in `ControlSetting`, read once per process by whoever runs agents —
/// the server for drafting, each run for scraping and enrichment. So a change
/// here lands on the next run started, and on the server's next restart.
async fn get_models(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let mut out = serde_json::Map::new();
    for (slot, key, _) in crate::agent::model_slots() {
        let v = store::get_setting(&state.db, &key).await.map_err(internal)?.unwrap_or_default();
        out.insert(slot, Value::String(v));
    }
    Ok(Json(Value::Object(out)))
}

#[derive(Deserialize)]
struct ModelsReq {
    #[serde(default)]
    models: std::collections::HashMap<String, String>,
}

/// Whether `value` may be saved as the model for `stage`: a well-formed id, a
/// provider that is set up, and a model that provider still offers. "" is
/// always fine (it means "the default"). Said now, at save, and not discovered
/// by a run that has already spent its browser session.
async fn check_stage_model(stage: &str, value: &str) -> Result<(), ApiError> {
    if value.is_empty() {
        return Ok(());
    }
    if crate::agent::normalize_model(value).is_none() {
        return Err(ApiError(StatusCode::BAD_REQUEST, format!("{value:?} is not a valid model id")));
    }
    if let Err(why) = crate::llm::parse_model_id(value).and_then(|engine| match engine {
        crate::llm::Engine::Direct { .. } => crate::llm::for_model(value).map(|_| ()),
        // Outreach and the assistant are one call from the website; the Cursor
        // CLI cannot answer it, so a Cursor id there would switch them off.
        crate::llm::Engine::Cursor { .. } if matches!(stage, "outreach" | "assistant" | "chat") => {
            Err(format!("{value} is a Cursor model; {stage} needs a provider model (provider:model)"))
        }
        crate::llm::Engine::Cursor { .. } => Ok(()),
    }) {
        return Err(ApiError(StatusCode::BAD_REQUEST, why));
    }
    // Names get retired, and a retired one saved here is a run that dies at
    // its first call with "this model is no longer available" — which is
    // worth one request now to avoid.
    if let Ok((provider, model)) = crate::llm::for_model(value) {
        if let Ok(available) = provider.list_models().await {
            if !available.is_empty() && !available.iter().any(|m| m == &model) {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    format!("{} does not offer {model} any more — pick one from the list", provider.label()),
                ));
            }
        }
    }
    Ok(())
}

/// One workspace's own models, beside what everyone else runs on.
async fn get_account_models(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    Ok(Json(json!({
        "models": store::account_stage_models(&state.db, id).await,
        "defaults": store::stage_models(&state.db).await,
    })))
}

/// Set a workspace's own models: every stage sent replaces what was there,
/// "" (or a stage left out) puts that stage back on the installation's.
/// From the workspace's next run or draft.
async fn put_account_models(
    State(state): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<ModelsReq>,
) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let mut own = std::collections::HashMap::new();
    for (slot, _, stage) in crate::agent::model_slots() {
        let value = body.models.get(&slot).map(|v| v.trim()).unwrap_or_default();
        check_stage_model(stage, value).await?;
        if !value.is_empty() {
            own.insert(slot, value.to_string());
        }
    }
    if !store::set_account_stage_models(&state.db, id, &own).await.map_err(internal)? {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such account".into()));
    }
    tracing::info!(operator = %who, account = id, stages = own.len(), "account models changed");
    Ok(Json(json!({ "ok": true, "models": own })))
}

async fn put_models(State(state): State<Admin>, headers: HeaderMap, Json(body): Json<ModelsReq>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    for (slot, key, stage) in crate::agent::model_slots() {
        let Some(raw) = body.models.get(&slot) else { continue };
        let value = raw.trim();
        check_stage_model(stage, value).await?;
        store::set_setting(&state.db, &key, value).await.map_err(internal)?;
    }
    tracing::info!(operator = %who, "models updated");
    Ok(Json(json!({ "ok": true })))
}

/// Whether runs search the web through the search API (`websearch.rs`), and
/// whether there is a key to do it with. Never the key itself.
async fn get_websearch(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    use crate::websearch::Provider;
    let raw = store::get_setting(&state.db, crate::websearch::SETTING).await.map_err(internal)?;
    let chosen = Provider::from_id(store::get_setting(&state.db, crate::websearch::PROVIDER_SETTING).await.map_err(internal)?.as_deref());
    Ok(Json(json!({
        "enabled": crate::websearch::setting_is_on(raw.as_deref()),
        "configured": chosen.has_key(),
        "setting": chosen.key(),
        "provider": chosen.id(),
        // What a workspace is charged per 1,000 searches, whoever answers.
        "charge_usd_per_1000": crate::websearch::parse_price(store::get_setting(&state.db, crate::websearch::CHARGE_SETTING).await.map_err(internal)?.as_deref()).unwrap_or(crate::websearch::DEFAULT_CHARGE_USD_PER_1000),
        "providers": Provider::ALL.iter().map(|p| json!({
            "id": p.id(),
            "label": p.label(),
            "configured": p.has_key(),
            "setting": p.key(),
            "usd_per_1000": p.fee_micros() as f64 / 1000.0,
            "results": p.per_page(),
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct WebSearchReq {
    enabled: bool,
    /// Which provider answers; left out, the one already chosen stays.
    #[serde(default)]
    provider: Option<String>,
    /// What a workspace is charged per 1,000 searches; left out, unchanged.
    #[serde(default)]
    charge_usd_per_1000: Option<f64>,
}

/// The Jev layer's price: what a workspace with the module is charged per
/// million tokens Jev reads. Whether there is a key, and what it costs us.
async fn get_jev(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let set = crate::jev::parse_price(store::get_setting(&state.db, crate::jev::CHARGE_SETTING).await.map_err(internal)?.as_deref());
    Ok(Json(json!({
        "configured": crate::jev::configured(),
        "setting": crate::jev::KEY,
        "cost_usd_per_mtoken": crate::jev::cost_usd_per_mtoken(),
        // Not set = passed through at cost.
        "charge_usd_per_mtoken": set.unwrap_or_else(crate::jev::cost_usd_per_mtoken),
        "at_cost": set.is_none(),
    })))
}

#[derive(Deserialize)]
struct JevReq {
    /// `null` = at cost, whatever that comes to be; 0 = free to the workspace.
    charge_usd_per_mtoken: Option<f64>,
}

/// From the next run of a workspace with the layer, like the models.
async fn put_jev(State(state): State<Admin>, headers: HeaderMap, Json(body): Json<JevReq>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let stored = match body.charge_usd_per_mtoken {
        None => String::new(),
        Some(v) => crate::jev::parse_price(Some(&v.to_string())).ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "a price from 0 to 100".into()))?.to_string(),
    };
    store::set_setting(&state.db, crate::jev::CHARGE_SETTING, &stored).await.map_err(internal)?;
    tracing::info!(operator = %who, price = %stored, "jev price set");
    Ok(Json(json!({ "ok": true })))
}

/// The switch. Like the models, read once by each run as it starts, so a
/// change applies to runs started from then on — which is what lets the same
/// plan be run both ways and compared.
async fn put_websearch(State(state): State<Admin>, headers: HeaderMap, Json(body): Json<WebSearchReq>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    use crate::websearch::Provider;
    let chosen = match body.provider.as_deref().map(str::trim) {
        Some(id) => Provider::ALL.into_iter().find(|p| p.id() == id).ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "no such search provider".into()))?,
        None => Provider::from_id(store::get_setting(&state.db, crate::websearch::PROVIDER_SETTING).await.map_err(internal)?.as_deref()),
    };
    // A provider with no key cannot be switched on, and choosing one while
    // the switch is on would leave every new run with no search at all.
    if body.enabled && !chosen.has_key() {
        return Err(ApiError(StatusCode::BAD_REQUEST, format!("set {} first", chosen.key())));
    }
    if let Some(price) = body.charge_usd_per_1000 {
        let price = crate::websearch::parse_price(Some(&price.to_string())).ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "a price from 0 to 1000".into()))?;
        store::set_setting(&state.db, crate::websearch::CHARGE_SETTING, &price.to_string()).await.map_err(internal)?;
    }
    store::set_setting(&state.db, crate::websearch::PROVIDER_SETTING, chosen.id()).await.map_err(internal)?;
    store::set_setting(&state.db, crate::websearch::SETTING, if body.enabled { "on" } else { "off" }).await.map_err(internal)?;
    tracing::info!(operator = %who, enabled = body.enabled, provider = chosen.id(), "web search switched");
    Ok(Json(json!({ "ok": true, "enabled": body.enabled, "provider": chosen.id() })))
}

// ---- alerts: a Slack webhook per event (`alerts.rs`) ------------------------------

async fn get_alerts(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let mut out = Vec::new();
    for (id, label, when) in crate::alerts::EVENTS {
        let sealed = store::get_setting(&state.db, &crate::alerts::setting(id)).await.map_err(internal)?.unwrap_or_default();
        let error = store::get_setting(&state.db, &format!("alert_error_{id}")).await.map_err(internal)?.unwrap_or_default();
        // Only ever a hint of the webhook: it is a credential to post with.
        out.push(json!({ "id": id, "label": label, "when": when, "set": !sealed.is_empty(), "hint": crate::slack::hint(&sealed), "error": error }));
    }
    Ok(Json(json!({ "alerts": out })))
}

#[derive(Deserialize)]
struct AlertReq {
    #[serde(default)]
    webhook: String,
}

/// Set an event's webhook; empty turns the alert off.
async fn put_alert(State(state): State<Admin>, headers: HeaderMap, Path(event): Path<String>, Json(body): Json<AlertReq>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    if !crate::alerts::known(&event) {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such alert".into()));
    }
    let sealed = if body.webhook.trim().is_empty() {
        String::new()
    } else {
        let url = crate::slack::validate_webhook(&body.webhook).map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.into()))?;
        crate::slack::seal_webhook(&url).ok_or_else(|| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "this server has no key to seal a webhook with (HUNTWELL_API_SIGNING_KEY or HUNTWELL_SESSION_SECRET)".into()))?
    };
    store::set_setting(&state.db, &crate::alerts::setting(&event), &sealed).await.map_err(internal)?;
    store::set_setting(&state.db, &format!("alert_error_{event}"), "").await.map_err(internal)?;
    tracing::info!(operator = %who, event = %event, on = !sealed.is_empty(), "alert webhook changed");
    Ok(Json(json!({ "ok": true, "set": !sealed.is_empty(), "hint": crate::slack::hint(&sealed) })))
}

/// Post a sample to the saved webhook, now, so a wrong channel is seen here.
async fn test_alert(State(state): State<Admin>, headers: HeaderMap, Path(event): Path<String>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let Some((_, label, _)) = crate::alerts::EVENTS.iter().find(|(id, _, _)| *id == event) else {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such alert".into()));
    };
    let sealed = store::get_setting(&state.db, &crate::alerts::setting(&event)).await.map_err(internal)?.unwrap_or_default();
    let url = crate::slack::open_webhook(&sealed).ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "save a webhook first".into()))?;
    let text = format!(":white_check_mark: *Huntwell alerts:* \"{label}\" will be posted here.");
    match crate::slack::send(&url, &crate::alerts::body(&text)).await {
        Ok(()) => Ok(Json(json!({ "ok": true }))),
        Err(crate::slack::SendError::Retry(why, _)) | Err(crate::slack::SendError::Permanent(why)) => Err(ApiError(StatusCode::BAD_GATEWAY, why)),
    }
}

/// The models this installation's Cursor account can actually use.
///
/// Asked of the CLI rather than hard-coded: the list changes without us, and a
/// dropdown offering a model the account cannot run is worse than a text box.
/// If the CLI is missing the field still accepts a typed id.
async fn available_models(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    // Two worlds in one list: the providers Huntwell talks to directly
    // (`provider:model`, priced from their own catalogues) and whatever the
    // Cursor CLI on this machine reports. The direct ones come first, because
    // they are the ones with a price we know and a loop we control.
    let mut out: Vec<Value> = Vec::new();
    for p in crate::llm::providers() {
        if !p.configured() {
            continue;
        }
        // Asked, not assumed. A list written here goes stale the day a
        // provider retires a name, and a stale name is a run that dies on
        // "this model is no longer available" — which is how this came to be
        // asked. The built-in list is the fallback when a provider is
        // unreachable, and says so.
        let (ids, live) = match p.list_models().await {
            Ok(ids) if !ids.is_empty() => (ids, true),
            Ok(_) => (p.models().into_iter().map(|m| m.id).collect(), false),
            Err(e) => {
                tracing::warn!("{}: could not list models ({e}) — offering the built-in list", p.id());
                (p.models().into_iter().map(|m| m.id).collect(), false)
            }
        };
        for id in ids {
            let price = p.price(&id);
            out.push(json!({
                "id": format!("{}:{}", p.id(), id),
                "label": format!("{} — {}", p.label(), id),
                "group": p.label(),
                "input_per_m": price.map(|x| x.input),
                "cached_input_per_m": price.map(|x| x.cached_input),
                "output_per_m": price.map(|x| x.output),
                "priced": price.is_some(),
                "live": live,
                "direct": true,
            }));
        }
    }
    let cursor = tokio::task::spawn_blocking(crate::agent::available_models).await.unwrap_or_default();
    for m in cursor {
        let id = m.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let label = m.get("label").and_then(Value::as_str).unwrap_or(&id).to_string();
        out.push(json!({ "id": id, "label": label, "group": "Cursor", "direct": false }));
    }
    // The kinds of plan a model can be chosen for, and the stages each has.
    let plan_types: Vec<Value> = crate::agent::PLAN_TYPES
        .iter()
        .map(|(id, name)| json!({ "id": id, "name": name, "stages": crate::agent::typed_stages(id) }))
        .collect();
    Ok(Json(json!({ "models": out, "providers": crate::llm::status(), "plan_types": plan_types })))
}

/// What a new account may build, installation-wide.
///
/// Tables and people are the product; reports and files are still experimental,
/// so they ship off. An account with nothing of its own follows this, which is
/// what makes "turn reports on for everyone" one write instead of a migration.
async fn get_features(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    Ok(Json(json!({
        "kinds": store::installation_kinds(&state.db).await,
        "all": ["prospects", "artifacts", "report", "assets"],
        "default": store::DEFAULT_KINDS,
        "modules": store::MODULES.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct KindsReq {
    #[serde(default)]
    kinds: Vec<String>,
}

async fn put_features(State(state): State<Admin>, headers: HeaderMap, Json(body): Json<KindsReq>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let kinds = store::parse_kinds(&body.kinds.join(","));
    if kinds.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "leave at least one kind on".into()));
    }
    store::set_setting(&state.db, store::KINDS_SETTING, &kinds.join(",")).await.map_err(internal)?;
    tracing::info!(operator = %who, kinds = %kinds.join(","), "installation kinds updated");
    Ok(Json(json!({ "ok": true, "kinds": kinds })))
}

async fn list_accounts(State(state): State<Admin>, headers: HeaderMap, Query(q): Query<LogQuery>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let rows = store::list_accounts_brief(&state.db, q.limit.clamp(1, 1000)).await.map_err(internal)?;
    Ok(Json(json!({ "accounts": rows, "default_usd_per_mtoken": crate::config::sell_usd_per_mtoken() })))
}

/// One account's own list. Empty puts them back on the installation default,
/// which is the difference between "this person is in the beta" and "this
/// person is explicitly held back".
async fn put_account_kinds(
    State(state): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<KindsReq>,
) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let kinds = store::parse_kinds(&body.kinds.join(","));
    store::set_account_kinds(&state.db, id, &kinds.join(",")).await.map_err(internal)?;
    tracing::info!(operator = %who, account = id, kinds = %kinds.join(","), "account kinds updated");
    Ok(Json(json!({ "ok": true, "kinds": kinds })))
}

#[derive(Deserialize)]
struct RateReq {
    /// USD per million billable tokens; `null` returns the account to the
    /// installation's rate.
    usd_per_mtoken: Option<f64>,
}

/// What one account (a workspace, so everyone working in it) is charged per
/// million tokens. Applies to tokens billed from now on.
async fn put_account_rate(
    State(state): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<RateReq>,
) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    if let Some(r) = body.usd_per_mtoken {
        // Zero would make runs free and a typo of 5000 would drain a wallet in
        // one call; both are refused rather than saved.
        if !r.is_finite() || r <= 0.0 || r > 1000.0 {
            return Err(ApiError(StatusCode::BAD_REQUEST, "the rate must be more than $0 and at most $1,000 per million tokens".into()));
        }
    }
    let rate = body.usd_per_mtoken.map(|r| (r * 10_000.0).round() / 10_000.0);
    if !store::set_sell_rate(&state.db, id, rate).await.map_err(internal)? {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such account".into()));
    }
    let effective = store::effective_sell_rate(rate);
    tracing::info!(operator = %who, account = id, rate = ?rate, effective, "account token rate changed");
    Ok(Json(json!({ "ok": true, "sell_usd_per_mtoken": rate, "effective_usd_per_mtoken": effective })))
}

#[derive(Deserialize)]
struct ConnectedLoginsReq {
    on: bool,
}

/// Turn connected logins on or off for one workspace.
///
/// Operator-only and per workspace, because the feature hands a real browser a
/// customer's real credentials. It is off for everyone until someone decides
/// otherwise — there is deliberately no "on for all" switch here.
/// Turn two-factor off for an account whose owner lost their device. The
/// operator's own session is the authority here; the person then signs in
/// with their password and can set a new device up.
async fn reset_account_mfa(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let acc = store::get_account(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such account".into()))?;
    crate::identity::disable_mfa(&acc.email, acc.account_id, &state.db).await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    tracing::info!("two-factor reset for account {} by operator {who}", acc.account_id);
    Ok(Json(json!({ "ok": true })))
}

/// Email someone a password reset — for a person who cannot sign in and is
/// unsure how to start one (a password their browser made up and kept, say).
/// Exactly what "Forgot your password?" sends (`issue_password_reset`: a code
/// and a one-click link, good for a day, to the account's own address), so the
/// operator never sees or sets a password, and it only works for whoever reads
/// that inbox.
async fn send_password_reset(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let acc = store::get_account(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such account".into()))?;
    crate::web::auth::issue_password_reset(&state.db, &acc.email).await.map_err(internal)?;
    tracing::info!(operator = %who, account = acc.account_id, "password reset emailed by an operator");
    Ok(Json(json!({ "ok": true, "email": acc.email })))
}

// ---- support -------------------------------------------------------------------
//
// The inbox for the support bubble (`web::support`, `crate::support`): every
// chat, newest activity first; one chat with who it is from; reply, close,
// reopen. And the Slack app that makes every chat a thread in the operators'
// channel, answerable there (`support::slack`); its tokens sealed.

#[derive(Deserialize)]
struct InboxQuery {
    #[serde(default)]
    status: String,
}

/// The Slack setting as the page shows it: whether it is connected, to which
/// channel, where Slack should send replies, and when it last did. Never a
/// token or the signing secret.
async fn support_slack_state(state: &Admin) -> Value {
    use crate::support::slack as ss;
    let get = |k: &'static str| async move { store::get_setting(&state.db, k).await.ok().flatten().unwrap_or_default() };
    let request_url = ss::request_url();
    json!({
        "set": !get(ss::BOT_TOKEN_KEY).await.trim().is_empty() && !get(ss::CHANNEL_KEY).await.trim().is_empty(),
        "label": get(ss::LABEL_KEY).await,
        "channel": get(ss::CHANNEL_KEY).await,
        "replies": !get(ss::SIGNING_KEY).await.trim().is_empty(),
        "heard_at": Some(get(ss::HEARD_KEY).await).filter(|h| !h.is_empty()),
        "request_url": request_url,
        "manifest": ss::manifest(request_url.as_deref()),
    })
}

async fn support_inbox(State(state): State<Admin>, headers: HeaderMap, Query(q): Query<InboxQuery>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let status = if q.status.is_empty() { "open" } else { q.status.as_str() };
    let rows = store::support_inbox(&state.db, status, 300).await.map_err(internal)?;
    let unread = store::support_unread_count(&state.db).await.map_err(internal)?;
    Ok(Json(json!({ "rows": rows, "unread": unread, "slack": support_slack_state(&state).await })))
}

/// One chat, its messages, and who the person is in Huntwell. Opening it
/// marks it read.
async fn support_chat(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let c = store::support_get(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such chat".into()))?;
    let messages = store::support_messages(&state.db, id, 0).await.map_err(internal)?;
    store::support_operator_seen(&state.db, id).await.map_err(internal)?;
    let mut customer = Value::Null;
    if let Some(a) = c.account_id {
        if let Some(acc) = store::get_account(&state.db, a).await.map_err(internal)? {
            let ws_id = c.workspace_id.unwrap_or(a);
            let ws = store::get_account(&state.db, ws_id).await.map_err(internal)?;
            let usage = store::ensure_usage(&state.db, ws_id).await.ok();
            let plans = store::list_plans(&state.db, ws_id).await.map(|p| p.len()).unwrap_or(0);
            let runs = store::list_executions(&state.db, ws_id, None, 5).await.unwrap_or_default();
            customer = json!({
                "account_id": acc.account_id,
                "email": acc.email,
                "name": acc.display_name,
                "joined": acc.created_at,
                "two_factor": acc.mfa_enabled_at.is_some(),
                "workspace_id": ws_id,
                "workspace": ws.map(|w| w.workspace_name).unwrap_or_default(),
                "own_workspace": ws_id == a,
                "credits_usd": usage.map(|u| u.credits_usd),
                "plans": plans,
                "runs": runs.iter().map(|r| json!({
                    "id": r.execution_id, "plan": r.source, "status": r.status, "started_at": r.started_at,
                })).collect::<Vec<_>>(),
            });
        }
    }
    Ok(Json(json!({ "conversation": c, "messages": messages, "customer": customer })))
}

/// One screenshot from a chat, for the operator.
async fn support_image(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Response, ApiError> {
    require(&state, &headers).await?;
    let (_, content_type, bytes) = store::support_image(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such image".into()))?;
    Ok(([(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "private, max-age=86400, immutable".to_string())], bytes).into_response())
}

#[derive(Deserialize)]
struct SupportReply {
    body: String,
}

async fn support_reply(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>, Json(b): Json<SupportReply>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let body = b.body.trim();
    if body.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "write a reply first".into()));
    }
    if body.chars().count() > store::SUPPORT_BODY_MAX {
        return Err(ApiError(StatusCode::BAD_REQUEST, format!("a reply can be at most {} characters", store::SUPPORT_BODY_MAX)));
    }
    let c = store::support_get(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such chat".into()))?;
    let msg = store::support_operator_reply(&state.db, id, &who, body, &[], None).await.map_err(internal)?;
    // Decided on the chat as it was before this reply: whether the person
    // has been looking at it lately.
    let emailed = match crate::support::email_reply_if_away(&state.db, &c, body).await {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(conversation_id = id, "support reply not emailed: {e:#}");
            false
        }
    };
    tracing::info!(operator = %who, conversation_id = id, emailed, "support reply sent");
    Ok(Json(json!({ "message": msg, "emailed": emailed })))
}

#[derive(Deserialize)]
struct SupportStatus {
    open: bool,
}

async fn support_status(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>, Json(b): Json<SupportStatus>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let c = store::support_get(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such chat".into()))?;
    if c.status == "ended" {
        return Err(ApiError(StatusCode::BAD_REQUEST, "they ended this chat themselves. If they write again, it will be a new chat.".into()));
    }
    if !store::support_set_status(&state.db, id, b.open, &who).await.map_err(internal)? {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such chat".into()));
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SupportSlack {
    /// Disconnect: forget the token, the signing secret and the channel.
    #[serde(default)]
    off: bool,
    /// The bot token (`xoxb-…`). Empty keeps the saved one.
    #[serde(default)]
    bot_token: String,
    /// The app's signing secret. Empty keeps the saved one.
    #[serde(default)]
    signing_secret: String,
    #[serde(default)]
    channel: String,
}

async fn put_support_slack(State(state): State<Admin>, headers: HeaderMap, Json(b): Json<SupportSlack>) -> Result<Json<Value>, ApiError> {
    use crate::support::slack as ss;
    let who = require(&state, &headers).await?;
    let bad = |m: &str| ApiError(StatusCode::BAD_REQUEST, m.into());
    if b.off {
        for k in [ss::BOT_TOKEN_KEY, ss::SIGNING_KEY, ss::CHANNEL_KEY, ss::LABEL_KEY, ss::HEARD_KEY] {
            store::set_setting(&state.db, k, "").await.map_err(internal)?;
        }
        tracing::info!(operator = %who, "support Slack disconnected");
        return Ok(Json(support_slack_state(&state).await));
    }
    // A secret left blank keeps the saved one, so changing the channel does
    // not mean pasting both again.
    let saved = match ss::config(&state.db).await {
        Ok(c) => Some(c),
        Err(_) => None,
    };
    let bot = match b.bot_token.trim() {
        "" => saved.as_ref().map(|c| c.bot.clone()).ok_or_else(|| bad("paste the bot token (xoxb-…)"))?,
        t if ss::valid_bot_token(t) => t.to_string(),
        _ => return Err(bad("the bot token starts xoxb-. It is on the app's OAuth & Permissions page.")),
    };
    let signing = match b.signing_secret.trim() {
        "" => saved.as_ref().map(|c| c.signing.clone()).filter(|s| !s.is_empty()).ok_or_else(|| bad("paste the signing secret"))?,
        t if ss::valid_signing_secret(t) => t.to_string(),
        _ => return Err(bad("the signing secret is the 32-character value under Basic Information → App Credentials (not the client secret or a token).")),
    };
    let channel = b.channel.trim().to_uppercase();
    if !ss::valid_channel(&channel) {
        return Err(bad("paste the channel ID (it starts with C). In Slack, open the channel's details; the ID is at the bottom."));
    }
    let label = ss::check(&bot, &channel).await.map_err(|e| ApiError(StatusCode::BAD_REQUEST, e))?;
    let seal = |t: &str| {
        crate::web::signing::seal_secret(t).ok_or_else(|| {
            ApiError(StatusCode::SERVICE_UNAVAILABLE, "this admin has no key to seal the secrets with (HUNTWELL_SESSION_SECRET is not set here)".into())
        })
    };
    store::set_setting(&state.db, ss::BOT_TOKEN_KEY, &seal(&bot)?).await.map_err(internal)?;
    store::set_setting(&state.db, ss::SIGNING_KEY, &seal(&signing)?).await.map_err(internal)?;
    store::set_setting(&state.db, ss::CHANNEL_KEY, &channel).await.map_err(internal)?;
    store::set_setting(&state.db, ss::LABEL_KEY, &label).await.map_err(internal)?;
    tracing::info!(operator = %who, channel = %label, "support Slack connected");
    Ok(Json(support_slack_state(&state).await))
}

async fn test_support_slack(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    use crate::support::slack as ss;
    require(&state, &headers).await?;
    let cfg = match ss::config(&state.db).await {
        Ok(c) => c,
        Err(ss::NoConfig::NotSet) => return Err(ApiError(StatusCode::BAD_REQUEST, "Slack is not connected".into())),
        Err(ss::NoConfig::Broken(why)) => return Err(ApiError(StatusCode::BAD_REQUEST, why.into())),
    };
    let text = "*Huntwell support* is connected. Each new support chat starts a thread here; reply in the thread to answer.";
    ss::post(&cfg, text, None, false).await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e.message().to_string()))?;
    Ok(Json(json!({ "ok": true })))
}

// ---- schedule -----------------------------------------------------------------
//
// Every scheduled plan in the installation, the runs it will start in the next
// `hours`, and how long each is expected to take: the plan's own average over
// its last ten finished runs, else a default for its effort. Plus what is
// running now and the run capacity, so a pile-up shows before it happens.

/// Minutes a run of this effort takes when the plan has no history yet.
fn default_minutes(effort: &str) -> f64 {
    match store::normalize_effort(effort).as_str() {
        "quick" => 5.0,
        "thorough" => 30.0,
        "exhaustive" => 60.0,
        _ => 15.0,
    }
}

async fn schedule(State(state): State<Admin>, headers: HeaderMap, Query(q): Query<std::collections::HashMap<String, String>>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let hours: i64 = q.get("hours").and_then(|h| h.parse().ok()).unwrap_or(24).clamp(1, 24 * 14);
    let now = chrono::Utc::now();
    let plans = store::all_scheduled_plans(&state.db).await.map_err(internal)?;
    let running = store::active_runs_all(&state.db).await.map_err(internal)?;
    let capacity = store::run_capacity(&state.db).await.map_err(internal)?;
    Ok(Json(schedule_view(&plans, &running, capacity, now, hours)))
}

/// The schedule page's data, from what the database said: each plan's runs in
/// the window with their expected length, and the most expected at once.
pub(crate) fn schedule_view(
    plans: &[store::ScheduledPlan],
    running: &[(i64, i64, String, String, chrono::DateTime<chrono::Utc>)],
    capacity: i64,
    now: chrono::DateTime<chrono::Utc>,
    hours: i64,
) -> Value {
    let to = now + chrono::Duration::hours(hours);
    let mut runs: Vec<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)> = Vec::new();
    let out: Vec<Value> = plans
        .iter()
        .map(|p| {
            let (minutes, basis) = match p.avg_minutes {
                Some(m) if p.runs_measured > 0 => (m.clamp(1.0, 24.0 * 60.0), format!("average of its last {} run{}", p.runs_measured, if p.runs_measured == 1 { "" } else { "s" })),
                _ => (default_minutes(&p.effort), format!("{} effort, no runs yet", store::normalize_effort(&p.effort))),
            };
            let fires = store::fires_between(&p.schedule_time, &p.schedule_days, &p.timezone, now, to);
            for f in &fires {
                runs.push((*f, *f + chrono::Duration::seconds((minutes * 60.0) as i64)));
            }
            json!({
                "plan_id": p.plan_id,
                "account_id": p.account_id,
                "plan": p.plan,
                "owner": p.owner_email,
                "timezone": p.timezone,
                "schedule_time": p.schedule_time,
                "schedule_days": p.schedule_days,
                "next_run_at": p.next_run_at.map(|t| t.to_rfc3339()),
                "effort": store::normalize_effort(&p.effort),
                "est_minutes": (minutes * 10.0).round() / 10.0,
                "est_basis": basis,
                "last_status": p.last_status,
                "last_started_at": p.last_started_at.map(|t| t.to_rfc3339()),
                "fires": fires.iter().map(|t| t.to_rfc3339()).collect::<Vec<_>>(),
            })
        })
        .collect();
    // The most scheduled runs expected at once in the window — the number to
    // hold against the capacity.
    let mut edges: Vec<(chrono::DateTime<chrono::Utc>, i32)> = runs.iter().flat_map(|(s, e)| [(*s, 1), (*e, -1)]).collect();
    edges.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let (mut live, mut peak, mut peak_at) = (0, 0, None);
    for (t, d) in edges {
        live += d;
        if live > peak {
            peak = live;
            peak_at = Some(t);
        }
    }
    json!({
        "now": now.to_rfc3339(),
        "until": to.to_rfc3339(),
        "hours": hours,
        "capacity": capacity,
        "peak": peak,
        "peak_at": peak_at.map(|t| t.to_rfc3339()),
        "plans": out,
        "running": running.iter().map(|(id, plan_id, plan, status, started)| json!({
            "execution_id": id, "plan_id": plan_id, "plan": plan, "status": status, "started_at": started.to_rfc3339(),
        })).collect::<Vec<_>>(),
    })
}

// ---- waitlist & invitations ---------------------------------------------------
//
// Huntwell is invite-only (`config::open_signup`). People ask to join from the
// sign-up page and land here; an operator invites them — or anyone else, by
// address — and they get an email with a single-use link bound to that
// address. Only the token's hash is stored, so the link is shown to the
// operator once, in the response, to copy if the email does not arrive.

async fn list_waitlist(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let rows = store::list_waitlist(&state.db, 500).await.map_err(internal)?;
    Ok(Json(json!({ "rows": rows, "open_signup": crate::config::open_signup() })))
}

#[derive(Deserialize)]
struct InviteReq {
    email: String,
    #[serde(default)]
    name: String,
    /// Free credit to add once they have signed up; 0 = none.
    #[serde(default)]
    credit_usd: f64,
}

/// Dollars of promised sign-up credit as micros: nothing, or up to $1,000.
fn signup_credit_micros(usd: f64) -> Result<i64, ApiError> {
    if !usd.is_finite() || usd < 0.0 || usd > 1_000.0 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "sign-up credit is between $0 and $1,000".into()));
    }
    Ok((usd * 100.0).round() as i64 * 10_000)
}

#[derive(Deserialize)]
struct SignupCreditReq {
    usd: f64,
}

/// Promise, change or (with 0) withdraw the credit an invited person gets a
/// minute after their account is verified. Not once it has been granted.
async fn put_signup_credit(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>, Json(req): Json<SignupCreditReq>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let micros = signup_credit_micros(req.usd)?;
    store::get_waitlist(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such request".into()))?;
    if !store::set_signup_credit(&state.db, id, micros).await.map_err(internal)? {
        return Err(ApiError(StatusCode::CONFLICT, "their sign-up credit was already added; use Credits on their account to add more".into()));
    }
    tracing::warn!(operator = %who, waitlist = id, usd = micros as f64 / 1e6, "sign-up credit set");
    Ok(Json(json!({ "ok": true })))
}

/// Where an invitation link points. Without the website's address there is
/// nothing to link to; say so rather than email someone a link that goes nowhere.
fn invite_link_base() -> Result<String, ApiError> {
    crate::config::get("HUNTWELL_PUBLIC_URL")
        .map(|b| b.trim().trim_end_matches('/').to_string())
        .filter(|b| !b.is_empty())
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "set HUNTWELL_PUBLIC_URL for the admin so invitation links know where the website is".into()))
}

/// Issue a fresh invitation to `email` — replacing any earlier link — and
/// queue the email. Shared by "Invite someone", Approve and Resend.
async fn send_signup_invite(state: &Admin, who: &str, email: &str, name: &str) -> Result<Json<Value>, ApiError> {
    let bad = |m: &str| ApiError(StatusCode::BAD_REQUEST, m.to_string());
    let email = email.trim().to_lowercase();
    if email.len() < 3 || !email.contains('@') || email.contains(char::is_whitespace) || email.len() > 320 {
        return Err(bad("a valid email address is required"));
    }
    let name = name.trim();
    if name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err(bad("the name must be under 80 characters, on one line"));
    }
    let base = invite_link_base()?;
    let token = store::new_invite_token();
    let row = store::invite_to_signup(&state.db, &email, name, who, &store::sha256_hex(&token), store::SIGNUP_INVITE_DAYS)
        .await
        .map_err(|e| ApiError(StatusCode::CONFLICT, format!("{e:#}")))?;
    let link = format!("{base}/signup?invite={token}");
    let msg = crate::mail::signup_invite(&row.name, &link, store::SIGNUP_INVITE_DAYS);
    let emailed = match store::queue_mail(&state.db, None, &row.email, "signup_invite", &msg).await {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!("invitation for {} not queued: {e:#}", row.email);
            false
        }
    };
    tracing::info!(operator = %who, email = %row.email, "sign-up invitation sent");
    Ok(Json(json!({ "ok": true, "row": row, "link": link, "emailed": emailed })))
}

async fn invite_signup(State(state): State<Admin>, headers: HeaderMap, Json(req): Json<InviteReq>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let micros = signup_credit_micros(req.credit_usd)?;
    let sent = send_signup_invite(&state, &who, &req.email, &req.name).await?;
    if micros > 0 {
        if let Some(id) = sent.0["row"]["waitlist_id"].as_i64() {
            store::set_signup_credit(&state.db, id, micros).await.map_err(internal)?;
        }
    }
    Ok(sent)
}

/// Approve someone off the waitlist — or resend an invitation, which is the
/// same thing: a new link, and the old one stops working.
async fn approve_waitlist(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let row = store::get_waitlist(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such request".into()))?;
    send_signup_invite(&state, &who, &row.email, &row.name).await
}

/// Remind an invited person that their invitation is waiting. The email
/// carries a new link (only the old one's hash was kept), so the earlier one
/// stops working; their promised credit and everything else stay as they are.
async fn remind_waitlist(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let base = invite_link_base()?;
    let token = store::new_invite_token();
    let row = store::remind_signup(&state.db, id, &store::sha256_hex(&token), store::SIGNUP_INVITE_DAYS)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::CONFLICT, "only someone with an open invitation can be reminded".into()))?;
    let link = format!("{base}/signup?invite={token}");
    let msg = crate::mail::signup_reminder(&row.name, &link, store::SIGNUP_INVITE_DAYS);
    let emailed = match store::queue_mail(&state.db, None, &row.email, "signup_reminder", &msg).await {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!("reminder for {} not queued: {e:#}", row.email);
            false
        }
    };
    tracing::info!(operator = %who, email = %row.email, reminders = row.reminders, "sign-up reminder sent");
    Ok(Json(json!({ "ok": true, "row": row, "link": link, "emailed": emailed, "reminder": true })))
}

async fn decline_waitlist(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    if !store::decline_waitlist(&state.db, id).await.map_err(internal)? {
        return Err(ApiError(StatusCode::CONFLICT, "only a waiting or invited request can be declined".into()));
    }
    tracing::info!(operator = %who, waitlist = id, "waitlist request declined");
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct DeleteReq {
    /// The address, typed by the operator. Checked here as well as in the
    /// page, so a stray request cannot delete anyone.
    confirm: String,
}

/// Delete a waitlist request — and, when it became an account, that account
/// and everything in it: plans, results, runs, files, keys, outreach, credits,
/// billing records and the sign-in itself. Unrecoverable.
async fn delete_waitlist(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>, Json(req): Json<DeleteReq>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let row = store::get_waitlist(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such request".into()))?;
    if !req.confirm.trim().eq_ignore_ascii_case(row.email.trim()) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "type the email address exactly to confirm".into()));
    }
    let Some(account_id) = row.account_id else {
        store::delete_waitlist(&state.db, id).await.map_err(internal)?;
        tracing::warn!(operator = %who, waitlist = id, email = %row.email, "waitlist request deleted");
        return Ok(Json(json!({ "ok": true, "account_deleted": false })));
    };
    match purge(&state, &who, account_id).await? {
        Some(done) => Ok(Json(done)),
        None => {
            // The account went some other way; the request is all that is left.
            store::delete_waitlist(&state.db, id).await.map_err(internal)?;
            Ok(Json(json!({ "ok": true, "account_deleted": false })))
        }
    }
}

/// Delete an account from the accounts table, for someone who never came
/// through the waitlist (an early account, a teammate's invitation). The same
/// delete, behind the same typed address.
async fn delete_account(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>, Json(req): Json<DeleteReq>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let acc = store::get_account(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such account".into()))?;
    if !req.confirm.trim().eq_ignore_ascii_case(acc.email.trim()) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "type the email address exactly to confirm".into()));
    }
    match purge(&state, &who, id).await? {
        Some(done) => Ok(Json(done)),
        None => Err(ApiError(StatusCode::NOT_FOUND, "no such account".into())),
    }
}

/// An account and everything in it, then its stored files and its sign-in.
/// `None` when there was no such account.
async fn purge(state: &Admin, who: &str, account_id: i64) -> Result<Option<Value>, ApiError> {
    match store::purge_account(&state.db, account_id).await.map_err(internal)? {
        store::Purge::NotFound => Ok(None),
        store::Purge::Busy(n) => Err(ApiError(
            StatusCode::CONFLICT,
            format!("they have {n} run(s) queued or running — cancel those (or wait for them to finish), then delete"),
        )),
        store::Purge::Done { email, plans, object_keys } => {
            // After the commit: the rows are gone either way, and a file or a
            // sign-in left behind is logged rather than undoing the delete.
            let mut files_left = 0;
            for key in &object_keys {
                if let Err(e) = crate::objstore::delete(key).await {
                    files_left += 1;
                    tracing::warn!(account_id, key, "stored file not removed: {e:#}");
                }
            }
            let identity_removed = match crate::identity::delete_user(&email).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(account_id, "sign-in not removed from the user pool: {e:#}");
                    false
                }
            };
            tracing::warn!(operator = %who, account_id, email = %email, plans, files = object_keys.len(), "account deleted with all its data");
            Ok(Some(json!({
                "ok": true,
                "account_deleted": true,
                "plans": plans,
                "files": object_keys.len(),
                "files_left": files_left,
                "identity_removed": identity_removed,
            })))
        }
    }
}

#[derive(Deserialize)]
struct GrantReq {
    usd: f64,
    /// Shown to them in the email, as a note from Huntwell.
    #[serde(default)]
    note: String,
}

/// Add free credit to an account's wallet, and email its owner. Recorded as a
/// grant (`credit_purchase.kind`), never as a payment.
async fn grant_credits(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>, Json(req): Json<GrantReq>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let bad = |m: &str| ApiError(StatusCode::BAD_REQUEST, m.to_string());
    if !req.usd.is_finite() || req.usd < 0.01 || req.usd > 10_000.0 {
        return Err(bad("the amount is between $0.01 and $10,000"));
    }
    let note = req.note.trim();
    if note.chars().count() > 500 {
        return Err(bad("keep the note under 500 characters"));
    }
    store::get_account(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::NOT_FOUND, "no such account".into()))?;
    let micros = (req.usd * 100.0).round() as i64 * 10_000;
    store::apply_credit_grant(&state.db, id, micros, note, &who).await.map_err(internal)?;
    crate::web::billing::announce_credit(&state.db, id, micros, crate::mail::CreditKind::Grant, note).await;
    let usage = store::ensure_usage(&state.db, id).await.map_err(internal)?;
    tracing::warn!(operator = %who, account = id, usd = micros as f64 / 1e6, "free credit added");
    Ok(Json(json!({ "ok": true, "credits_usd": usage.credits_usd })))
}

async fn put_account_connected_logins(
    State(state): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<ConnectedLoginsReq>,
) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    store::set_connected_logins(&state.db, id, body.on).await.map_err(internal)?;
    // Logged either way: granting this is the interesting event, and revoking it
    // is what someone will want to find afterwards.
    tracing::info!(operator = %who, account = id, on = body.on, "connected logins changed");
    Ok(Json(json!({ "ok": true, "connected_logins": body.on })))
}

#[derive(Deserialize)]
struct ModulesReq {
    modules: Vec<String>,
}

/// Switch a workspace's optional modules (the built-in CRM, …) on or off.
async fn put_account_modules(
    State(state): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<ModulesReq>,
) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let modules = store::set_account_modules(&state.db, id, &body.modules)
        .await
        .map_err(|_| ApiError(StatusCode::NOT_FOUND, "no such account".into()))?;
    tracing::info!(operator = %who, account = id, modules = %modules.join(","), "modules changed");
    Ok(Json(json!({ "ok": true, "modules": modules })))
}

#[derive(Deserialize)]
struct RoutingReq {
    strategy: String,
    #[serde(default)]
    pinned_host_id: Option<i64>,
    #[serde(default)]
    pinned_slot: Option<String>,
}

async fn put_routing(State(state): State<Admin>, headers: HeaderMap, Json(req): Json<RoutingReq>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    if !matches!(req.strategy.as_str(), "random" | "round_robin" | "pinned") {
        return Err(ApiError(StatusCode::BAD_REQUEST, "strategy must be random | round_robin | pinned".into()));
    }
    store::set_setting(&state.db, "routing_strategy", &req.strategy).await.map_err(internal)?;
    if let Some(h) = req.pinned_host_id {
        store::set_setting(&state.db, "pinned_host_id", &h.to_string()).await.map_err(internal)?;
    }
    if let Some(p) = req.pinned_slot {
        store::set_setting(&state.db, "pinned_slot", &p).await.map_err(internal)?;
    }
    Ok(Json(json!({ "ok": true })))
}

// ---- runs / overview -------------------------------------------------------

#[derive(Deserialize)]
struct RunsQuery {
    host_id: Option<i64>,
    slot: Option<String>,
    #[serde(default = "default_limit")]
    limit: i64,
}
fn default_limit() -> i64 {
    50
}

async fn recent_executions(State(state): State<Admin>, headers: HeaderMap, Query(q): Query<RunsQuery>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let rows = store::recent_executions_admin(&state.db, q.host_id, q.slot.as_deref(), q.limit).await.map_err(internal)?;
    let rows: Vec<Value> = rows.iter().map(execution_money).collect();
    Ok(Json(json!({ "executions": rows })))
}

/// A run with what it earned: what the customer was charged, what it cost us,
/// and the difference.
///
/// The charge is the same sum the customer sees — billed tokens at the sell
/// rate. Our cost is the real one when the run recorded it: a direct-provider
/// stage prices every call from its own provider's table as it goes, and
/// Cursor reports a figure on usage-based plans. Only a run that recorded
/// nothing falls back to an estimate, which is marked as one — and that
/// estimate can only use the scrape model's rate, so a run whose stages used
/// different models is approximate by construction.
fn execution_money(r: &store::AdminExecutionRow) -> Value {
    let charged = store::tokens_to_usd_micros_at(r.input_tokens + r.output_tokens, store::effective_sell_rate(r.sell_rate));
    let (cost, basis) = if r.cost_usd_micros > 0 {
        (Some(r.cost_usd_micros), "reported")
    } else {
        let est = crate::model_catalog::estimate_cost_micros(
            &r.model_scrape,
            r.input_tokens,
            r.output_tokens,
            r.cache_read_tokens,
            r.cache_write_tokens,
        );
        (est, if est.is_some() { "estimated" } else { "unknown" })
    };
    let mut v = serde_json::to_value(r).unwrap_or_else(|_| json!({}));
    v["charged_usd_micros"] = json!(charged);
    v["cost_usd_micros"] = json!(cost);
    v["cost_basis"] = json!(basis);
    v["profit_usd_micros"] = json!(cost.map(|c| charged - c));
    v
}

#[derive(Deserialize)]
struct DebugQuery {
    #[serde(default)]
    q: String,
}

/// Runs to pick from in the plan debugger: the newest, or the ones a search
/// names (a run number, a plan number, or words from a plan's name or a
/// workspace's email).
async fn debug_runs(State(state): State<Admin>, headers: HeaderMap, Query(q): Query<DebugQuery>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    Ok(Json(json!({ "runs": store::debug_runs(&state.db, &q.q, 100).await.map_err(internal)? })))
}

/// Everything about how one run went, as one document: the run, the plan as
/// it is configured, the settings in force, a reading of the log
/// (`debug::digest`), what was kept and turned away, and the log itself. It is
/// what the debugger shows and what its Export button saves.
///
/// Unscoped by account, like the log viewer: this is the operator's view. It
/// holds a customer's prompts and the people a run found, so the file is
/// handled like any other customer data. No secret is in it: keys and the
/// Slack webhook are not part of a plan's configuration as read here.
async fn debug_run(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let Some(mut bundle) = store::debug_bundle(&state.db, id).await.map_err(internal)? else {
        return Err(crate::web::not_found("no such run"));
    };
    let account_id = bundle["run"]["account_id"].as_i64().unwrap_or(0);
    let plan_id = bundle["run"]["plan_id"].as_i64().unwrap_or(0);
    let plan = store::get_plan(&state.db, account_id, plan_id).await.map_err(internal)?;
    let lines = store::list_execution_logs(&state.db, id, 0, 20_000).await.map_err(internal)?;
    let text: Vec<String> = lines.iter().map(|l| l.line.clone()).collect();
    let search_setting = store::get_setting(&state.db, crate::websearch::SETTING).await.map_err(internal)?;
    // The provider chosen now: a run started before a change used the other
    // (its trail says which: a Google results address is Serper's).
    let search_provider = crate::websearch::Provider::from_id(store::get_setting(&state.db, crate::websearch::PROVIDER_SETTING).await.map_err(internal)?.as_deref());
    bundle["exported_at"] = json!(chrono::Utc::now());
    bundle["settings"] = json!({
        "stage_models": store::stage_models(&state.db).await,
        "web_search_switch": crate::websearch::setting_is_on(search_setting.as_deref()),
        "web_search_provider": search_provider.id(),
        "web_search_key_set": search_provider.has_key(),
        "web_search_usd_per_1000": search_provider.fee_micros() as f64 / 1000.0,
        "sell_usd_per_mtoken": store::effective_sell_rate(bundle["workspace"]["sell_usd_per_mtoken"].as_f64()),
    });
    bundle["must_haves"] = json!(plan.as_ref().map(|p| json!({
        "stored": p.require_contact,
        "ticked": crate::require::parse(&p.require_contact),
        "collects": crate::require::collects(p),
        "any_of": crate::require::any_of(&p.require_contact),
        "personal_email_only": crate::require::personal_only_plan(p),
        "one_result_per_person": crate::require::per_person(p),
    })));
    bundle["plan"] = json!(plan);
    let digest = super::debug::digest(&text);
    // The same measures for this plan's latest runs, so one run can be held
    // against the others: what changed, and whether it helped.
    let mut plan_runs: Vec<Value> = Vec::new();
    for mut other in store::debug_plan_runs(&state.db, plan_id, 12).await.map_err(internal)? {
        let other_id = other["execution_id"].as_i64().unwrap_or(0);
        let counts = if other_id == id {
            digest["counts"].clone()
        } else {
            let log = store::list_execution_logs(&state.db, other_id, 0, 20_000).await.map_err(internal)?;
            super::debug::digest(&log.into_iter().map(|l| l.line).collect::<Vec<_>>())["counts"].clone()
        };
        for key in ["agent_calls", "tool_calls", "searches", "pages_opened", "lookups", "problems"] {
            other[key] = counts[key].clone();
        }
        plan_runs.push(other);
    }
    bundle["plan_runs"] = json!(plan_runs);
    bundle["digest"] = digest;
    bundle["log"] = json!(lines.iter().map(|l| json!({ "seq": l.seq, "ts": l.ts, "stream": l.stream, "line": l.line })).collect::<Vec<_>>());
    Ok(Json(bundle))
}

/// Everything one run printed, for the admin's log viewer.
///
/// Unscoped by account on purpose — this is the operator's view, and the
/// question it answers is "why did that run fail", which is usually somebody
/// else's run. The same lines a customer sees on their run page, plus the
/// stderr ones their page filters out, which is where the reason usually is.
/// Every workspace's plans, for the Logs page: which there are, whose, and
/// how each one's last run went. Starting one is `run_plan`.
async fn admin_plans(State(state): State<Admin>, headers: HeaderMap, Query(q): Query<DebugQuery>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    Ok(Json(json!({ "plans": store::admin_plans(&state.db, &q.q, 200).await.map_err(internal)? })))
}

/// One plan as the operator works on it: whose it is, what it requires of a
/// result (and what it could), and its run in progress or its last.
async fn admin_plan(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let mut row = store::admin_plans(&state.db, &id.to_string(), 500)
        .await
        .map_err(internal)?
        .into_iter()
        .find(|p| p["plan_id"].as_i64() == Some(id))
        .ok_or_else(|| crate::web::not_found("no such plan"))?;
    let account_id = row["account_id"].as_i64().unwrap_or(0);
    let plan = store::get_plan(&state.db, account_id, id).await.map_err(internal)?.ok_or_else(|| crate::web::not_found("no such plan"))?;
    row["brief"] = json!(plan.description);
    row["settings"] = json!({
        "target": plan.target_prospects, "effort": store::normalize_effort(&plan.effort), "iterations": plan.iterations,
        "schedule_enabled": plan.schedule_enabled, "scrape_prompt": plan.scrape_prompt, "enrich_prompt": plan.enrich_prompt,
    });
    row["ready"] = json!(store::plan_ready(&plan).is_ok());
    row["must_haves"] = json!({
        "stored": plan.require_contact,
        "any_of": crate::require::any_of(&plan.require_contact),
        "ticked": crate::require::parse(&plan.require_contact),
        "collects": crate::require::collects(&plan),
    });
    Ok(Json(row))
}

/// What an operator may change on a workspace's plan. Anything absent stays
/// as it is.
#[derive(Deserialize)]
struct AdminPlanBody {
    #[serde(default)]
    target: Option<i64>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    iterations: Option<i64>,
    #[serde(default)]
    schedule_enabled: Option<bool>,
    #[serde(default)]
    scrape_prompt: Option<String>,
    #[serde(default)]
    enrich_prompt: Option<String>,
}

/// Prompts an operator writes are held to the same size a draft's are.
const ADMIN_PROMPT_MAX: usize = 24 * 1024;

/// Change a workspace's plan for them: how many results it aims for, how hard
/// it looks, how many rounds, whether its schedule is on, and the search and
/// lookup prompts themselves (where an inefficient plan usually goes wrong: a
/// step that sends every lookup to a site that will not load). Held to the
/// plan's own validation (`web::api::validate_plan`); applies from its next
/// run. An edited search prompt is a new plan shape, so candidates saved under
/// the old one are not carried over (`pipeline::plan_shape`).
async fn put_admin_plan(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>, Json(b): Json<AdminPlanBody>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let account_id = store::plan_owner(&state.db, id).await.map_err(internal)?.ok_or_else(|| crate::web::not_found("no such plan"))?;
    let mut sc = store::get_plan(&state.db, account_id, id).await.map_err(internal)?.ok_or_else(|| crate::web::not_found("no such plan"))?;
    let mut changed: Vec<&str> = Vec::new();
    if let Some(t) = b.target.map(|t| t.clamp(0, 500) as i32).filter(|t| *t != sc.target_prospects) {
        sc.target_prospects = t;
        changed.push("target");
    }
    // Effort sets the rounds too, so it goes first and only when it changes:
    // rounds given with it are the operator's and win.
    if let Some(e) = b.effort.filter(|e| store::normalize_effort(e) != store::normalize_effort(&sc.effort)) {
        crate::web::api::apply_effort_public(&mut sc, &e);
        changed.push("effort");
    }
    if let Some(n) = b.iterations.map(|n| n.clamp(1, 20)).filter(|n| *n != sc.iterations as i64) {
        sc.iterations = n as _;
        changed.push("rounds");
    }
    if let Some(on) = b.schedule_enabled.filter(|on| *on != sc.schedule_enabled) {
        sc.schedule_enabled = on;
        changed.push("schedule");
    }
    for (given, held, name) in [(b.scrape_prompt, &mut sc.scrape_prompt, "search prompt"), (b.enrich_prompt, &mut sc.enrich_prompt, "lookup prompt")] {
        if let Some(text) = given {
            if text.len() > ADMIN_PROMPT_MAX {
                return Err(ApiError(StatusCode::BAD_REQUEST, format!("the {name} is over {} KB", ADMIN_PROMPT_MAX / 1024)));
            }
            if text != *held {
                *held = text;
                changed.push(name);
            }
        }
    }
    crate::web::api::validate_plan(&mut sc)?;
    store::save_plan(&state.db, account_id, &sc).await.map_err(internal)?;
    store::refresh_schedule(&state.db, id).await.map_err(internal)?;
    tracing::info!(operator = %who, plan = id, account = account_id, "plan edited by an operator: {}", changed.join(", "));
    Ok(Json(json!({ "ok": true, "changed": changed })))
}

#[derive(Deserialize)]
struct PlanRequireBody {
    #[serde(default)]
    require: Vec<String>,
}

/// Change what a workspace's plan requires of a result, for them: the same
/// choice they have on the plan's Edit tab (`require::normalize`), made by an
/// operator helping with a plan that keeps nobody. It applies from the plan's
/// next run, and people turned away under the old choice are looked at again.
async fn put_plan_require(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>, Json(b): Json<PlanRequireBody>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let account_id = store::plan_owner(&state.db, id).await.map_err(internal)?.ok_or_else(|| crate::web::not_found("no such plan"))?;
    let raw = crate::require::normalize(&b.require);
    store::set_require_contact(&state.db, account_id, id, &raw).await.map_err(internal)?;
    tracing::info!(operator = %who, plan = id, account = account_id, "plan must-haves set by an operator: {raw}");
    Ok(Json(json!({ "ok": true, "stored": raw })))
}

/// Start a workspace's plan for them. Queued like any run of theirs (and
/// billed to them, under the same card and credit rules); whatever places
/// queued runs here picks it up. It shows as started by Huntwell support.
async fn run_plan(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let account_id = store::plan_owner(&state.db, id).await.map_err(internal)?.ok_or_else(|| crate::web::not_found("no such plan"))?;
    let plan = store::get_plan(&state.db, account_id, id).await.map_err(internal)?.ok_or_else(|| crate::web::not_found("no such plan"))?;
    let args = crate::pipeline::RunArgs { target: (plan.target_prospects > 0).then_some(plan.target_prospects as i64), ..Default::default() };
    let execution_id = crate::web::runner::queue(&state.db, account_id, id, "support", args)
        .await
        .map_err(|e| ApiError(StatusCode::CONFLICT, format!("{e:#}")))?;
    let _ = store::append_execution_log(&state.db, execution_id, "stdout", "queued — waiting for a slot").await;
    tracing::info!(operator = %who, plan = id, account = account_id, execution = execution_id, "plan started by an operator");
    Ok(Json(json!({ "ok": true, "execution_id": execution_id })))
}

/// Stop a customer's run without it reading as a failure: the run ends itself
/// as succeeded with what it found (`pipeline::watch_for_stop`).
async fn stop_execution(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let who = require(&state, &headers).await?;
    let did = store::request_execution_stop(&state.db, id).await.map_err(internal)?.ok_or(ApiError(StatusCode::CONFLICT, "that run is not queued or running".into()))?;
    let _ = store::append_execution_log(&state.db, id, "stdout", "[stop] asked to stop").await;
    tracing::info!(operator = %who, execution = id, "run stopped by an operator ({did})");
    Ok(Json(json!({ "ok": true, "state": did })))
}

async fn execution_log(State(state): State<Admin>, headers: HeaderMap, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let run = store::recent_executions_admin(&state.db, None, None, 500)
        .await
        .map_err(internal)?
        .into_iter()
        .find(|r| r.execution_id == id);
    let lines = store::list_execution_logs(&state.db, id, 0, 5000).await.map_err(internal)?;
    Ok(Json(json!({
        "execution": run.as_ref().map(execution_money),
        "lines": lines.iter().map(|l| json!({
            "seq": l.seq, "ts": l.ts, "stream": l.stream, "line": l.line,
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct LogQuery {
    #[serde(default = "default_log_limit")]
    limit: i64,
}
fn default_log_limit() -> i64 {
    200
}

/// The routing audit trail — every placement, re-queue and reap decision.
async fn route_log(State(state): State<Admin>, headers: HeaderMap, Query(q): Query<LogQuery>) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let rows = store::list_route_log(&state.db, q.limit).await.map_err(internal)?;
    Ok(Json(json!({ "log": rows })))
}

async fn services(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let pings = state.pings.lock().await.clone();
    Ok(Json(super::health_snapshot(&pings, chrono::Utc::now(), super::STALE_AFTER_SECS)))
}

async fn overview(State(state): State<Admin>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    require(&state, &headers).await?;
    let hosts_list = store::list_hosts(&state.db).await.map_err(internal)?;
    let snapshot = store::pool_execution_snapshot(&state.db).await.map_err(internal)?;
    let queued = store::unplaced_queued_executions(&state.db, 200).await.map_err(internal)?;
    let cache = state.slots.lock().await;
    let ready: usize = cache.values().map(|p| p.iter().filter(|x| x.ready).count()).sum();
    Ok(Json(json!({
        "hosts": hosts_list.len(),
        "hosts_healthy": hosts_list.iter().filter(|h| h.enabled && h.last_error.is_none()).count(),
        "slots_ready": ready,
        "slots_busy": snapshot.len(),
        "queued_unplaced": queued.len(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains_are_hostnames_only() {
        assert!(valid_domain("app.example.com"));
        assert!(valid_domain(""));
        assert!(!valid_domain("App.Example.com"));
        assert!(!valid_domain("a.com {\n}\nb.com"));
        assert!(!valid_domain("a b.com"));
        assert!(!valid_domain("-a.com"));
        assert!(!valid_domain("a..com"));
    }
}

#[cfg(test)]
mod money_tests {
    use super::*;

    /// What the operator's log viewer highlights. The rule is the wording the
    /// pipeline uses when something went wrong, not the stream it went to:
    /// the guard and the trail both narrate on stderr without anything being
    /// broken, and an agent's own error lines go to stdout.
    #[test]
    fn the_lines_worth_jumping_to_are_the_ones_that_say_what_broke() {
        // The same regexp the page uses, kept here so a change to one is
        // noticed against the other.
        let bad = regex::Regex::new(r"(?i)^\s*(!|✖)|\berror\b|\bfailed\b|panicked|refused|\bcould not\b|\bunavailable\b|exhausted").unwrap();
        for line in [
            "  ! scrape: the model provider rejected the request: HTTP 404 from gemini",
            "[iter 1] error: scrape: the model provider rejected the request",
            "thread 'main' panicked at src/mcp.rs:46:21",
            "     2m00s  ✖ [scrape] refused: attempt refused by policy",
            "[stop] credits exhausted — stopping this run",
            "provision: hw-app could not join the event bus",
        ] {
            assert!(bad.is_match(line), "should stand out: {line}");
        }
        for line in [
            "huntwell run \"Reno Crosstreks\" (run #5)",
            "[1/4 scrape] stored prompt, prompt 4.9 KB",
            "  ✓ stored 1/3  Laif E. Meidell",
            "  → 12 rows returned in 2m10s",
            "  tokens     1.2M in · 40k out",
        ] {
            assert!(!bad.is_match(line), "ordinary progress should not: {line}");
        }
    }

    fn run(input: i64, output: i64, cache_read: i64, reported: i64, model: &str) -> store::AdminExecutionRow {
        store::AdminExecutionRow {
            execution_id: 1,
            plan_id: 1,
            account_id: 1,
            source: "p".into(),
            status: "succeeded".into(),
            started_at: chrono::Utc::now(),
            finished_at: None,
            host_id: None,
            slot_name: None,
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_write_tokens: 0,
            cost_usd_micros: reported,
            model_scrape: model.into(),
            sell_rate: None,
        }
    }

    #[test]
    fn an_account_rate_prices_its_own_runs() {
        // 1M tokens at an account's own $8/M is $8.00, whatever the default.
        let mut r = run(900_000, 100_000, 0, 1_200_000, "composer-2.5");
        r.sell_rate = Some(8.0);
        let v = execution_money(&r);
        assert_eq!(v["charged_usd_micros"], 8_000_000);
        assert_eq!(v["profit_usd_micros"], 6_800_000);
    }

    #[test]
    fn profit_is_the_charge_minus_what_cursor_said_or_our_estimate() {
        // 1M billed tokens at the default $1/M = $1.00; Cursor reported $1.20,
        // so this one lost money.
        let v = execution_money(&run(900_000, 100_000, 0, 1_200_000, "composer-2.5"));
        assert_eq!(v["charged_usd_micros"], 1_000_000);
        assert_eq!(v["cost_basis"], "reported");
        assert_eq!(v["profit_usd_micros"], -200_000);
        // Nothing reported: estimated from the model, and said to be.
        let v = execution_money(&run(900_000, 100_000, 0, 0, "composer-2.5"));
        assert_eq!(v["cost_basis"], "estimated");
        assert_eq!(v["cost_usd_micros"], 700_000);
        assert_eq!(v["profit_usd_micros"], 300_000);
        // A model with no known rate has no profit figure — not a made-up one.
        let v = execution_money(&run(900_000, 100_000, 0, 0, "mystery-1"));
        assert_eq!(v["cost_basis"], "unknown");
        assert!(v["profit_usd_micros"].is_null());
        // A run can lose money, and the number says so.
        let v = execution_money(&run(100_000, 0, 0, 2_000_000, ""));
        assert_eq!(v["profit_usd_micros"], -1_900_000);
    }
}

#[cfg(test)]
mod schedule_tests {
    use super::*;
    use chrono::TimeZone;

    fn plan(id: i64, time: &str, days: &str, avg: Option<f64>, effort: &str) -> store::ScheduledPlan {
        store::ScheduledPlan {
            plan_id: id,
            account_id: 1,
            plan: format!("plan {id}"),
            owner_email: "a@b.test".into(),
            timezone: "UTC".into(),
            schedule_time: time.into(),
            schedule_days: days.into(),
            next_run_at: None,
            effort: effort.into(),
            avg_minutes: avg,
            runs_measured: if avg.is_some() { 4 } else { 0 },
            last_status: String::new(),
            last_started_at: None,
        }
    }

    #[test]
    fn runs_are_laid_out_and_the_peak_counted() {
        let now = chrono::Utc.with_ymd_and_hms(2026, 10, 16, 6, 0, 0).unwrap();
        let plans = vec![
            plan(1, "09:00", "", Some(40.0), "normal"), // 09:00–09:40, measured
            plan(2, "09:30", "", None, "thorough"),     // 09:30–10:00, the effort default
            plan(3, "12:00", "", Some(5.0), "quick"),   // alone
        ];
        let v = schedule_view(&plans, &[], 2, now, 24);
        assert_eq!(v["capacity"], 2);
        assert_eq!(v["plans"][0]["fires"].as_array().unwrap().len(), 1);
        assert_eq!(v["plans"][0]["est_minutes"], 40.0);
        assert!(v["plans"][0]["est_basis"].as_str().unwrap().contains("last 4 runs"));
        assert_eq!(v["plans"][1]["est_minutes"], 30.0);
        assert!(v["plans"][1]["est_basis"].as_str().unwrap().contains("thorough effort"));
        // 1 and 2 overlap from 09:30 to 09:40; nothing else does.
        assert_eq!(v["peak"], 2);
        assert_eq!(v["peak_at"], "2026-10-16T09:30:00+00:00");
        // A week shows seven runs of a daily plan.
        let week = schedule_view(&plans, &[], 2, now, 168);
        assert_eq!(week["plans"][2]["fires"].as_array().unwrap().len(), 7);
    }

    /// Against the dev database, through the real router: an operator's
    /// "Send password reset" queues the Forgot-password email — to the
    /// account's own address, with a code the reset page accepts once, and a
    /// link with the address and no code — and tells the operator nothing they
    /// could sign in with. Without a session it does nothing at all.
    #[tokio::test]
    #[ignore = "needs the dev database"]
    async fn an_operator_password_reset_emails_a_working_code() {
        use axum::body::{to_bytes, Body};
        use axum::http::Request;
        use tower::ServiceExt;

        let db = store::connect(&crate::config::database_url().unwrap(), 2).await.unwrap();
        let tag = chrono::Utc::now().timestamp_nanos_opt().unwrap();
        let email = format!("reset+{tag}@admin.test");
        let acc: i64 = sqlx::query_scalar("INSERT INTO account (email, display_name) VALUES ($1,'Pat Reset') RETURNING account_id")
            .bind(&email).fetch_one(&db).await.unwrap();
        let state: Admin = std::sync::Arc::new(super::super::AdminState {
            db: db.clone(),
            sessions: tokio::sync::Mutex::new(Default::default()),
            slots: tokio::sync::Mutex::new(Default::default()),
            local_slots: tokio::sync::Mutex::new(Default::default()),
            pings: tokio::sync::Mutex::new(Default::default()),
            busy: tokio::sync::Mutex::new(Default::default()),
        });
        // What a successful operator sign-in leaves behind.
        state.sessions.lock().await.insert("op-token".into(), "op@admin.test".into());
        let app = router(state.clone());
        let call = |id: i64, cookie: Option<&str>| {
            let mut req = Request::post(format!("/admin/api/accounts/{id}/password-reset"));
            if let Some(c) = cookie {
                req = req.header(header::COOKIE, format!("{COOKIE}={c}"));
            }
            app.clone().oneshot(req.body(Body::empty()).unwrap())
        };
        let queued = |db: store::Db, to: String| async move {
            sqlx::query_as::<_, (String, String, String, String)>(
                "SELECT kind, subject, html, text FROM mail_outbox WHERE to_address=$1 ORDER BY mail_id",
            )
            .bind(to).fetch_all(&db).await.unwrap()
        };

        // No session, a stranger's session: refused, nothing set, nothing sent.
        assert_eq!(call(acc, None).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(call(acc, Some("forged")).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert!(queued(db.clone(), email.clone()).await.is_empty());
        let hash: String = sqlx::query_scalar("SELECT reset_token_hash FROM account WHERE account_id=$1").bind(acc).fetch_one(&db).await.unwrap();
        assert!(hash.trim().is_empty(), "char(64): blank is padded");

        // An account that isn't there.
        assert_eq!(call(i64::MAX, Some("op-token")).await.unwrap().status(), StatusCode::NOT_FOUND);

        // The real thing, twice: the second email's code replaces the first's.
        for _ in 0..2 {
            let res = call(acc, Some("op-token")).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let body: Value = serde_json::from_slice(&to_bytes(res.into_body(), 1 << 16).await.unwrap()).unwrap();
            assert_eq!(body, json!({ "ok": true, "email": email }), "the operator gets no code");
        }
        let mails = queued(db.clone(), email.clone()).await;
        assert_eq!(mails.len(), 2);
        let code_of = |text: &str| -> String {
            text.split_whitespace().find(|w| w.len() == 6 && w.chars().all(|c| c.is_ascii_digit())).expect("a six-digit code").to_string()
        };
        let token_of = |text: &str| -> String {
            let at = text.find("token=hwr_").expect("a reset link") + "token=".len();
            text[at..].split_whitespace().next().unwrap().to_string()
        };
        let (old_code, code) = (code_of(&mails[0].3), code_of(&mails[1].3));
        let (old_token, token) = (token_of(&mails[0].3), token_of(&mails[1].3));
        let (kind, subject, html, text) = &mails[1];
        assert_eq!(kind, "reset");
        assert_eq!(subject, "Reset your Huntwell password");
        assert!(html.contains(&code) && text.contains(&code) && text.contains("Pat Reset"));
        assert!(html.contains(&crate::mail::reset_link(&token)) && text.contains(&crate::mail::reset_link(&token)));
        assert!(token.len() > 40 && !token.contains(&code), "the link is its own long token, never the code");
        assert!(text.contains("24 hours"));

        // The older email is dead, link and code alike.
        assert!(store::reset_link_account(&db, &store::sha256_hex(&old_token)).await.unwrap().is_none());
        if old_code != code {
            assert!(matches!(store::check_reset_code(&db, &email, &store::sha256_hex(&old_code)).await.unwrap(), store::CodeCheck::Wrong { .. }));
        }

        // The link: looking says whose it is and spends nothing; claiming
        // spends it — and the code with it — once.
        let link = store::sha256_hex(&token);
        assert_eq!(store::reset_link_account(&db, &link).await.unwrap().map(|a| a.account_id), Some(acc));
        assert_eq!(store::reset_link_account(&db, &link).await.unwrap().map(|a| a.account_id), Some(acc));
        assert_eq!(store::claim_reset_link(&db, &link).await.unwrap().map(|a| a.account_id), Some(acc));
        assert!(store::claim_reset_link(&db, &link).await.unwrap().is_none(), "a link works once");
        assert!(matches!(store::check_reset_code(&db, &email, &store::sha256_hex(&code)).await.unwrap(), store::CodeCheck::NeedNew), "using the link spends the code");
        // The identity store refused the password: the link comes back.
        store::restore_reset_link(&db, acc, &link).await.unwrap();
        assert!(store::reset_link_account(&db, &link).await.unwrap().is_some());

        // A day, and not a minute more.
        sqlx::query("UPDATE account SET reset_sent_at = now() - interval '23 hours 59 minutes' WHERE account_id=$1").bind(acc).execute(&db).await.unwrap();
        assert!(store::reset_link_account(&db, &link).await.unwrap().is_some());
        sqlx::query("UPDATE account SET reset_sent_at = now() - interval '24 hours 1 minute' WHERE account_id=$1").bind(acc).execute(&db).await.unwrap();
        assert!(store::reset_link_account(&db, &link).await.unwrap().is_none());
        assert!(store::claim_reset_link(&db, &link).await.unwrap().is_none());

        // The code alone, from a fresh email: good after most of a day, once,
        // and it spends the link.
        assert_eq!(call(acc, Some("op-token")).await.unwrap().status(), StatusCode::OK);
        let last = queued(db.clone(), email.clone()).await.pop().unwrap().3;
        let (code, token) = (code_of(&last), token_of(&last));
        sqlx::query("UPDATE account SET reset_sent_at = now() - interval '23 hours' WHERE account_id=$1").bind(acc).execute(&db).await.unwrap();
        match store::check_reset_code(&db, &email, &store::sha256_hex(&code)).await.unwrap() {
            store::CodeCheck::Verified(a) => assert_eq!(a.account_id, acc),
            _ => panic!("the emailed code should be accepted for a day"),
        }
        assert!(matches!(store::check_reset_code(&db, &email, &store::sha256_hex(&code)).await.unwrap(), store::CodeCheck::NeedNew));
        assert!(store::reset_link_account(&db, &store::sha256_hex(&token)).await.unwrap().is_none(), "using the code spends the link");

        sqlx::query("DELETE FROM mail_outbox WHERE to_address=$1").bind(&email).execute(&db).await.unwrap();
        store::purge_account(&db, acc).await.unwrap();
    }

    /// Against the dev database: the query reads every workspace's scheduled
    /// plans with their run history. With SCHEDULE_JSON set, the page's data is
    /// written there too (for looking at the page).
    #[tokio::test]
    #[ignore = "needs the dev database"]
    async fn the_schedule_reads_every_workspace() {
        let db = store::connect(&crate::config::database_url().unwrap(), 2).await.unwrap();
        let tag = chrono::Utc::now().timestamp_nanos_opt().unwrap();
        let mut accounts = Vec::new();
        for (who, tz) in [("ana", "America/Los_Angeles"), ("bo", "America/New_York"), ("cy", "Europe/London")] {
            let a: i64 = sqlx::query_scalar("INSERT INTO account (email, timezone) VALUES ($1,$2) RETURNING account_id")
                .bind(format!("{who}-{tag}@sched.test")).bind(tz).fetch_one(&db).await.unwrap();
            accounts.push(a);
        }
        let mk = |a: i64, name: &'static str, time: &'static str, days: &'static str, effort: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, i64>("INSERT INTO plan (account_id, source, schedule_enabled, schedule_time, schedule_days, effort) VALUES ($1,$2,true,$3,$4,$5) RETURNING plan_id")
                    .bind(a).bind(name).bind(time).bind(days).bind(effort).fetch_one(&db).await.unwrap()
            }
        };
        let p1 = mk(accounts[0], "Coastal hotels", "09:00", "", "normal").await;
        let _p2 = mk(accounts[0], "Dental practices", "13:30", "1,3,5", "thorough").await;
        let _p3 = mk(accounts[1], "Fintech treasury leads", "08:00", "", "quick").await;
        let _p4 = mk(accounts[2], "UK bike builders", "07:15", "", "exhaustive").await;
        let _p5 = mk(accounts[1], "Roasters in Portland", "09:20", "", "normal").await;
        // Coastal hotels has history: runs of 20 and 30 minutes, so 25 on average.
        for m in [20, 30] {
            sqlx::query("INSERT INTO execution (account_id, plan_id, status, started_at, finished_at) VALUES ($1,$2,'succeeded', now() - interval '2 days', now() - interval '2 days' + make_interval(mins => $3))")
                .bind(accounts[0]).bind(p1).bind(m).execute(&db).await.unwrap();
        }
        let plans = store::all_scheduled_plans(&db).await.unwrap();
        let mine: Vec<_> = plans.iter().filter(|p| accounts.contains(&p.account_id)).cloned().collect();
        assert_eq!(mine.len(), 5);
        let hotels = mine.iter().find(|p| p.plan_id == p1).unwrap();
        assert_eq!(hotels.runs_measured, 2);
        assert!((hotels.avg_minutes.unwrap() - 25.0).abs() < 0.01);
        assert_eq!(hotels.timezone, "America/Los_Angeles");
        if let Ok(path) = std::env::var("SCHEDULE_JSON") {
            let v = schedule_view(&mine, &[], 2, chrono::Utc::now(), 72);
            std::fs::write(path, v.to_string()).unwrap();
        }
        for a in accounts {
            store::purge_account(&db, a).await.unwrap();
        }
    }
}


#[cfg(test)]
mod support_tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use tower::ServiceExt;

    /// The Support page's endpoints through the real router: the inbox, a
    /// chat with who it is from, a reply (emailed only when the person is
    /// away, with the link back that opens their chat), close and reopen, and
    /// the Slack setting. Without a session, none of it.
    #[tokio::test]
    #[ignore = "needs the dev database"]
    async fn an_operator_answers_support_chats() {
        let db = store::connect(&crate::config::database_url().unwrap(), 2).await.unwrap();
        let tag = chrono::Utc::now().timestamp_nanos_opt().unwrap();
        let visitor = format!("visitor+{tag}@support.test");
        let member = format!("member+{tag}@support.test");
        let acc: i64 = sqlx::query_scalar("INSERT INTO account (email, display_name, workspace_name) VALUES ($1,'Sam Member','Acme') RETURNING account_id")
            .bind(&member).fetch_one(&db).await.unwrap();
        let token = crate::support::new_token();
        let sealed = crate::web::signing::seal_secret(&token).expect("dev has a session secret");
        let hash = store::sha256_hex(&token);
        let v = store::support_start(&db, &store::NewSupportChat {
            account_id: None, workspace_id: None, email: &visitor, name: "Val", token: Some((&hash, &sealed)), page: "/pricing", ip: "127.0.0.1",
        }, Some("Is there a free trial?"), &[]).await.unwrap();
        let m = store::support_start(&db, &store::NewSupportChat {
            account_id: Some(acc), workspace_id: Some(acc), email: &member, name: "Sam Member", token: None, page: "/app", ip: "",
        }, Some("My run did not start"), &[]).await.unwrap();

        let state: Admin = std::sync::Arc::new(super::super::AdminState {
            db: db.clone(),
            sessions: tokio::sync::Mutex::new(Default::default()),
            slots: tokio::sync::Mutex::new(Default::default()),
            local_slots: tokio::sync::Mutex::new(Default::default()),
            pings: tokio::sync::Mutex::new(Default::default()),
            busy: tokio::sync::Mutex::new(Default::default()),
        });
        state.sessions.lock().await.insert("op-token".into(), "op@admin.test".into());
        let app = router(state.clone());
        let call = |method: &str, path: String, body: Option<Value>, auth: bool| {
            let mut req = Request::builder().method(method).uri(path).header(header::CONTENT_TYPE, "application/json");
            if auth {
                req = req.header(header::COOKIE, format!("{COOKIE}=op-token"));
            }
            let body = body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty);
            let app = app.clone();
            async move {
                let res = app.oneshot(req.body(body).unwrap()).await.unwrap();
                let status = res.status();
                let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
            }
        };
        let mails = |to: String| {
            let db = db.clone();
            async move {
                sqlx::query_as::<_, (String, String, String)>("SELECT kind, html, text FROM mail_outbox WHERE to_address=$1 ORDER BY mail_id")
                    .bind(to).fetch_all(&db).await.unwrap()
            }
        };

        // Nobody signed in: refused, every route.
        assert_eq!(call("GET", "/admin/api/support".into(), None, false).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call("GET", format!("/admin/api/support/{}", v.conversation_id), None, false).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call("POST", format!("/admin/api/support/{}/reply", v.conversation_id), Some(json!({"body":"x"})), false).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call("PUT", "/admin/api/support/slack".into(), Some(json!({"off":true})), false).await.0, StatusCode::UNAUTHORIZED);

        // The inbox: both chats, unread, newest first.
        let (s, inbox) = call("GET", "/admin/api/support".into(), None, true).await;
        assert_eq!(s, StatusCode::OK);
        let ids: Vec<i64> = inbox["rows"].as_array().unwrap().iter().map(|r| r["conversation_id"].as_i64().unwrap()).collect();
        let pos = |id: i64| ids.iter().position(|x| *x == id).unwrap();
        assert!(pos(m.conversation_id) < pos(v.conversation_id));
        let row = inbox["rows"].as_array().unwrap().iter().find(|r| r["conversation_id"] == v.conversation_id).unwrap();
        assert_eq!(row["unread"], true);
        assert_eq!(row["last_body"], "Is there a free trial?");
        assert!(row.get("token_sealed").is_none(), "the sealed token never leaves the server");
        let unread_before = inbox["unread"].as_i64().unwrap();

        // A signed-in person's chat comes with who they are; opening it reads it.
        let (s, chat) = call("GET", format!("/admin/api/support/{}", m.conversation_id), None, true).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(chat["customer"]["email"], member);
        assert_eq!(chat["customer"]["workspace"], "Acme");
        assert_eq!(chat["customer"]["own_workspace"], true);
        assert_eq!(chat["messages"].as_array().unwrap().len(), 1);
        let (_, inbox) = call("GET", "/admin/api/support".into(), None, true).await;
        assert_eq!(inbox["unread"].as_i64().unwrap(), unread_before - 1);
        assert_eq!(call("GET", "/admin/api/support/999999999".into(), None, true).await.0, StatusCode::NOT_FOUND);

        // A visitor who is still on the page: the reply waits in their chat, no email.
        sqlx::query("UPDATE support_conversation SET customer_seen_at=now() WHERE conversation_id=$1").bind(v.conversation_id).execute(&db).await.unwrap();
        let (s, r) = call("POST", format!("/admin/api/support/{}/reply", v.conversation_id), Some(json!({"body":"Yes! You can start with free credit."})), true).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(r["emailed"], false);
        assert!(mails(visitor.clone()).await.is_empty());
        // Gone for ten minutes: the next reply is emailed too, escaped, with the link that opens their chat.
        sqlx::query("UPDATE support_conversation SET customer_seen_at=now()-interval '10 minutes' WHERE conversation_id=$1").bind(v.conversation_id).execute(&db).await.unwrap();
        let (_, r) = call("POST", format!("/admin/api/support/{}/reply", v.conversation_id), Some(json!({"body":"Here's how <b>credit</b> works.\nSecond line."})), true).await;
        assert_eq!(r["emailed"], true);
        let sent = mails(visitor.clone()).await;
        assert_eq!(sent.len(), 1);
        let (kind, html, text) = &sent[0];
        assert_eq!(kind, "support_reply");
        assert!(html.contains("&lt;b&gt;credit&lt;/b&gt;") && !html.contains("<b>credit</b>"), "the reply is escaped");
        assert!(html.contains("works.<br>Second line."));
        assert!(text.contains(&format!("/#support={token}")), "the link opens their own chat: {text}");
        // Empty and oversized replies are refused.
        assert_eq!(call("POST", format!("/admin/api/support/{}/reply", v.conversation_id), Some(json!({"body":"  "})), true).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(call("POST", format!("/admin/api/support/{}/reply", v.conversation_id), Some(json!({"body":"x".repeat(4001)})), true).await.0, StatusCode::BAD_REQUEST);
        // The visitor sees the replies as unread, from "support", never the operator's address.
        let thread = store::support_get(&db, v.conversation_id).await.unwrap().unwrap();
        let msgs = store::support_messages(&db, v.conversation_id, 0).await.unwrap();
        assert_eq!(store::support_unread_for_customer(&thread, &msgs), 2);
        // A signed-in person away from the app gets the app's link, not a token.
        sqlx::query("UPDATE support_conversation SET customer_seen_at=NULL WHERE conversation_id=$1").bind(m.conversation_id).execute(&db).await.unwrap();
        let (_, r) = call("POST", format!("/admin/api/support/{}/reply", m.conversation_id), Some(json!({"body":"Looking now."})), true).await;
        assert_eq!(r["emailed"], true);
        let sent = mails(member.clone()).await;
        assert!(sent[0].2.contains("/app#support") && !sent[0].2.contains("hwc_"));

        // Close: out of the open inbox. The person writes again: open again, and owed to Slack.
        assert_eq!(call("POST", format!("/admin/api/support/{}/status", v.conversation_id), Some(json!({"open":false})), true).await.0, StatusCode::OK);
        let (_, inbox) = call("GET", "/admin/api/support?status=open".into(), None, true).await;
        assert!(!inbox["rows"].as_array().unwrap().iter().any(|r| r["conversation_id"] == v.conversation_id));
        let (_, closed) = call("GET", "/admin/api/support?status=closed".into(), None, true).await;
        let row = closed["rows"].as_array().unwrap().iter().find(|r| r["conversation_id"] == v.conversation_id).unwrap().clone();
        assert_eq!(row["closed_by"], "op@admin.test");
        sqlx::query("UPDATE support_conversation SET slack_due_at=NULL WHERE conversation_id=$1").bind(v.conversation_id).execute(&db).await.unwrap();
        store::support_customer_says(&db, v.conversation_id, "One more question", &[]).await.unwrap();
        let (status, reason, due): (String, String, bool) =
            sqlx::query_as("SELECT status, slack_reason, slack_due_at IS NOT NULL FROM support_conversation WHERE conversation_id=$1")
                .bind(v.conversation_id).fetch_one(&db).await.unwrap();
        assert_eq!((status.as_str(), reason.as_str(), due), ("open", "new", true));
        // The person ends it: in the closed list, and not the operator's to reopen.
        assert!(store::support_end(&db, v.conversation_id, &visitor).await.unwrap());
        let (_, closed) = call("GET", "/admin/api/support?status=closed".into(), None, true).await;
        assert!(closed["rows"].as_array().unwrap().iter().any(|r| r["conversation_id"] == v.conversation_id && r["status"] == "ended"));
        assert_eq!(call("POST", format!("/admin/api/support/{}/status", v.conversation_id), Some(json!({"open":true})), true).await.0, StatusCode::BAD_REQUEST);
        // An answer after it is delivered, and it stays ended.
        call("POST", format!("/admin/api/support/{}/reply", v.conversation_id), Some(json!({"body":"Glad that helped."})), true).await;
        assert_eq!(store::support_get(&db, v.conversation_id).await.unwrap().unwrap().status, "ended");
        assert_eq!(call("POST", "/admin/api/support/999999999/status".into(), Some(json!({"open":true})), true).await.0, StatusCode::NOT_FOUND);

        // Slack: the token, the signing secret and the channel are checked for
        // shape before Slack is asked anything, and nothing is saved when they
        // are wrong.
        let before = store::get_setting(&db, crate::support::slack::BOT_TOKEN_KEY).await.unwrap();
        for bad in [
            json!({"bot_token":"xapp-1-x","signing_secret":"0123456789abcdef0123456789abcdef","channel":"C0123456789"}),
            json!({"bot_token":"xoxb-1-2-abc","signing_secret":"xoxb-1-2-abc","channel":"C0123456789"}),
            json!({"bot_token":"xoxb-1-2-abc","signing_secret":"0123456789abcdef0123456789abcdef","channel":"#support"}),
        ] {
            let (s, e) = call("PUT", "/admin/api/support/slack".into(), Some(bad), true).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
        }
        assert_eq!(store::get_setting(&db, crate::support::slack::BOT_TOKEN_KEY).await.unwrap(), before);
        let (_, inbox) = call("GET", "/admin/api/support".into(), None, true).await;
        assert!(inbox["slack"]["manifest"]["settings"]["socket_mode_enabled"] == false);
        assert!(inbox["slack"].get("bot_token").is_none() && inbox["slack"].get("signing_secret").is_none());

        // A visitor who gave their name and passed the bot check but never
        // wrote: not in the inbox, nothing owed to Slack. Their first message
        // is what announces the chat.
        let quiet_token = crate::support::new_token();
        let quiet_hash = store::sha256_hex(&quiet_token);
        let q = store::support_start(&db, &store::NewSupportChat {
            account_id: None, workspace_id: None, email: &visitor, name: "Quinn", token: Some((&quiet_hash, "")), page: "/", ip: "",
        }, None, &[]).await.unwrap();
        let owed = |id: i64| {
            let db = db.clone();
            async move {
                sqlx::query_as::<_, (bool, String)>("SELECT slack_due_at IS NOT NULL, slack_reason FROM support_conversation WHERE conversation_id=$1")
                    .bind(id).fetch_one(&db).await.unwrap()
            }
        };
        assert_eq!(owed(q.conversation_id).await, (false, String::new()));
        let (_, all) = call("GET", "/admin/api/support?status=all".into(), None, true).await;
        assert!(!all["rows"].as_array().unwrap().iter().any(|r| r["conversation_id"] == q.conversation_id));
        store::support_customer_says(&db, q.conversation_id, "Hello?", &[]).await.unwrap();
        assert_eq!(owed(q.conversation_id).await, (true, "new".to_string()));
        let (_, all) = call("GET", "/admin/api/support?status=open".into(), None, true).await;
        assert!(all["rows"].as_array().unwrap().iter().any(|r| r["conversation_id"] == q.conversation_id));
        // Every message after it is owed to the thread too.
        sqlx::query("UPDATE support_conversation SET slack_due_at=NULL WHERE conversation_id=$1").bind(q.conversation_id).execute(&db).await.unwrap();
        store::support_customer_says(&db, q.conversation_id, "Anyone there?", &[]).await.unwrap();
        assert_eq!(owed(q.conversation_id).await, (true, "new".to_string()));
        sqlx::query("DELETE FROM support_conversation WHERE conversation_id=$1").bind(q.conversation_id).execute(&db).await.unwrap();

        // Leave the dev database as it was.
        for e in [&visitor, &member] {
            sqlx::query("DELETE FROM mail_outbox WHERE to_address=$1").bind(e).execute(&db).await.unwrap();
        }
        sqlx::query("DELETE FROM support_conversation WHERE conversation_id=$1").bind(v.conversation_id).execute(&db).await.unwrap();
        store::purge_account(&db, acc).await.unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM support_conversation WHERE conversation_id = ANY($1)")
            .bind(vec![v.conversation_id, m.conversation_id]).fetch_one(&db).await.unwrap();
        assert_eq!(left, 0, "purging the account took its chat with it");
    }
}
