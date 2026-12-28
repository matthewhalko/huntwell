//! Huntwell for Chrome's Apply tab (`extension/apply.js`): the server's side
//! of filling a job application from a resume. `crate::apply` is what the
//! model is asked and what its answer is held to; this is who may ask, what
//! it costs, and the list of jobs a search plan found.
//!
//! Nothing about the person is kept here: the resume comes in, the profile
//! goes back, and the panel holds both (the resume in the browser, so it can
//! be attached to a form). Matching a form is given the form's labels and
//! never the profile. **Nothing submits: the person does.**

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::extension::{ext_caller, refused, Ext};
use super::App;
use crate::apply;
use crate::llm::LlmError;
use crate::store;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/apply/resume", post(resume).layer(axum::extract::DefaultBodyLimit::max(apply::MAX_FILE + 1024)))
        .route("/apply/match", post(match_form))
        .route("/apply/traps", post(traps))
        .route("/apply/jobs", get(jobs))
}

/// The checks both paid calls make before anything is spent: may use it, not
/// too fast, has credit, and there is a model. The model is the assistant's.
async fn paid(state: &App, c: &Ext, what: &str) -> Result<String, Response> {
    if !c.can_plans {
        return Err(refused(StatusCode::FORBIDDEN, "your role in this workspace can't use this"));
    }
    if let Err(wait) = crate::throttle::APPLY_CALLS.hit(&c.workspace.to_string()) {
        return Err(refused(StatusCode::TOO_MANY_REQUESTS, &format!("that's a lot at once — try again in {wait}s")));
    }
    match store::account_credit_micros(&state.db, c.workspace).await {
        Ok(n) if n > 0 => {}
        Ok(_) => return Err(refused(StatusCode::PAYMENT_REQUIRED, "no credits remaining — buy credits in Huntwell to keep going")),
        Err(e) => {
            tracing::error!("extension apply: {e:#}");
            return Err(refused(StatusCode::INTERNAL_SERVER_ERROR, "internal error"));
        }
    }
    let Some(model) = super::ext_assistant::model(state, c.workspace).await else {
        return Err(refused(StatusCode::SERVICE_UNAVAILABLE, "this isn't set up on this server yet"));
    };
    let _ = store::record_api_audit(&state.db, Some(c.workspace), Some(c.key_id), &c.ip, "ext-apply", what).await;
    Ok(model)
}

async fn bill<T>(state: &App, workspace: i64, called: &apply::Called<T>) {
    if called.usage.is_zero() {
        return;
    }
    if let Err(e) = store::charge_account_usage(&state.db, workspace, called.usage, called.cost_micros).await {
        tracing::error!(account = workspace, "extension apply not billed: {e:#}");
    }
}

fn model_failed(e: anyhow::Error) -> Response {
    tracing::warn!("extension apply: {e:#}");
    if let Some(u) = e.downcast_ref::<apply::Unusable>() {
        return refused(StatusCode::UNPROCESSABLE_ENTITY, &format!("{u} — try again"));
    }
    match e.downcast_ref::<LlmError>() {
        Some(LlmError::RateLimited { .. }) => refused(StatusCode::TOO_MANY_REQUESTS, "the model is busy right now — try again in a minute"),
        _ => refused(StatusCode::SERVICE_UNAVAILABLE, "that couldn't be done just now — try again in a moment"),
    }
}

/// A resume file (the request's body, as it is) → the profile read from it.
/// The file is read and dropped; nothing of it is stored.
async fn resume(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    // Before anything is paid for: a file that cannot be read costs nothing.
    let bytes = body.to_vec();
    let text = match tokio::task::spawn_blocking(move || apply::resume_text(&bytes)).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => return refused(StatusCode::UNPROCESSABLE_ENTITY, &e.to_string()),
        Err(_) => return refused(StatusCode::UNPROCESSABLE_ENTITY, "that file could not be read"),
    };
    let model = match paid(&state, &c, "/ext/v1/apply/resume").await {
        Ok(m) => m,
        Err(r) => return r,
    };
    match apply::read_resume(&model, &text).await {
        Ok(called) => {
            bill(&state, c.workspace, &called).await;
            Json(json!({ "profile": called.value })).into_response()
        }
        Err(e) => model_failed(e),
    }
}

#[derive(Deserialize)]
struct TrapsBody {
    #[serde(default)]
    title: String,
    fields: Vec<apply::Seen>,
    #[serde(default)]
    notes: Vec<String>,
}

