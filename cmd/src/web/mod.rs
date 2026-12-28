//! The web application: JSON API, the embedded single-page UI, the token-gated
//! download API, the run spawner and the scheduler — one process, one port.

pub mod api;
pub mod auth;
pub mod billing;
pub mod dispatch;
pub mod public_api;
pub mod signing;
pub mod download;
pub mod runner;
pub mod scheduler;
pub mod seo;
pub mod outreach;
pub mod mcp_api;
pub mod crm;
pub mod contacts;
pub mod ext_apply;
pub mod ext_assistant;
pub mod ext_linkedin;
pub mod extension;
pub mod support;
pub mod chat;
pub mod emailfinder;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use rust_embed::RustEmbed;
use tokio::sync::{broadcast, Mutex};

use crate::store::Db;

#[derive(RustEmbed)]
#[folder = "../UI/web/dist"]
struct Assets;

/// One line of a run's output, fanned out to every SSE subscriber.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct LogEvent {
    pub execution_id: i64,
    pub seq: i64,
}

pub struct AppState {
    pub db: Db,
    pub active: Mutex<HashMap<i64, runner::ActiveRun>>,
    pub start_gate: Mutex<()>,
    pub log_tx: broadcast::Sender<LogEvent>,
    pub dev: bool,
    pub open_signup: bool,
}

pub type App = Arc<AppState>;

/// Every JSON error the API returns, so handlers can `?` freely.
pub struct ApiError(pub StatusCode, pub String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, axum::Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        let msg = format!("{e:#}");
        // Anything that reads like a validation failure is the caller's; the
        // rest is ours and gets logged rather than echoed in detail.
        if msg.contains("not found") {
            ApiError(StatusCode::NOT_FOUND, msg)
        } else if msg.contains("already") || msg.contains("must") || msg.contains("required") || msg.contains("invalid") {
            ApiError(StatusCode::BAD_REQUEST, msg)
        } else {
            tracing::error!("{msg}");
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
        }
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        anyhow::Error::from(e).into()
    }
}

/// The address a request came from, seen through whatever is in front.
///
/// `HUNTWELL_TRUST_PROXY` says what that is. Unset: the peer, which behind an
/// edge is the edge — every visitor looks the same, so rate limits and address
/// allowlists apply to all of them at once. `1`: the *last* `X-Forwarded-For`
/// entry, the one the edge appended, which a visitor cannot forge (the first
/// entry is whatever the visitor sent). `cloudflare`: `CF-Connecting-IP`, which
/// the tunnel sets and nothing else can reach the website to fake.
pub fn client_ip(headers: &axum::http::HeaderMap, peer: std::net::SocketAddr) -> std::net::IpAddr {
    let mode = crate::config::get("HUNTWELL_TRUST_PROXY").unwrap_or_default();
    client_ip_with(mode.trim(), headers, peer)
}

pub fn client_ip_with(mode: &str, headers: &axum::http::HeaderMap, peer: std::net::SocketAddr) -> std::net::IpAddr {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let forwarded_last = || header("x-forwarded-for").and_then(|ff| ff.rsplit(',').next().and_then(|s| s.trim().parse().ok()));
    match mode {
        "cloudflare" => header("cf-connecting-ip")
            .and_then(|v| v.trim().parse().ok())
            .or_else(forwarded_last)
            .unwrap_or(peer.ip()),
        "1" | "true" | "last" => forwarded_last().unwrap_or(peer.ip()),
        _ => peer.ip(),
    }
}

pub fn bad_request(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}
pub fn not_found(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, msg.into())
}

/// The all-in-one server: UI, API and an in-process scheduler. This is what
/// `huntwell serve` and dev.sh run, where one process is the whole product.
pub async fn serve(db: Db, addr: &str) -> Result<()> {
    serve_app(db, addr, true).await
}

/// The `website` service: the same UI and API with no scheduler, because the
/// scheduling service owns firing. The website runs on every node behind the
/// edge load balancer, so anything periodic in here would run once per node.
pub async fn serve_website(db: Db, addr: &str) -> Result<()> {
    serve_app(db, addr, false).await
}

