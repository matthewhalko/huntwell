//! Chat: the app's conversations with the model. `crate::chat` answers; this
//! is who may ask, what it costs, and where the turns are kept.
//!
//! A chat belongs to the person who started it, in the workspace they were in
//! (`acc.tenant()`): teammates do not see each other's. Every answer is billed
//! to the workspace's wallet at its per-million-token rate, like a run, and a
//! web search it made is charged as a run's is. A question is stored only with
//! its answer: a failed call leaves nothing behind and costs nothing.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::api::require_cap;
use super::auth::AuthUser;
use super::{bad_request, not_found, ApiError, App};
use crate::chat::{self, Turn};
use crate::store::{self, ChatMessageRow, ChatSpend, TokenUsage};
use crate::websearch;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/chat", get(list).post(start))
        .route("/chat/{id}", get(one).post(ask).delete(remove))
}

#[derive(Deserialize)]
struct AskBody {
    question: String,
}

fn message_json(m: &ChatMessageRow) -> Value {
    let mut v = json!(m);
    // An answer is Markdown; rendered here, by the renderer the reports use
    // (raw HTML escaped, links only to the web).
    if m.role == "assistant" {
        v["html"] = json!(crate::report::to_html(&m.body));
    }
    v
}

async fn list(State(state): State<App>, AuthUser(acc): AuthUser) -> Result<Json<Value>, ApiError> {
    let items = store::list_chats(&state.db, acc.tenant(), acc.account_id, 200).await?;
    let ready = chat::model(&state.db, acc.tenant()).await.is_some();
    Ok(Json(json!({ "items": items, "ready": ready })))
}

async fn one(State(state): State<App>, AuthUser(acc): AuthUser, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let c = store::get_chat(&state.db, acc.tenant(), acc.account_id, id).await?.ok_or_else(|| not_found("chat not found"))?;
    let messages = store::chat_messages(&state.db, acc.tenant(), acc.account_id, id).await?;
    Ok(Json(json!({ "chat": c, "messages": messages.iter().map(message_json).collect::<Vec<_>>() })))
}

async fn remove(State(state): State<App>, AuthUser(acc): AuthUser, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    if !store::delete_chat(&state.db, acc.tenant(), acc.account_id, id).await? {
        return Err(not_found("chat not found"));
    }
    Ok(Json(json!({ "ok": true })))
}

fn question_of(b: &AskBody) -> Result<String, ApiError> {
    let q = b.question.trim();
    if q.is_empty() {
        return Err(bad_request("type a question"));
    }
    if q.chars().count() > chat::MAX_QUESTION {
        return Err(bad_request(format!("that is too long — keep a question under {} characters", chat::MAX_QUESTION)));
    }
    Ok(q.to_string())
}

/// The checks every answer makes before anything is spent: not too fast, has
/// credit, and there is a model to ask.
async fn paid_call_checks(state: &App, acc: &store::Account) -> Result<String, ApiError> {
    require_cap(state, acc, store::CAP_PLANS).await?;
    crate::throttle::CHAT_QUESTIONS
        .hit(&acc.account_id.to_string())
        .map_err(|wait| ApiError(StatusCode::TOO_MANY_REQUESTS, format!("that's a lot of questions at once — try again in {wait}s")))?;
    if store::account_credit_micros(&state.db, acc.tenant()).await? <= 0 {
        return Err(ApiError(StatusCode::PAYMENT_REQUIRED, "no credits remaining — buy credits in Usage & billing to keep chatting".into()));
    }
    chat::model(&state.db, acc.tenant()).await.ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "chat isn't set up on this server yet".into()))
}

/// The search an answer may use: the installation's switch and provider
/// (admin → Models → Web search), read here because this process has no run
/// to have read them for it. Off, or no key, and the model answers unaided.
async fn search_for(state: &App) -> Option<chat::Search> {
    let on = store::get_setting(&state.db, websearch::SETTING).await.ok().flatten().is_some_and(|v| v.trim() == "on");
    let provider = websearch::Provider::from_id(store::get_setting(&state.db, websearch::PROVIDER_SETTING).await.ok().flatten().as_deref());
    (on && provider.has_key()).then_some(chat::Search { provider })
}

/// Bill an answer to the workspace: the model's tokens, then its searches as
/// the tokens whose charge is their price (`pipeline::agent_call` does the
/// same for a run). A failure is logged, not shown: they have their answer.
async fn bill(state: &App, workspace: i64, a: &chat::Answer, search: Option<chat::Search>) {
    if let Err(e) = store::charge_account_usage(&state.db, workspace, a.usage, a.cost_micros).await {
        tracing::error!(account = workspace, "chat answer not billed: {e:#}");
    }
    let Some(search) = search.filter(|_| a.searches > 0) else { return };
    let per_1000 = websearch::parse_price(store::get_setting(&state.db, websearch::CHARGE_SETTING).await.ok().flatten().as_deref())
        .or_else(|| websearch::parse_price(crate::config::get("HUNTWELL_WEB_SEARCH_CHARGE_USD_PER_1000").as_deref()))
        .unwrap_or(websearch::DEFAULT_CHARGE_USD_PER_1000);
    let rate = store::sell_rate(&state.db, workspace).await.unwrap_or(0.0);
    let tokens = search_tokens(a.searches, per_1000, rate);
    let cost = a.searches * search.provider.fee_micros();
    if let Err(e) = store::charge_account_usage(&state.db, workspace, TokenUsage { input: tokens, ..Default::default() }, cost).await {
        tracing::error!(account = workspace, "chat searches not billed: {e:#}");
    }
}