/// How likely each field of the form is a trap for software, from Jev: for
/// workspaces with the Jev layer (`store::MODULE_JEV`) on a server with its
/// key. Anything else, and any failure, answers `on: false` and the extension
/// goes by its own rules, as it did before. Billed like Jev in a run: its
/// price on admin → Models, as tokens at the workspace's rate.
async fn traps(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(b): Json<TrapsBody>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let off = || Json(json!({ "on": false })).into_response();
    let held_off = matches!(crate::config::get("HUNTWELL_JEV").as_deref().map(str::trim), Some("off") | Some("0") | Some("false"));
    if b.fields.is_empty() || held_off || !crate::jev::configured() || !store::has_module(&state.db, c.workspace, store::MODULE_JEV).await {
        return off();
    }
    if !c.can_plans || crate::throttle::APPLY_CALLS.hit(&c.workspace.to_string()).is_err() || !matches!(store::account_credit_micros(&state.db, c.workspace).await, Ok(n) if n > 0) {
        return off();
    }
    let _ = store::record_api_audit(&state.db, Some(c.workspace), Some(c.key_id), &c.ip, "ext-apply", "/ext/v1/apply/traps").await;
    // Never longer than a person would wait for a form to start filling.
    let asked = tokio::time::timeout(std::time::Duration::from_secs(8), apply::traps(&b.title, &b.fields, &b.notes)).await;
    let (scores, page, tokens) = match asked {
        Ok(Ok(got)) => got,
        Ok(Err(e)) => {
            tracing::warn!("extension apply traps: {e:#}");
            return off();
        }
        Err(_) => return off(),
    };
    let price = crate::jev::parse_price(store::get_setting(&state.db, crate::jev::CHARGE_SETTING).await.ok().flatten().as_deref()).unwrap_or_else(crate::jev::cost_usd_per_mtoken);
    let charge = (tokens.max(0) as f64 * price - 1e-9).ceil().max(0.0);
    let usage = match store::sell_rate(&state.db, c.workspace).await {
        Ok(rate) if charge > 0.0 && rate > 0.0 => store::TokenUsage { input: (charge / rate).ceil() as i64, ..Default::default() },
        _ => store::TokenUsage::default(),
    };
    if let Err(e) = store::charge_account_usage(&state.db, c.workspace, usage, crate::jev::cost_micros(tokens)).await {
        tracing::error!(account = c.workspace, "extension apply traps not billed: {e:#}");
    }
    let scores: serde_json::Map<String, Value> = scores.into_iter().map(|(id, p)| (id.to_string(), json!(p))).collect();
    Json(json!({ "on": true, "scores": scores, "page": page })).into_response()
}

#[derive(Deserialize)]
struct MatchBody {
    fields: Vec<apply::Field>,
}

/// The fields the extension could not place → which profile key goes in each.
async fn match_form(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(b): Json<MatchBody>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if b.fields.is_empty() {
        return Json(json!({ "matches": {} })).into_response();
    }
    if b.fields.len() > apply::MAX_FIELDS {
        return refused(StatusCode::PAYLOAD_TOO_LARGE, "this form has too many fields to match at once");
    }
    let model = match paid(&state, &c, "/ext/v1/apply/match").await {
        Ok(m) => m,
        Err(r) => return r,
    };
    match apply::match_fields(&model, &b.fields).await {
        Ok(called) => {
            bill(&state, c.workspace, &called).await;
            Json(json!({ "matches": called.value })).into_response()
        }
        Err(e) => model_failed(e),
    }
}

#[derive(Deserialize)]
struct JobsQuery {
    plan_id: i64,
    #[serde(default)]
    q: String,
    #[serde(default)]
    offset: i64,
}

const JOBS_PAGE: i64 = 50;

/// An http(s) address, or nothing: a row's link is scraped.
fn web_link(url: &str) -> Option<&str> {
    let u = url.trim();
    let low = u.to_ascii_lowercase();
    ((low.starts_with("https://") || low.starts_with("http://")) && u.len() <= 2000 && !u.chars().any(|c| c.is_whitespace() || c.is_control())).then_some(u)
}

/// A table plan's rows as things to open: the title, the row's link, and its
/// first few columns as one line. For a plan that found job postings. Scraped
/// text: the panel shows it as text.
async fn jobs(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<JobsQuery>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let plan = match store::get_plan(&state.db, c.workspace, q.plan_id).await {
        Ok(Some(p)) => p,
        Ok(None) => return refused(StatusCode::NOT_FOUND, "plan not found"),
        Err(e) => {
            tracing::error!("extension jobs: {e:#}");
            return refused(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    if plan.kind_of() != store::PlanKind::Artifacts {
        return refused(StatusCode::BAD_REQUEST, "this plan does not collect a table of results");
    }
    let offset = q.offset.max(0);
    let filter = store::ArtifactFilter { plan_id: Some(plan.plan_id), search: q.q.chars().take(200).collect(), limit: JOBS_PAGE, offset, added_first: true };
    let (rows, total) = match store::list_artifacts(&state.db, c.workspace, &filter).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("extension jobs: {e:#}");
            return refused(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    let items: Vec<Value> = rows
        .iter()
        .map(|a| {
            // The row's own link, else the first link among its columns.
            let link = web_link(&a.url).map(str::to_string).or_else(|| {
                a.fields.as_object().and_then(|o| o.values().filter_map(Value::as_str).find_map(|v| web_link(v).map(str::to_string)))
            });
            let sub: Vec<String> = a
                .fields
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(_, v)| v.as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty() && web_link(v).is_none() && *v != a.title.trim())
                .take(3)
                .map(|v| v.chars().take(60).collect())
                .collect();
            json!({ "ref": format!("a:{}", a.artifact_id), "title": a.title, "url": link, "sub": sub.join(" · "), "added": a.first_seen_utc })
        })
        .collect();
    Json(json!({ "jobs": items, "total": total, "offset": offset, "page": JOBS_PAGE })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_web_address_is_a_link() {
        assert_eq!(web_link(" https://jobs.example.com/1 "), Some("https://jobs.example.com/1"));
        assert!(web_link("javascript:alert(1)").is_none());
        assert!(web_link("https://a.example/ x").is_none());
        assert!(web_link("Remote").is_none());
    }
}