async fn serve_app(db: Db, addr: &str, with_scheduler: bool) -> Result<()> {
    // The monolithic `serve` also drafts plans, so it needs the admin's model
    // choices the way the planning service does. Refreshed rather than pinned,
    // because this process outlives any one draft.
    crate::agent::refresh_stage_models(crate::store::stage_models(&db).await);
    // Runs left 'running' by a previous server are dead; say so before the
    // scheduler concludes those plans are busy. NOT in pool mode: pool runs
    // execute on remote slots and survive this process — the admin's heartbeat
    // reaper owns their staleness.
    if dispatch::mode() != dispatch::Mode::Pool {
        let stale = crate::store::abandon_stale_executions(&db).await?;
        if stale > 0 {
            tracing::warn!("marked {stale} run(s) from a previous server as failed");
        }
    }
    // Recomputing belongs to whoever fires. In the split the scheduling service
    // does it at startup; doing it here as well would repeat the same work once
    // per node, since the website runs on all of them.
    if with_scheduler {
        let n = crate::store::refresh_all_schedules(&db).await?;
        tracing::info!("recomputed {n} schedule(s)");
    }
    let _ = crate::store::delete_expired_sessions(&db).await;

    let (log_tx, _) = broadcast::channel(4096);
    let state: App = Arc::new(AppState {
        db,
        active: Mutex::new(HashMap::new()),
        start_gate: Mutex::new(()),
        log_tx,
        dev: crate::config::is_dev(),
        open_signup: crate::config::open_signup(),
    });
    if with_scheduler {
        // The all-in-one process is also the scheduler and, unless drafts are
        // queued for a planning service, the drafter. Same pid on those
        // heartbeats, so the admin can see they are this process, not a replica.
        crate::bus::start_heartbeat_as("scheduling");
        if !api::draft_queued() {
            crate::bus::start_heartbeat_as("planning");
        }
        scheduler::spawn(state.clone());
    }
    api::listen_metered_runs(state.clone());
    // Local dispatch: start runs that wait for room, as room opens.
    runner::spawn_local_queue(state.clone());
    ext_linkedin::spawn_sweep(state.db.clone());
    billing::spawn_auto_reload(state.db.clone());
    billing::spawn_signup_credit(state.db.clone());
    // Push plans' new results into connected CRMs (web::crm).
    crm::spawn_sync(state.db.clone());

    let app = Router::new()
        .nest("/api", api::router())
        // The public, versioned surface. `/api` is the UI's own and changes
        // with it; `/v1` is the promise.
        .nest("/v1", public_api::router())
        .nest("/dl", download::router())
        // Huntwell for Chrome: its own bearer key, its own small surface.
        .nest("/ext/v1", extension::public_router())
        // Slack's Events API: replies typed in a support chat's thread. Proved
        // by Slack's signature, not a session (`support::slack_events`).
        .route(crate::support::slack::EVENTS_PATH, axum::routing::post(support::slack_events))
        .route("/healthz", get(|| async { "ok" }))
        .route("/robots.txt", get(seo::robots))
        .route("/sitemap.xml", get(seo::sitemap))
        .fallback(get(static_handler))
        .layer(middleware::from_fn_with_state(state.clone(), harden_headers))
        .layer(tower_http::trace::TraceLayer::new_for_http())
        // MCP for the person's own Claude. Merged after the tracer on purpose:
        // its key may be in the URL (/mcp/{key}), and that must never be logged.
        .merge(mcp_api::router().layer(middleware::from_fn_with_state(state.clone(), harden_headers)))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("bind {addr}"))?;
    tracing::info!("huntwell listening on http://{addr}{}", if state.dev { " (dev mode)" } else { "" });
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(shutdown_signal(state.clone()))
        .await?;
    Ok(())
}

async fn shutdown_signal(state: App) {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutting down — stopping active runs");
    runner::stop_all(&state).await;
}