/// `searches` at `per_1000` USD as billable tokens at a workspace's rate.
pub(super) fn search_tokens(searches: i64, per_1000: f64, usd_per_mtoken: f64) -> i64 {
    if searches <= 0 || !(usd_per_mtoken > 0.0) {
        return 0;
    }
    // µUSD over USD per million tokens is tokens.
    (searches as f64 * per_1000 * 1000.0 / usd_per_mtoken).ceil() as i64
}

/// What a model failure is told as (never 502/504: see `outreach::model_failed`).
fn model_failed(e: anyhow::Error) -> ApiError {
    use crate::llm::LlmError;
    tracing::warn!("chat answer failed: {e:#}");
    if let Some(u) = e.downcast_ref::<chat::Unusable>() {
        return ApiError(StatusCode::UNPROCESSABLE_ENTITY, format!("{u} — try asking it another way"));
    }
    match e.downcast_ref::<LlmError>() {
        Some(LlmError::RateLimited { .. }) => ApiError(StatusCode::TOO_MANY_REQUESTS, "the model is busy right now — try again in a minute".into()),
        Some(LlmError::Unauthorized | LlmError::BadRequest(_)) => {
            ApiError(StatusCode::SERVICE_UNAVAILABLE, "chat isn't working on this server right now — its model setup needs attention".into())
        }
        Some(LlmError::ContextTooLong) => ApiError(StatusCode::UNPROCESSABLE_ENTITY, "this chat has grown too long — start a new one".into()),
        _ => ApiError(StatusCode::SERVICE_UNAVAILABLE, "that couldn't be answered just now — try again in a moment".into()),
    }
}

/// Answer `question` after `earlier`, bill it, and store both turns in
/// `chat_id` (a new chat when `None`). Returns the chat's id and the two rows.
async fn answer_into(state: &App, acc: &store::Account, chat_id: Option<i64>, earlier: &[ChatMessageRow], question: &str) -> Result<(i64, Vec<ChatMessageRow>), ApiError> {
    let model_id = paid_call_checks(state, acc).await?;
    let search = search_for(state).await;
    let mut turns: Vec<Turn> = earlier.iter().map(|m| Turn { from_person: m.role == "user", text: &m.body }).collect();
    turns.push(Turn { from_person: true, text: question });
    let a = chat::answer(&model_id, &turns, search).await.map_err(model_failed)?;
    let workspace = acc.tenant();
    bill(state, workspace, &a, search).await;
    let chat_id = match chat_id {
        Some(id) => id,
        None => store::create_chat(&state.db, workspace, acc.account_id, &chat::title_of(question)).await?.chat_id,
    };
    let asked = store::add_chat_message(&state.db, workspace, acc.account_id, chat_id, "user", question, &ChatSpend::default()).await?;
    let spend = ChatSpend { model: &model_id, usage: a.usage, web_searches: a.searches };
    let answered = store::add_chat_message(&state.db, workspace, acc.account_id, chat_id, "assistant", &a.text, &spend).await?;
    match (asked, answered) {
        (Some(q), Some(r)) => Ok((chat_id, vec![q, r])),
        // Deleted in another tab while the answer was being written.
        _ => Err(not_found("chat not found")),
    }
}

async fn start(State(state): State<App>, AuthUser(acc): AuthUser, Json(b): Json<AskBody>) -> Result<Json<Value>, ApiError> {
    let question = question_of(&b)?;
    let (chat_id, rows) = answer_into(&state, &acc, None, &[], &question).await?;
    let c = store::get_chat(&state.db, acc.tenant(), acc.account_id, chat_id).await?.ok_or_else(|| not_found("chat not found"))?;
    Ok(Json(json!({ "chat": c, "messages": rows.iter().map(message_json).collect::<Vec<_>>() })))
}

async fn ask(State(state): State<App>, AuthUser(acc): AuthUser, Path(id): Path<i64>, Json(b): Json<AskBody>) -> Result<Json<Value>, ApiError> {
    let question = question_of(&b)?;
    store::get_chat(&state.db, acc.tenant(), acc.account_id, id).await?.ok_or_else(|| not_found("chat not found"))?;
    let earlier = store::chat_messages(&state.db, acc.tenant(), acc.account_id, id).await?;
    if earlier.len() as i64 >= chat::MAX_MESSAGES {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "this chat has grown too long — start a new one".into()));
    }
    let (_, rows) = answer_into(&state, &acc, Some(id), &earlier, &question).await?;
    Ok(Json(json!({ "messages": rows.iter().map(message_json).collect::<Vec<_>>() })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_is_charged_as_the_tokens_its_price_buys() {
        // $5 per 1,000 is half a cent: 5,000 tokens at $1 a million.
        assert_eq!(search_tokens(1, 5.0, 1.0), 5_000);
        assert_eq!(search_tokens(3, 5.0, 2.0), 7_500);
        assert_eq!(search_tokens(0, 5.0, 1.0), 0);
        assert_eq!(search_tokens(2, 5.0, 0.0), 0);
    }
}
