//! Huntwell for Chrome (2026-10-20): the browser extension that sends queued
//! outreach on LinkedIn and Reddit — by opening the person's page and filling
//! the message in. **The person presses Send.** Nothing here, and nothing in
//! the extension, sends on its own: LinkedIn's terms forbid automated
//! messaging and Reddit treats unsolicited automated DMs as spam.
//!
//! Signing in is OAuth's authorization code with PKCE, via Chrome's
//! `launchWebAuthFlow`:
//! 1. the extension opens `/app/extension/authorize?redirect_uri=…&code_challenge=…&state=…`;
//! 2. the signed-in person approves; `POST /api/extension/authorize` checks the
//!    redirect is an allowed extension's (`https://<id>.chromiumapp.org/…`) and
//!    answers with a five-minute, single-use code;
//! 3. the extension trades code + verifier at `POST /ext/v1/token` for its own
//!    key: `api_key.kind = 'ext'` (`hwx_…`, 180 days, shown under API access,
//!    revocable), made by the person who approved — so it never does more than
//!    they may, and stops when they leave the workspace.
//!
//! An `ext` key works only here: `/v1` needs a signature it cannot make, and
//! `/mcp` refuses any kind but its own.

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::api::require_cap;
use super::auth::AuthUser;
use super::{bad_request, not_found, ApiError, App};
use crate::store::{self, OutreachRow};

/// The app's side (session cookie), under `/api`: approving a sign-in, and
/// queueing drafts.
pub fn routes() -> Router<App> {
    Router::new()
        .route("/extension/check", get(check))
        .route("/extension/authorize", post(authorize))
        .route("/outreach/{id}/queue", put(queue))
        .route("/outreach/{id}/sent", post(mark_sent_in_app))
}

/// The extension's side (its bearer key), nested at `/ext/v1`.
pub fn public_router() -> Router<App> {
    Router::new()
        .route("/token", post(token))
        .route("/me", get(me))
        .route("/queue", get(list_queue))
        .route("/stream", get(stream))
        .route("/plans", get(plans).post(new_plan))
        .route("/plans/{id}/run", post(run_plan))
        .route("/plans/{id}/stop", post(stop_plan))
        .route("/people", get(people))
        .route("/draft", post(draft))
        .route("/assistant/step", post(super::ext_assistant::step))
        .route("/outreach/{id}/queue", post(queue_from_panel))
        .route("/outreach/{id}/sent", post(sent))
        .route("/outreach/{id}/unqueue", post(unqueue))
        .route("/signout", post(signout))
        .merge(super::ext_apply::routes())
        .merge(super::ext_linkedin::routes())
        .layer(axum::middleware::from_fn(cors))
}

// ---- cross-origin requests from the extension -------------------------------------

/// The origin of an extension that may call `/ext/v1` from a page of its own
/// (`chrome-extension://<id>`): the same ids that may sign in, any on a dev server.
fn extension_origin(origin: &str, dev: bool) -> Option<&str> {
    let id = origin.strip_prefix("chrome-extension://")?;
    let shaped = id.len() == 32 && id.chars().all(|c| ('a'..='p').contains(&c));
    (shaped && (dev || allowed_ids().iter().any(|a| a == id))).then_some(origin)
}

/// Lets the extension's own pages call `/ext/v1` when Chrome treats the call
/// as cross-origin.
///
/// The extension asks for host permission to Huntwell, and with it Chrome
/// skips these checks. But a person can take that permission away (Chrome's
/// "site access" setting), and a dev build points at other servers; then every
/// call carries `Authorization`, so Chrome sends a preflight first, this
/// server answered it 405, and the panel said only "Failed to fetch".
/// Nothing is opened up by answering: the routes take a bearer key and no
/// cookie, and only an allowed extension's origin is named, never `*`.
async fn cors(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(|o| extension_origin(o, crate::config::is_dev()))
        .and_then(|o| header::HeaderValue::from_str(o).ok());
    let preflight = req.method() == axum::http::Method::OPTIONS && req.headers().contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
    let mut res = match (&origin, preflight) {
        (Some(_), true) => {
            let mut r = StatusCode::NO_CONTENT.into_response();
            let h = r.headers_mut();
            h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, header::HeaderValue::from_static("GET, POST"));
            h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, header::HeaderValue::from_static("authorization, content-type"));
            h.insert(header::ACCESS_CONTROL_MAX_AGE, header::HeaderValue::from_static("600"));
            r
        }
        _ => next.run(req).await,
    };
    if let Some(o) = origin {
        res.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, o);
        res.headers_mut().append(header::VARY, header::HeaderValue::from_static("Origin"));
    }
    res
}

// ---- which extensions may sign in ------------------------------------------------

/// The extension id `extension/manifest.json`'s `key` pins, so an unpacked
/// build has the same id on every machine. Allowed unless
/// `HUNTWELL_EXTENSION_IDS` says otherwise (set it to the Chrome Web Store
/// id once published; comma-separated, both may be listed).
pub const BUILT_IN_ID: &str = "cicgcidophbcmijifdjjmgphkhggaddi";

fn allowed_ids() -> Vec<String> {
    match crate::config::get("HUNTWELL_EXTENSION_IDS") {
        Some(v) if !v.trim().is_empty() => v.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect(),
        _ => vec![BUILT_IN_ID.to_string()],
    }
}