async fn harden_headers(State(state): State<App>, req: Request<Body>, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    // Nothing the API answers belongs in a browser cache: on a shared machine
    // the back button would otherwise show a signed-out user's data. A route
    // that set its own policy (the CSV downloads use ETags) keeps it.
    if (path.starts_with("/api/") || path.starts_with("/v1/") || path.starts_with("/dl/") || path.starts_with("/mcp")) && !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    // The UI is self-contained apart from Google Fonts, the Turnstile widget
    // (a script and an iframe from challenges.cloudflare.com) and the card
    // form, which is Stripe.js: a script, iframes and API calls, from the
    // origins Stripe documents for a CSP. The dev server proxies through, so
    // the same policy holds there.
    h.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self' https://challenges.cloudflare.com https://js.stripe.com https://*.js.stripe.com; \
             style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; \
             font-src 'self' https://fonts.gstatic.com data:; img-src 'self' data: blob: https://*.stripe.com; \
             connect-src 'self' https://api.stripe.com; \
             frame-src https://challenges.cloudflare.com https://js.stripe.com https://*.js.stripe.com https://hooks.stripe.com; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
    );
    if state.dev {
        h.insert("access-control-allow-credentials", HeaderValue::from_static("true"));
    }
    res
}

/// Serves the embedded UI, falling back to index.html for client-side routes.
/// Every index.html — the home page and each client-side route — goes out with
/// the head `seo` writes for that path.
async fn static_handler(uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path().trim_start_matches('/');
    let file_path = if path.is_empty() { "index.html" } else { path };
    let index = |data: std::borrow::Cow<'static, [u8]>| {
        let html = String::from_utf8_lossy(&data);
        match seo::route(uri.path()) {
            seo::Route::Redirect(to) => {
                let to = match uri.query() {
                    Some(q) => format!("{to}?{q}"),
                    None => to,
                };
                (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, to)]).into_response()
            }
            route => {
                let page = seo::render_index(&html, uri.path(), &seo::base_url(&headers));
                let mut res = asset_response("index.html", page.into_bytes());
                // Still the app — a person following a dead link lands on the
                // site — but a 404 to a crawler, not a copy of the home page.
                if matches!(route, seo::Route::NotFound) {
                    *res.status_mut() = StatusCode::NOT_FOUND;
                }
                res
            }
        }
    };
    match Assets::get(file_path) {
        Some(file) if file_path == "index.html" => index(file.data),
        Some(file) => asset_response(file_path, file.data.into_owned()),
        None => match Assets::get("index.html") {
            Some(file) => index(file.data),
            None => (
                StatusCode::NOT_FOUND,
                "UI bundle not built — run `npm run build` in UI/web (or ./dev.sh) and rebuild",
            )
                .into_response(),
        },
    }
}

fn asset_response(path: &str, data: Vec<u8>) -> Response {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let cache = if path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_str(mime.as_ref()).unwrap()),
            (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
        ],
        data,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_client_address_is_never_the_forgeable_end_of_the_chain() {
        let peer: std::net::SocketAddr = "10.150.0.2:5555".parse().unwrap();
        let mut h = axum::http::HeaderMap::new();
        // What a visitor sends, then what the edge appends.
        h.insert("x-forwarded-for", "1.2.3.4, 203.0.113.9".parse().unwrap());
        h.insert("cf-connecting-ip", "198.51.100.7".parse().unwrap());
        assert_eq!(client_ip_with("", &h, peer).to_string(), "10.150.0.2");
        assert_eq!(client_ip_with("1", &h, peer).to_string(), "203.0.113.9");
        assert_eq!(client_ip_with("cloudflare", &h, peer).to_string(), "198.51.100.7");
        h.remove("cf-connecting-ip");
        assert_eq!(client_ip_with("cloudflare", &h, peer).to_string(), "203.0.113.9");
        h.remove("x-forwarded-for");
        assert_eq!(client_ip_with("1", &h, peer).to_string(), "10.150.0.2");
    }
}
