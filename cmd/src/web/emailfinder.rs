//! Email finder: who may ask `crate::emailfinder` for a person's address, what
//! it costs, and the workspace's record of what it was told.
//!
//! A module (`store::MODULE_EMAIL_FINDER`), checked on every route. A lookup
//! needs the plans permission and credit, like a run; each NeverBounce check
//! it makes is billed to the workspace as the tokens its price buys, the way
//! a web search is. Reading the site is ours and free.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::api::require_cap;
use super::auth::AuthUser;
use super::{bad_request, not_found, ApiError, App};
use crate::emailfinder as finder;
use crate::store::{self, TokenUsage};

pub fn routes() -> Router<App> {
    Router::new().route("/email-finder", get(list).post(find)).route("/email-finder/{id}", delete(remove))
}

/// The module's gate: a workspace without it is told the page is not there.
async fn gate(state: &App, acc: &store::Account) -> Result<(), ApiError> {
    if store::has_module(&state.db, acc.tenant(), store::MODULE_EMAIL_FINDER).await {
        Ok(())
    } else {
        Err(not_found("not found"))
    }
}

async fn list(State(state): State<App>, AuthUser(acc): AuthUser) -> Result<Json<Value>, ApiError> {
    gate(&state, &acc).await?;
    let items = store::list_email_guesses(&state.db, acc.tenant(), 500).await?;
    Ok(Json(json!({ "items": items, "ready": finder::configured() })))
}

async fn remove(State(state): State<App>, AuthUser(acc): AuthUser, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    gate(&state, &acc).await?;
    require_cap(&state, &acc, store::CAP_PLANS).await?;
    if !store::delete_email_guess(&state.db, acc.tenant(), id).await? {
        return Err(not_found("not found"));
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct FindBody {
    name: String,
    website: String,
}

async fn find(State(state): State<App>, AuthUser(acc): AuthUser, Json(b): Json<FindBody>) -> Result<Json<Value>, ApiError> {
    gate(&state, &acc).await?;
    require_cap(&state, &acc, store::CAP_PLANS).await?;
    let typed = b.name.trim();
    if typed.chars().count() > 120 || typed.chars().any(char::is_control) {
        return Err(bad_request("the name must be under 120 characters, on one line"));
    }
    let name = finder::parse_name(typed).ok_or_else(|| bad_request("enter their first and last name"))?;
    let host = finder::host_of_input(&b.website).ok_or_else(|| bad_request("enter the company's website, like acme.com"))?;
    if finder::is_mail_provider(&host) {
        return Err(bad_request(format!("{host} is a mail provider, not a company's website")));
    }
    if !finder::configured() {
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, "the email finder isn't set up on this server yet".into()));
    }
    let workspace = acc.tenant();
    crate::throttle::EMAIL_LOOKUPS
        .hit(&workspace.to_string())
        .map_err(|wait| ApiError(StatusCode::TOO_MANY_REQUESTS, format!("that's a lot of lookups at once — try again in {wait}s")))?;
    if store::account_credit_micros(&state.db, workspace).await? <= 0 {
        return Err(ApiError(StatusCode::PAYMENT_REQUIRED, "no credits remaining — buy credits in Usage & billing to look people up".into()));
    }

    let site = finder::read_site_cached(&host).await;
    let guess = if crate::deliverable::cannot_receive(&format!("someone@{}", site.mail_domain)).await {
        // Nothing receives mail there: no check would say otherwise, and each is paid.
        finder::Guess::nothing("no_mail_server")
    } else {
        finder::decide(&finder::candidates(&site, &name), finder::MAX_CHECKS, finder::CHECK_FOR, |email| async move { finder::check(&email).await }).await
    };
    bill(&state, workspace, guess.checks).await;

    // What the page's details show. The addresses are scraped: text, there.
    let detail = json!({
        "guesses": guess.guesses,
        "tried": guess.tried,
        "mail_domain": site.mail_domain,
        "pages": site.pages,
        "patterns": site.patterns,
        "addresses": site.addresses.iter().take(40).collect::<Vec<_>>(),
    });
    let row = store::add_email_guess(
        &state.db,
        workspace,
        acc.account_id,
        &store::NewEmailGuess {
            name: typed,
            website: &host,
            email: &guess.email,
            confidence: guess.confidence,
            pattern: &guess.pattern,
            source: guess.source,
            reason: guess.reason,
            checks: guess.checks,
            detail: &detail,
        },
    )
    .await?;
    Ok(Json(json!({ "item": row })))
}

/// Bill a lookup's checks to the workspace as the tokens their price buys at
/// its rate, with NeverBounce's fee as our cost. A failure is logged, not
/// shown: they have their answer.
async fn bill(state: &App, workspace: i64, checks: i64) {
    if checks <= 0 {
        return;
    }
    let rate = store::sell_rate(&state.db, workspace).await.unwrap_or(0.0);
    let tokens = super::chat::search_tokens(checks, finder::charge_usd_per_1000(), rate);
    if let Err(e) = store::charge_account_usage(&state.db, workspace, TokenUsage { input: tokens, ..Default::default() }, finder::fee_micros(checks)).await {
        tracing::error!(account = workspace, "email finder checks not billed: {e:#}");
    }
}