/// The extension id a redirect URI belongs to, when it is exactly
/// `https://<32 letters a–p>.chromiumapp.org/<path>` — Chrome's own address
/// for `launchWebAuthFlow`, which only that extension receives. No port, no
/// userinfo, no query, no fragment.
pub fn redirect_extension_id(uri: &str) -> Option<String> {
    let u = reqwest::Url::parse(uri.trim()).ok()?;
    if u.scheme() != "https" || u.port().is_some() || !u.username().is_empty() || u.password().is_some() || u.query().is_some() || u.fragment().is_some() {
        return None;
    }
    let host = u.host_str()?;
    let id = host.strip_suffix(".chromiumapp.org")?;
    (id.len() == 32 && id.chars().all(|c| ('a'..='p').contains(&c))).then(|| id.to_string())
}

fn allowed_redirect(uri: &str) -> Result<(), &'static str> {
    let id = redirect_extension_id(uri).ok_or("that sign-in did not come from a Chrome extension")?;
    // A dev server lets any build sign in, so a changed key is not a wall.
    if crate::config::is_dev() || allowed_ids().iter().any(|a| *a == id) {
        Ok(())
    } else {
        Err("that extension isn't Huntwell for Chrome")
    }
}

/// PKCE S256: BASE64URL(SHA-256(verifier)), unpadded.
pub fn pkce_challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn valid_challenge(c: &str) -> bool {
    c.len() == 43 && c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

// ---- the app's side ------------------------------------------------------------------

#[derive(Deserialize)]
struct CheckQuery {
    #[serde(default)]
    redirect_uri: String,
}

/// Whether the consent page should offer Allow at all, before anyone clicks.
async fn check(AuthUser(_acc): AuthUser, Query(q): Query<CheckQuery>) -> Result<Json<Value>, ApiError> {
    allowed_redirect(&q.redirect_uri).map_err(bad_request)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct AuthorizeBody {
    redirect_uri: String,
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
    #[serde(default)]
    state: String,
}

async fn authorize(State(state): State<App>, AuthUser(acc): AuthUser, Json(b): Json<AuthorizeBody>) -> Result<Json<Value>, ApiError> {
    allowed_redirect(&b.redirect_uri).map_err(bad_request)?;
    if b.code_challenge_method != "S256" || !valid_challenge(&b.code_challenge) {
        return Err(bad_request("the extension's sign-in request is malformed — update the extension and try again"));
    }
    if b.state.len() > 200 {
        return Err(bad_request("the extension's sign-in request is malformed"));
    }
    let code = store::create_extension_grant(&state.db, acc.tenant(), acc.account_id, &b.code_challenge, b.redirect_uri.trim()).await?;
    let mut back = reqwest::Url::parse(b.redirect_uri.trim()).map_err(|_| bad_request("bad redirect"))?;
    back.query_pairs_mut().append_pair("code", &code).append_pair("state", &b.state);
    Ok(Json(json!({ "redirect": back.to_string() })))
}

#[derive(Deserialize)]
struct QueueBody {
    /// 'linkedin' | 'reddit', or null to take it off the queue.
    channel: Option<String>,
    /// Their Reddit username, when queueing for Reddit.
    #[serde(default)]
    reddit: Option<String>,
}

async fn queue(State(state): State<App>, AuthUser(acc): AuthUser, Path(id): Path<i64>, Json(b): Json<QueueBody>) -> Result<Json<Value>, ApiError> {
    require_cap(&state, &acc, store::CAP_PLANS).await?;
    let o = store::get_outreach(&state.db, acc.tenant(), id).await?.ok_or_else(|| not_found("draft not found"))?;
    let reddit = match b.reddit.as_deref().map(str::trim) {
        None => None,
        Some("") => Some(String::new()),
        Some(r) => Some(store::reddit_username(r).ok_or_else(|| bad_request("that isn't a Reddit username (3–20 letters, digits, _ or -)"))?),
    };
    // A draft that has no profile link takes it from its result, as it reads now.
    let mut o = o;
    if b.channel.as_deref() == Some("linkedin") && o.recipient_linkedin.trim().is_empty() {
        if let Some(url) = source_linkedin(&state, acc.tenant(), &o).await {
            store::set_outreach_linkedin(&state.db, acc.tenant(), id, &url).await?;
            o.recipient_linkedin = url;
        }
    }
    match b.channel.as_deref() {
        Some("linkedin") if o.recipient_linkedin.trim().is_empty() && o.recipient_name.trim().is_empty() => {
            return Err(bad_request("add who it's to first — LinkedIn needs their profile or at least a name to search for"));
        }
        Some("reddit") if reddit.as_deref().unwrap_or(o.recipient_reddit.as_str()).is_empty() => {
            return Err(bad_request("add their Reddit username first"));
        }
        Some(c) if !store::SEND_CHANNELS.contains(&c) => return Err(bad_request("send it on LinkedIn or Reddit")),
        _ => {}
    }
    store::set_outreach_queue(&state.db, acc.tenant(), id, b.channel.as_deref(), reddit.as_deref()).await?;
    let o = store::get_outreach(&state.db, acc.tenant(), id).await?.ok_or_else(|| not_found("draft not found"))?;
    Ok(Json(json!({ "outreach": o })))
}

#[derive(Deserialize)]
struct SentBody {
    #[serde(default)]
    via: String,
}

fn clean_via(v: &str) -> &'static str {
    match v {
        "linkedin" => "linkedin",
        "reddit" => "reddit",
        "email" => "email",
        _ => "other",
    }
}

/// Marked sent by hand, in the app — sent from their own mail, say.
async fn mark_sent_in_app(State(state): State<App>, AuthUser(acc): AuthUser, Path(id): Path<i64>, Json(b): Json<SentBody>) -> Result<Json<Value>, ApiError> {
    require_cap(&state, &acc, store::CAP_PLANS).await?;
    let o = store::mark_outreach_sent(&state.db, acc.tenant(), id, clean_via(&b.via)).await?.ok_or_else(|| not_found("draft not found"))?;
    log_to_crm(&state, acc.tenant(), acc.account_id, &o).await;
    Ok(Json(json!({ "outreach": o })))
}

/// When the workspace has the CRM, a sent message is a line in the contact's
/// history. Best effort: a draft with no matching contact logs nothing.
async fn log_to_crm(state: &App, ws: i64, by: i64, o: &OutreachRow) {
    if !store::has_module(&state.db, ws, "crm").await {
        return;
    }
    let contact = async {
        if let Some(p) = o.prospect_id {
            if let Some(c) = store::contacts_for_sources(&state.db, ws, "prospect", &[p]).await.ok()?.get(&p) {
                return Some(*c);
            }
        }
        if let Some(a) = o.artifact_id {
            if let Some(c) = store::contacts_for_sources(&state.db, ws, "artifact", &[a]).await.ok()?.get(&a) {
                return Some(*c);
            }
        }
        store::contact_by_email(&state.db, ws, &o.recipient_email).await.ok().flatten()
    }
    .await;
    let Some(contact_id) = contact else { return };
    let kind = match o.sent_via.as_str() {
        "linkedin" | "reddit" | "email" => o.sent_via.as_str(),
        _ => "note",
    };
    let body = format!("Sent: {}\n\n{}", o.subject.trim(), o.body.trim());
    if let Err(e) = store::add_contact_activity(&state.db, ws, contact_id, by, kind, &body, chrono::Utc::now()).await {
        tracing::warn!(contact_id, "logging a sent message to the CRM: {e:#}");
    }
}

// ---- the extension's side ---------------------------------------------------------------

pub(super) struct Ext {
    pub workspace: i64,
    pub person: Option<i64>,
    pub key_id: i64,
    pub can_plans: bool,
    pub ip: String,
}

pub(super) fn refused(status: StatusCode, msg: &str) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(json!({ "error": msg }))).into_response()
}

pub(super) async fn ext_caller(state: &App, headers: &HeaderMap, peer: SocketAddr) -> Result<Ext, Response> {
    let ip = super::download::client_ip(headers, peer);
    if let Some(why) = super::download::throttle(ip) {
        return Err(refused(StatusCode::TOO_MANY_REQUESTS, &why));
    }
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let Some(token) = token else {
        super::download::note_failure(ip);
        return Err(refused(StatusCode::UNAUTHORIZED, "sign in to Huntwell from the extension"));
    };
    let key = match store::authenticate_api_key(&state.db, token, Some(ip)).await {
        Ok(Ok(k)) if k.kind == "ext" => k,
        _ => {
            super::download::note_failure(ip);
            let _ = store::record_api_audit(&state.db, None, None, &ip.to_string(), "ext-refused", "/ext/v1").await;
            return Err(refused(StatusCode::UNAUTHORIZED, "signed out — sign in to Huntwell again"));
        }
    };
    // Its maker's rights, read now. A maker who left the team has no key at
    // all — `authenticate_api_key` refuses it — and one who lost the right to
    // change plans takes that right from the extension too.
    let can_plans = match key.created_by {
        None => false,
        Some(p) => store::workspace_caps(&state.db, key.account_id, p).await.map(|c| c.plans).unwrap_or(false),
    };
    Ok(Ext { workspace: key.account_id, person: key.created_by, key_id: key.key_id, can_plans, ip: ip.to_string() })
}

#[derive(Deserialize)]
struct TokenBody {
    code: String,
    code_verifier: String,
    redirect_uri: String,
}

async fn token(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(b): Json<TokenBody>) -> Response {
    let ip = super::download::client_ip(&headers, peer);
    if let Some(why) = super::download::throttle(ip) {
        return refused(StatusCode::TOO_MANY_REQUESTS, &why);
    }
    // Claimed before it is checked, so a code tried with a wrong verifier is
    // spent too: a stolen code gets one guess, not many.
    let grant = match store::take_extension_grant(&state.db, &b.code).await {
        Ok(Some(g)) => g,
        Ok(None) => {
            super::download::note_failure(ip);
            return refused(StatusCode::BAD_REQUEST, "that sign-in expired — try again");
        }
        Err(e) => {
            tracing::error!("extension token: {e:#}");
            return refused(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    let (workspace, person, challenge, redirect) = grant;
    let verifier_ok = (43..=128).contains(&b.code_verifier.len()) && crate::web::signing::constant_time_eq(pkce_challenge(&b.code_verifier).as_bytes(), challenge.as_bytes());
    if !verifier_ok || b.redirect_uri.trim() != redirect {
        super::download::note_failure(ip);
        return refused(StatusCode::BAD_REQUEST, "that sign-in could not be verified — try again");
    }
    let label = format!("Huntwell for Chrome · {}", chrono::Utc::now().format("%b %-d, %Y"));
    let key = match store::create_extension_key(&state.db, workspace, person, &label).await {
        Ok(k) => k,
        Err(e) => {
            tracing::error!("extension key: {e:#}");
            return refused(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    let _ = store::record_api_audit(&state.db, Some(workspace), Some(key.key_id), &ip.to_string(), "ext-signed-in", "/ext/v1/token").await;
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "access_token": key.token, "token_type": "Bearer", "expires_at": key.expires_at })),
    )
        .into_response()
}

async fn me(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let workspace = store::workspace_name(&state.db, c.workspace).await.unwrap_or_default();
    let who = match c.person {
        Some(p) => store::get_account(&state.db, p).await.ok().flatten(),
        None => None,
    };
    Json(json!({
        "workspace": workspace,
        "email": who.as_ref().map(|a| a.email.clone()).unwrap_or_default(),
        "name": who.as_ref().map(|a| a.display_name.clone()).unwrap_or_default(),
        // Their own theme in the app; the panel wears the same.
        "theme": who.as_ref().map(|a| a.theme.clone()).unwrap_or_default(),
        "can_send": c.can_plans,
    }))
    .into_response()
}

/// A queued draft as the extension needs it: where to go and what to fill.
fn queue_item(o: &OutreachRow) -> Value {
    let message = if o.footer.trim().is_empty() { o.body.trim_end().to_string() } else { format!("{}\n\n{}", o.body.trim_end(), o.footer.trim_end()) };
    json!({
        "id": o.outreach_id,
        "channel": o.send_channel,
        "name": o.recipient_name,
        "title": o.recipient_title,
        "company": o.recipient_company,
        "linkedin": crate::outreach::linkedin_url(&o.recipient_linkedin).unwrap_or_default(),
        "reddit": o.recipient_reddit,
        "subject": o.subject,
        "message": message,
        "queued_at": o.queued_at.map(|t| t.to_rfc3339()),
    })
}

async fn list_queue(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    match store::list_outreach_queue(&state.db, c.workspace, 200).await {
        Ok(rows) => Json(json!({ "items": rows.iter().map(queue_item).collect::<Vec<_>>() })).into_response(),
        Err(e) => {
            tracing::error!("extension queue: {e:#}");
            refused(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

// ---- the panel's live stream ---------------------------------------------------------------
//
// The panel has no Refresh: it holds a WebSocket open and is told when to look
// again. A browser cannot put a header on a WebSocket and a key in a URL would
// be logged, so the key is the **first frame** (`{"token":"hwx_…"}`), expected
// within a few seconds. After that the server only says what changed
// (`{"type":"changed","what":["plans","queue","drafts"]}`); the panel fetches
// it the ordinary way. The key is checked again as the stream runs, like `/v1/stream`.

const STREAM_LOOK: std::time::Duration = std::time::Duration::from_secs(3);
const STREAM_KEY_RECHECK: std::time::Duration = std::time::Duration::from_secs(10);
const STREAM_PING: std::time::Duration = std::time::Duration::from_secs(20);

async fn stream(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, ws: axum::extract::ws::WebSocketUpgrade) -> Response {
    let ip = super::download::client_ip(&headers, peer);
    if let Some(why) = super::download::throttle(ip) {
        return refused(StatusCode::TOO_MANY_REQUESTS, &why);
    }
    ws.max_message_size(4096).on_upgrade(move |socket| live(state, peer, headers, socket))
}

/// What the stream last saw, one value per thing the panel shows.
async fn stamps(state: &App, c: &Ext) -> anyhow::Result<[String; 4]> {
    let me = match c.person {
        Some(p) => store::get_account(&state.db, p).await?.map(|a| a.theme).unwrap_or_default(),
        None => String::new(),
    };
    let plans = plans_json(state, c).await.map_err(|(_, why)| anyhow::anyhow!(why))?.to_string();
    let queue: Vec<String> = store::list_outreach_queue(&state.db, c.workspace, 200).await?.iter().map(|o| format!("{}:{}", o.outreach_id, o.version)).collect();
    Ok([plans, queue.join(","), store::outreach_stamp(&state.db, c.workspace).await?, me])
}

async fn live(state: App, peer: SocketAddr, mut headers: HeaderMap, socket: axum::extract::ws::WebSocket) {
    use axum::extract::ws::Message;
    use futures_util::{SinkExt, StreamExt};

    let (mut tx, mut rx) = socket.split();
    let say = |v: Value| Message::Text(v.to_string().into());
    // The key, as the first frame.
    let first = tokio::time::timeout(std::time::Duration::from_secs(8), rx.next()).await;
    let token = match first {
        Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<Value>(&t).ok().and_then(|v| v.get("token").and_then(Value::as_str).map(str::to_string)),
        _ => None,
    };
    let bearer = token.and_then(|t| format!("Bearer {t}").parse().ok());
    let Some(bearer) = bearer else {
        let _ = tx.send(Message::Close(None)).await;
        return;
    };
    headers.insert(header::AUTHORIZATION, bearer);
    let Ok(c) = ext_caller(&state, &headers, peer).await else {
        let _ = tx.send(say(json!({ "type": "closed", "error": "signed out" }))).await;
        let _ = tx.send(Message::Close(None)).await;
        return;
    };
    let _ = tx.send(say(json!({ "type": "hello" }))).await;

    const NAMES: [&str; 4] = ["plans", "queue", "drafts", "me"];
    let mut seen: Option<[String; 4]> = None;
    let mut last_sent = std::time::Instant::now();
    let mut last_key_check = std::time::Instant::now();
    loop {
        if last_key_check.elapsed() >= STREAM_KEY_RECHECK {
            last_key_check = std::time::Instant::now();
            if let Ok(false) = store::api_key_live(&state.db, c.key_id).await {
                let _ = tx.send(say(json!({ "type": "closed", "error": "signed out" }))).await;
                let _ = tx.send(Message::Close(None)).await;
                return;
            }
        }
        match stamps(&state, &c).await {
            Ok(now) => {
                if let Some(was) = &seen {
                    let what: Vec<&str> = NAMES.iter().zip(was.iter().zip(now.iter())).filter(|(_, (a, b))| a != b).map(|(n, _)| *n).collect();
                    if !what.is_empty() {
                        if tx.send(say(json!({ "type": "changed", "what": what }))).await.is_err() {
                            return;
                        }
                        last_sent = std::time::Instant::now();
                    }
                }
                seen = Some(now);
            }
            Err(e) => tracing::warn!("extension stream for workspace {}: {e:#}", c.workspace),
        }
        if last_sent.elapsed() >= STREAM_PING {
            if tx.send(say(json!({ "type": "ping" }))).await.is_err() {
                return;
            }
            last_sent = std::time::Instant::now();
        }
        let wait = tokio::time::sleep(STREAM_LOOK);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                _ = &mut wait => break,
                incoming = rx.next() => match incoming {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                    Some(Ok(_)) => {}
                },
            }
        }
    }
}

// ---- browsing results and drafting from the panel ---------------------------------------
//
// The panel is also a way through the workspace's results: pick a plan, see
// its people, open one's LinkedIn, and have a message drafted and queued in
// one press. Drafting is the app's own `outreach::draft_new` (never a copy of
// it), as the person who signed the extension in, with their rights.

type Told = (StatusCode, String);

fn told(code: StatusCode, why: &str) -> Told {
    (code, why.to_string())
}

fn oops(what: &str, e: impl std::fmt::Display) -> Told {
    tracing::error!("extension {what}: {e:#}");
    told(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

fn answer(r: Result<Value, Told>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err((code, why)) => refused(code, &why),
    }
}

/// Every plan of the workspace. The panel lists people for the ones that
/// find people or rows; reports and files are read in the app.
pub(super) async fn plans_json(state: &App, c: &Ext) -> Result<Value, Told> {
    let list = store::list_plans(&state.db, c.workspace).await.map_err(|e| oops("plans", e))?;
    let out: Vec<Value> = list
        .iter()
        .map(|p| {
            json!({
                "id": p.plan.plan_id,
                "name": p.plan.source,
                "results": p.prospects,
                "last_run": p.last_execution_at,
                "last_status": p.last_execution_status,
                "people": matches!(p.plan.kind_of(), store::PlanKind::Prospects | store::PlanKind::Artifacts),
                // A table of results: what the Apply tab lists as jobs to open.
                "table": p.plan.kind_of() == store::PlanKind::Artifacts,
                "running": p.active_execution_id.is_some(),
                // It finds people, so it can search LinkedIn in this browser (`ext_linkedin.rs`).
                "linkedin": p.plan.kind_of() == store::PlanKind::Prospects,
                // Its search is still being written (or could not be): not runnable yet.
                "drafting": store::draft_in_progress(&p.plan.draft_status),
                "failed": store::normalize_draft_status(&p.plan.draft_status) == "failed",
            })
        })
        .collect();
    Ok(json!({ "plans": out, "can_run": c.can_plans }))
}

async fn plans(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    match ext_caller(&state, &headers, peer).await {
        Ok(c) => answer(plans_json(&state, &c).await),
        Err(r) => r,
    }
}

/// Start a run of a plan: every check a run started in the app passes (card,
/// credit, already running), billed to the workspace the same way.
async fn run_plan(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !c.can_plans {
        return refused(StatusCode::FORBIDDEN, "your role in this workspace can't run plans");
    }
    let _ = store::record_api_audit(&state.db, Some(c.workspace), Some(c.key_id), &c.ip, "ext-run", "/ext/v1/plans/run").await;
    match super::runner::start(&state, c.workspace, id, "extension", Default::default()).await {
        Ok(execution_id) => Json(json!({ "ok": true, "id": execution_id })).into_response(),
        Err(e) => run_refused(&e),
    }
}

/// Why a run could not start, as the panel is told it.
pub(super) fn run_refused(e: &anyhow::Error) -> Response {
    let msg = format!("{e:#}");
    let code = if msg.contains("payment method") {
        StatusCode::PAYMENT_REQUIRED
    } else if msg.contains("already running") || msg.contains("cannot run yet") {
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_REQUEST
    };
    refused(code, &msg)
}

/// Stop a plan's run: the person's own Stop, as in the app (the run ends
/// `cancelled`). Only the plan is named; its active run is looked up here.
async fn stop_plan(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !c.can_plans {
        return refused(StatusCode::FORBIDDEN, "your role in this workspace can't stop runs");
    }
    let _ = store::record_api_audit(&state.db, Some(c.workspace), Some(c.key_id), &c.ip, "ext-run", "/ext/v1/plans/stop").await;
    let active = match store::list_plans(&state.db, c.workspace).await {
        Ok(list) => list.into_iter().find(|p| p.plan.plan_id == id).map(|p| p.active_execution_id),
        Err(e) => {
            tracing::error!("extension stop: {e:#}");
            return refused(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    let Some(active) = active else { return refused(StatusCode::NOT_FOUND, "plan not found") };
    let Some(execution_id) = active else { return Json(json!({ "ok": true })).into_response() };
    match super::api::stop_run(&state, c.workspace, execution_id).await {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => {
            tracing::error!("extension stop: {e:#}");
            refused(StatusCode::INTERNAL_SERVER_ERROR, "the run could not be stopped — try again")
        }
    }
}

#[derive(Deserialize)]
struct NewPlan {
    brief: String,
}

/// A new search plan from a sentence, through the app's own
/// `create_plan_from_brief`: the row exists at once as `drafting`, and the
/// search is written behind it. Nothing runs until Run is pressed.
async fn new_plan(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(b): Json<NewPlan>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !c.can_plans {
        return refused(StatusCode::FORBIDDEN, "your role in this workspace can't create plans");
    }
    if let Err(wait) = crate::throttle::APPLY_CALLS.hit(&format!("plan:{}", c.workspace)) {
        return refused(StatusCode::TOO_MANY_REQUESTS, &format!("that's a lot at once — try again in {wait}s"));
    }
    let _ = store::record_api_audit(&state.db, Some(c.workspace), Some(c.key_id), &c.ip, "ext-plan", "/ext/v1/plans").await;
    let body = super::api::NewPlanBody { brief: b.brief, name: String::new(), target: None, effort: None, columns: Vec::new(), sites: String::new(), kind: None, require: None };
    match super::api::create_plan_from_brief(&state, c.workspace, body).await {
        Ok(p) => Json(json!({ "ok": true, "id": p.plan_id })).into_response(),
        Err(e) => refused(StatusCode::BAD_REQUEST, &format!("{e:#}")),
    }
}

/// The newest draft to each result, by its reference ("p:12", "a:7").
async fn drafts_by_result(state: &App, workspace: i64) -> anyhow::Result<std::collections::HashMap<String, OutreachRow>> {
    let mut by: std::collections::HashMap<String, OutreachRow> = std::collections::HashMap::new();
    // Newest first, so the first one seen for a result is the one to show.
    for o in store::list_outreach(&state.db, workspace, 1000).await? {
        let key = match (o.prospect_id, o.artifact_id) {
            (Some(p), _) => format!("p:{p}"),
            (None, Some(a)) => format!("a:{a}"),
            _ => continue,
        };
        by.entry(key).or_insert(o);
    }
    Ok(by)
}

/// A result's draft as the panel shows it: where it stands, and (queued or
/// not) what would be filled in.
fn draft_state(o: &OutreachRow) -> Value {
    // The app's own compose links (absent when the email is too long for one).
    let links = super::mcp_api::draft_view(o);
    let has_email = !o.recipient_email.trim().is_empty();
    json!({
        "id": o.outreach_id,
        "queued": o.sent_at.is_none() && !o.send_channel.is_empty(),
        "sent": o.sent_at.is_some(),
        "item": queue_item(o),
        "gmail": if has_email { links["gmail_url"].clone() } else { Value::Null },
        "outlook": if has_email { links["outlook_url"].clone() } else { Value::Null },
    })
}

#[derive(Deserialize)]
struct PeopleQuery {
    plan_id: i64,
    #[serde(default)]
    q: String,
    #[serde(default)]
    offset: i64,
}

const PEOPLE_PAGE: i64 = 50;

/// One plan's results, as people: who they are, their LinkedIn when the row
/// has one, and the draft already written to them, if any. Scraped text: the
/// panel shows it as text.
pub(super) async fn people_json(state: &App, c: &Ext, plan_id: i64, q: &str, offset: i64) -> Result<Value, Told> {
    let plan = store::get_plan(&state.db, c.workspace, plan_id).await.map_err(|e| oops("people", e))?.ok_or_else(|| told(StatusCode::NOT_FOUND, "plan not found"))?;
    let search: String = q.chars().take(200).collect();
    let offset = offset.max(0);
    let drafts = drafts_by_result(state, c.workspace).await.map_err(|e| oops("people", e))?;
    let mut items: Vec<Value> = Vec::new();
    let total;
    match plan.kind_of() {
        store::PlanKind::Prospects => {
            let filter = store::ProspectFilter { plan_id: Some(plan.plan_id), min_value: 0, search, limit: PEOPLE_PAGE, offset, added_first: true };
            let (rows, n) = store::list_prospects(&state.db, c.workspace, &filter).await.map_err(|e| oops("people", e))?;
            total = n;
            for p in rows {
                let r = format!("p:{}", p.prospect_id);
                items.push(json!({
                    "ref": r, "name": p.name, "title": p.title, "company": p.company, "email": p.email,
                    "linkedin": crate::outreach::prospect_linkedin(&p).unwrap_or_default(),
                    "added": p.first_seen_utc,
                    "draft": drafts.get(&r).map(draft_state),
                }));
            }
        }
        store::PlanKind::Artifacts => {
            let cols = crate::artifact::output_columns(&crate::artifact::parse_schema(&plan.fields_schema_json));
            let filter = store::ArtifactFilter { plan_id: Some(plan.plan_id), search, limit: PEOPLE_PAGE, offset, added_first: true };
            let (rows, n) = store::list_artifacts(&state.db, c.workspace, &filter).await.map_err(|e| oops("people", e))?;
            total = n;
            for a in rows {
                let who = crate::outreach::recipient_from_record(&a.title, &a.fields, &cols);
                let r = format!("a:{}", a.artifact_id);
                items.push(json!({
                    "ref": r, "name": if who.name.trim().is_empty() { a.title.clone() } else { who.name.clone() },
                    "title": who.title, "company": who.company, "email": who.email,
                    "linkedin": crate::outreach::record_linkedin(&a, &cols).unwrap_or_default(),
                    "added": a.first_seen_utc,
                    "draft": drafts.get(&r).map(draft_state),
                }));
            }
        }
        _ => return Err(told(StatusCode::BAD_REQUEST, "this plan collects a report or files, not people")),
    }
    Ok(json!({ "people": items, "total": total, "offset": offset, "page": PEOPLE_PAGE }))
}

async fn people(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<PeopleQuery>) -> Response {
    match ext_caller(&state, &headers, peer).await {
        Ok(c) => answer(people_json(&state, &c, q.plan_id, &q.q, q.offset).await),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct DraftBody {
    /// "p:12" or "a:7", as `/people` gave it.
    #[serde(rename = "ref")]
    result: String,
    /// `false` for a draft that is going to email: written (or reused), not
    /// put on the LinkedIn queue. Left out, it is queued, as it always was.
    #[serde(default = "yes")]
    queue: bool,
}

fn yes() -> bool {
    true
}

/// Draft a message to one result and put it on the LinkedIn queue. A result
/// that already has a draft not yet sent is not drafted (and paid for) again:
/// that draft is queued. Nothing is sent: the person presses Send.
pub(super) async fn draft_and_queue(state: &App, c: &Ext, result: &str) -> Result<Value, Told> {
    draft_for(state, c, result, true).await
}

/// The unsent draft to a result, written now if there is none; `queue` also
/// puts it on the LinkedIn queue. One draft serves every way of sending it.
async fn draft_for(state: &App, c: &Ext, result: &str, queue: bool) -> Result<Value, Told> {
    if !c.can_plans {
        return Err(told(StatusCode::FORBIDDEN, "your role in this workspace can't draft outreach"));
    }
    let (prospect_id, artifact_id) = match result.split_once(':') {
        Some(("p", n)) => (n.parse::<i64>().ok(), None),
        Some(("a", n)) => (None, n.parse::<i64>().ok()),
        _ => (None, None),
    };
    if prospect_id.is_none() && artifact_id.is_none() {
        return Err(told(StatusCode::BAD_REQUEST, "pick a person from the list"));
    }
    let existing = drafts_by_result(state, c.workspace).await.map_err(|e| oops("draft", e))?.remove(result).filter(|o| o.sent_at.is_none());
    let id = match existing {
        Some(o) => o.outreach_id,
        None => {
            let person = match c.person {
                Some(p) => store::get_account(&state.db, p).await.ok().flatten(),
                None => None,
            }
            .ok_or_else(|| told(StatusCode::FORBIDDEN, "sign in to Huntwell from the extension again"))?;
            // Going to email (not the LinkedIn queue): there has to be an
            // address, and one that can receive mail, before a draft is paid for.
            if !queue {
                let email = result_email(state, c.workspace, prospect_id, artifact_id).await;
                if email.is_empty() {
                    return Err(told(StatusCode::BAD_REQUEST, "there is no email address for this person, so no message was written"));
                }
                if crate::deliverable::cannot_receive(&email).await {
                    return Err(told(StatusCode::BAD_REQUEST, "this person's email address cannot receive mail (its domain has no mail server), so no message was written"));
                }
            }
            let w = super::outreach::Writer::for_person(state, c.workspace, &person).await;
            let body = super::outreach::CreateBody { prospect_id, recipient: None, artifact_id, plan_id: None, design_id: None };
            let _ = store::record_api_audit(&state.db, Some(c.workspace), Some(c.key_id), &c.ip, "ext-draft", "/ext/v1/draft").await;
            super::outreach::draft_new(state, &w, body).await.map_err(|e| (e.0, e.1))?.outreach_id
        }
    };
    if queue {
        return queue_on_linkedin(state, c.workspace, id).await;
    }
    let o = store::get_outreach(&state.db, c.workspace, id).await.map_err(|e| oops("draft", e))?.ok_or_else(|| told(StatusCode::NOT_FOUND, "draft not found"))?;
    Ok(json!({ "draft": draft_state(&o) }))
}

async fn draft(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(b): Json<DraftBody>) -> Response {
    match ext_caller(&state, &headers, peer).await {
        Ok(c) => answer(draft_for(&state, &c, &b.result, b.queue).await),
        Err(r) => r,
    }
}

/// The email address a result holds, or "" (also for one already marked undeliverable).
async fn result_email(state: &App, workspace: i64, prospect_id: Option<i64>, artifact_id: Option<i64>) -> String {
    if let Some(pid) = prospect_id {
        return match store::get_prospect(&state.db, workspace, pid).await {
            Ok(Some(p)) if p.email_status != "undeliverable" => p.email.trim().to_string(),
            _ => String::new(),
        };
    }
    let Some(aid) = artifact_id else { return String::new() };
    let Ok(Some(a)) = store::get_artifact(&state.db, workspace, aid).await else { return String::new() };
    let Ok(Some(plan)) = store::get_plan(&state.db, workspace, a.plan_id).await else { return String::new() };
    let cols = crate::artifact::output_columns(&crate::artifact::parse_schema(&plan.fields_schema_json));
    crate::outreach::recipient_from_record(&a.title, &a.fields, &cols).email
}

/// The profile link of the result a draft was written to, read from the result as it is now.
async fn source_linkedin(state: &App, workspace: i64, o: &OutreachRow) -> Option<String> {
    if let Some(pid) = o.prospect_id {
        let p = store::get_prospect(&state.db, workspace, pid).await.ok()??;
        return crate::outreach::prospect_linkedin(&p);
    }
    let a = store::get_artifact(&state.db, workspace, o.artifact_id?).await.ok()??;
    let plan = store::get_plan(&state.db, workspace, a.plan_id).await.ok()??;
    let cols = crate::artifact::output_columns(&crate::artifact::parse_schema(&plan.fields_schema_json));
    crate::outreach::record_linkedin(&a, &cols)
}

/// Put a draft on the LinkedIn queue and answer with it as a queue item.
async fn queue_on_linkedin(state: &App, workspace: i64, id: i64) -> Result<Value, Told> {
    let o = store::get_outreach(&state.db, workspace, id).await.map_err(|e| oops("queue", e))?.ok_or_else(|| told(StatusCode::NOT_FOUND, "draft not found"))?;
    // A draft written before the result's profile link was known (or read)
    // gets it now, so the queue opens the profile and not a search.
    if o.recipient_linkedin.trim().is_empty() {
        if let Some(url) = source_linkedin(state, workspace, &o).await {
            store::set_outreach_linkedin(&state.db, workspace, id, &url).await.map_err(|e| oops("queue", e))?;
        } else if o.recipient_name.trim().is_empty() {
            return Err(told(StatusCode::BAD_REQUEST, "this result has no name or LinkedIn profile to send to"));
        }
    }
    store::set_outreach_queue(&state.db, workspace, id, Some("linkedin"), None).await.map_err(|e| oops("queue", e))?;
    let o = store::get_outreach(&state.db, workspace, id).await.map_err(|e| oops("queue", e))?.ok_or_else(|| told(StatusCode::NOT_FOUND, "draft not found"))?;
    Ok(json!({ "draft": draft_state(&o) }))
}

/// Queue a draft that already exists (one written in the app, say).
async fn queue_from_panel(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !c.can_plans {
        return refused(StatusCode::FORBIDDEN, "your role in this workspace can't change outreach");
    }
    answer(queue_on_linkedin(&state, c.workspace, id).await)
}

async fn sent(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>, Json(b): Json<SentBody>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !c.can_plans {
        return refused(StatusCode::FORBIDDEN, "your role in this workspace can't send outreach");
    }
    match store::mark_outreach_sent(&state.db, c.workspace, id, clean_via(&b.via)).await {
        Ok(Some(o)) => {
            if let Some(p) = c.person {
                log_to_crm(&state, c.workspace, p, &o).await;
            }
            Json(json!({ "ok": true })).into_response()
        }
        Ok(None) => refused(StatusCode::NOT_FOUND, "draft not found"),
        Err(e) => {
            tracing::error!("extension sent: {e:#}");
            refused(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

async fn unqueue(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !c.can_plans {
        return refused(StatusCode::FORBIDDEN, "your role in this workspace can't change outreach");
    }
    match store::set_outreach_queue(&state.db, c.workspace, id, None, None).await {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => refused(StatusCode::NOT_FOUND, "draft not found"),
        Err(e) => {
            tracing::error!("extension unqueue: {e:#}");
            refused(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

/// Signing out revokes the key, so a signed-out browser holds nothing that works.
async fn signout(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let _ = store::revoke_api_key(&state.db, c.workspace, c.key_id).await;
    Json(json!({ "ok": true })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_chrome_extension_redirect_is_accepted() {
        let id = "cicgcidophbcmijifdjjmgphkhggaddi";
        assert_eq!(redirect_extension_id(&format!("https://{id}.chromiumapp.org/cb")).as_deref(), Some(id));
        // The same ids, as the origin of the extension's own pages.
        let ours = format!("chrome-extension://{BUILT_IN_ID}");
        assert_eq!(extension_origin(&ours, false), Some(ours.as_str()));
        let other = format!("chrome-extension://{}", "b".repeat(32));
        assert_eq!(extension_origin(&other, false), None, "another extension is not answered");
        assert!(extension_origin(&other, true).is_some(), "a dev server answers any build");
        for bad in ["https://evil.example", "chrome-extension://short", "null", ""] {
            assert_eq!(extension_origin(bad, true), None, "{bad}");
        }
        assert_eq!(redirect_extension_id(&format!("https://{id}.chromiumapp.org/")).as_deref(), Some(id));
        for bad in [
            format!("http://{id}.chromiumapp.org/cb"),
            format!("https://{id}.chromiumapp.org:8443/cb"),
            format!("https://user@{id}.chromiumapp.org/cb"),
            format!("https://{id}.chromiumapp.org/cb?x=1"),
            format!("https://{id}.chromiumapp.org/cb#x"),
            format!("https://{id}.chromiumapp.org.evil.com/cb"),
            "https://evil.com/cb".to_string(),
            "https://zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz.chromiumapp.org/cb".to_string(),
            "https://short.chromiumapp.org/cb".to_string(),
        ] {
            assert_eq!(redirect_extension_id(&bad), None, "{bad}");
        }
    }

    #[test]
    fn pkce_is_unpadded_base64url_sha256() {
        // Computed independently: python3 -c "import hashlib,base64;
        // print(base64.urlsafe_b64encode(hashlib.sha256(b'…').digest()).rstrip(b'='))"
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r7wW1gFWZtXbCM"), "UW0sY8XlhpiN6euXC1LRzOoY9ksy4NEq4Dxmq9dIS1o");
        assert!(valid_challenge("UW0sY8XlhpiN6euXC1LRzOoY9ksy4NEq4Dxmq9dIS1o"));
        assert!(!valid_challenge("short") && !valid_challenge("UW0sY8XlhpiN6euXC1LRzOoY9ksy4NEq4Dxmq9dIS1="));
    }

    #[test]
    fn reddit_usernames_come_from_any_common_form() {
        for (raw, want) in [("spez", "spez"), ("u/spez", "spez"), ("/u/Some_User-1", "Some_User-1"), ("https://www.reddit.com/user/spez/", "spez"), ("https://reddit.com/u/spez?x=1", "spez")] {
            assert_eq!(store::reddit_username(raw).as_deref(), Some(want), "{raw}");
        }
        for bad in ["", "ab", "a b c", "this_name_is_far_too_long_for_reddit", "spez!", "<script>"] {
            assert_eq!(store::reddit_username(bad), None, "{bad}");
        }
    }
}
