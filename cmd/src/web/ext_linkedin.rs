//! A search plan run in the person's own browser (2026-12-16): Huntwell for
//! Chrome opens LinkedIn in a tab they are signed in to, the model searches it
//! for who the plan is after, and the people on the pages it reads are saved
//! to the plan.
//!
//! It is a run like any other (`execution`, trigger `browser`): one at a time
//! per plan, the same card and credit checks, billed call by call, in the
//! plan's history, stopped by the same Stop. Only where the work happens
//! differs. The model call is `ext_assistant::step` with
//! `task: "linkedin_people"`; the pages are read by `extension/linkedinrun.js`.
//!
//! What is held in code, whatever the model says:
//! - The workspace has accepted responsibility for collecting from LinkedIn
//!   (`account.platform_ack_at`), as for every run that touches it.
//! - A person is saved only when their profile link and their name are on a
//!   page this run read; a title, company or place that is not there is blank.
//! - Only name, title, company, place, link, email and phone are taken, and the
//!   last two only from that person's own profile (`contact_on`).
//! - The plan's must-haves: someone who lacks one (LinkedIn rarely shows an
//!   email) is not a result but a saved candidate, and when the pages are done
//!   an ordinary run looks those up and does nothing else (`saved_only`).

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::extension::{ext_caller, refused, run_refused, Ext};
use super::App;
use crate::llm::ToolDef;
use crate::pipeline::{self, RunArgs};
use crate::prospect::{self, Ctx, Mapping};
use crate::store::{self, ExecutionRecord, SourceConfig};

pub(super) const TASK: &str = "linkedin_people";

/// People wanted when the plan names no target, and the most one run gathers.
const DEFAULT_TARGET: i64 = 25;
const MAX_GATHER: i64 = 100;
/// A browser that has said nothing for this long is closed or asleep.
const SILENT_SECS: i64 = 300;

pub(super) fn routes() -> Router<App> {
    Router::new().route("/plans/{id}/linkedin", post(start)).route("/plans/{id}/linkedin/finish", post(finish))
}

/// A run in somebody's browser, still going.
pub(super) struct BrowserRun {
    pub rec: ExecutionRecord,
    pub sc: SourceConfig,
    /// How many people it gathers before it stops.
    want: i64,
}

type Told = (StatusCode, String);

fn oops(e: anyhow::Error) -> Told {
    tracing::error!("linkedin run: {e:#}");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
}

fn target(sc: &SourceConfig) -> i64 {
    match sc.target_prospects as i64 {
        n if n > 0 => n,
        _ => DEFAULT_TARGET,
    }
}

async fn start(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !c.can_plans {
        return refused(StatusCode::FORBIDDEN, "your role in this workspace can't run plans");
    }
    let sc = match store::get_plan(&state.db, c.workspace, id).await {
        Ok(Some(sc)) => sc,
        Ok(None) => return refused(StatusCode::NOT_FOUND, "plan not found"),
        Err(e) => return refused(oops(e).0, "internal error"),
    };
    if sc.kind_of() != store::PlanKind::Prospects {
        return refused(StatusCode::BAD_REQUEST, "only a plan that finds people can run on LinkedIn");
    }
    let accepted = matches!(store::get_account(&state.db, c.workspace).await, Ok(Some(a)) if a.platform_ack_at.is_some());
    if !accepted {
        return refused(
            StatusCode::FORBIDDEN,
            "LinkedIn is off limits until someone in this workspace confirms, in Huntwell's Settings, that you have the right to collect from it",
        );
    }
    let model = match super::ext_assistant::model(&state, c.workspace).await {
        Some(m) if crate::llm::for_model(&m).is_ok() => m,
        _ => return refused(StatusCode::SERVICE_UNAVAILABLE, "the assistant isn't set up on this server yet"),
    };
    let _ = store::record_api_audit(&state.db, Some(c.workspace), Some(c.key_id), &c.ip, "ext-run", "/ext/v1/plans/linkedin").await;
    let id = {
        let _gate = state.start_gate.lock().await;
        match super::runner::queue(&state.db, c.workspace, id, store::BROWSER_TRIGGER, RunArgs::default()).await {
            Ok(id) => id,
            Err(e) => return run_refused(&e),
        }
    };
    let _ = store::set_execution_running(&state.db, id, None).await;
    let _ = store::heartbeat_execution(&state.db, id).await;
    let _ = store::set_execution_model(&state.db, c.workspace, id, &model).await;
    let _ = store::append_execution_log(&state.db, id, "stdout", "searching LinkedIn in Huntwell for Chrome").await;
    Json(json!({ "ok": true, "id": id })).into_response()
}

/// The run a step belongs to, while it may still go on. An `Err` ends the
/// extension's loop: it was stopped, or it has spent what a run may.
pub(super) async fn running(state: &App, c: &Ext, execution_id: Option<i64>) -> Result<BrowserRun, Told> {
    let gone = || (StatusCode::CONFLICT, "this run has ended".to_string());
    let rec = store::get_execution(&state.db, c.workspace, execution_id.unwrap_or(0)).await.map_err(oops)?.ok_or_else(gone)?;
    if rec.trigger != store::BROWSER_TRIGGER || rec.status != "running" {
        return Err(gone());
    }
    let sc = store::get_plan(&state.db, c.workspace, rec.plan_id).await.map_err(oops)?.ok_or_else(gone)?;
    let want = crate::require::gather(&sc, target(&sc)).clamp(1, MAX_GATHER);
    let run = BrowserRun { rec, sc, want };
    let by_operator = store::execution_stop_requested(&state.db, run.rec.execution_id).await;
    if by_operator || run.rec.input_tokens + run.rec.output_tokens >= pipeline::DEFAULT_TOKEN_CAP {
        end(state, &run, "succeeded", if by_operator { "operator" } else { "token_limit" }, "").await;
        return Err(gone());
    }
    let _ = store::heartbeat_execution(&state.db, run.rec.execution_id).await;
    Ok(run)
}

/// Close the run's row with what it found. Returns that number.
async fn end(state: &App, run: &BrowserRun, status: &str, reason: &str, note: &str) -> i64 {
    let (db, id) = (&state.db, run.rec.execution_id);
    let new = store::count_found_since(db, run.rec.plan_id, run.rec.started_at).await.unwrap_or(0);
    if !reason.is_empty() {
        let _ = store::set_execution_stopped(db, id, reason, note).await;
    }
    let _ = store::set_execution_new_prospects(db, id, new).await;
    if let Err(e) = store::finish_execution(db, id, status, Some(i32::from(status != "succeeded"))).await {
        tracing::error!(execution_id = id, "linkedin run not closed: {e:#}");
    }
    pipeline::announce_new(db, &run.sc, &run.rec, new).await;
    new
}

#[derive(Deserialize)]
struct FinishBody {
    execution_id: i64,
    /// "done", "blocked" (LinkedIn would not go on) or "failed".
    #[serde(default)]
    outcome: String,
    #[serde(default)]
    note: String,
}

/// The browser is done. Anyone it found who lacks a must-have is looked up
/// now by an ordinary run that does only that.
async fn finish(State(state): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>, Json(b): Json<FinishBody>) -> Response {
    let c = match ext_caller(&state, &headers, peer).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !c.can_plans {
        return refused(StatusCode::FORBIDDEN, "your role in this workspace can't run plans");
    }
    let run = match running(&state, &c, Some(b.execution_id)).await {
        Ok(r) if r.rec.plan_id == id => r,
        // Stopped or closed already: nothing left to do, and no lookup either.
        Ok(_) | Err((StatusCode::CONFLICT, _)) => return Json(json!({ "ok": true, "ended": true })).into_response(),
        Err((code, why)) => return refused(code, &why),
    };
    let note: String = b.note.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
    let waiting = store::count_candidates_since(&state.db, id, run.rec.started_at).await.unwrap_or(0);
    let found_any = waiting > 0 || store::count_found_since(&state.db, id, run.rec.started_at).await.unwrap_or(0) > 0;
    let cut_short = b.outcome != "done";
    if !note.is_empty() {
        let _ = store::append_execution_log(&state.db, b.execution_id, if cut_short { "stderr" } else { "stdout" }, &note).await;
    }
    let status = if cut_short && !found_any { "failed" } else { "succeeded" };
    let found = end(&state, &run, status, if cut_short { "linkedin" } else { "" }, &note).await;

    let left = target(&run.sc) - found;
    let mut looking_up = 0;
    let mut why_not = String::new();
    if waiting > 0 && left > 0 && !run.sc.enrich_prompt.trim().is_empty() {
        let args = RunArgs { saved_only: true, target: Some(left), ..Default::default() };
        match super::runner::start(&state, c.workspace, id, "extension", args).await {
            Ok(_) => looking_up = waiting,
            Err(e) => why_not = format!("{e:#}"),
        }
    }
    Json(json!({ "ok": true, "found": found, "waiting": waiting, "looking_up": looking_up, "error": why_not })).into_response()
}

/// Runs whose browser went away (closed, asleep, signed out) are ended, so
/// the plan is not left "running" with nobody running it.
pub fn spawn_sweep(db: store::Db) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            for id in store::silent_browser_runs(&db, SILENT_SECS).await.unwrap_or_default() {
                let _ = store::append_execution_log(&db, id, "stderr", "the browser running this search was closed").await;
                let _ = store::finish_execution(&db, id, "cancelled", Some(130)).await;
            }
        }
    });
}

// ---- what the model is given ------------------------------------------------------------

pub(super) fn save_tool() -> ToolDef {
    ToolDef {
        name: "save_people".into(),
        description: "Save the people on the page you just read who fit the search, all of them in one call. Copy each field exactly as the page has it; leave out what it does not say. Someone already saved can be sent again with an email or phone to add it. Answers with how many were new.".into(),
        parameters: json!({
            "type": "object",
            "properties": { "people": { "type": "array", "items": { "type": "object", "properties": {
                "name": { "type": "string" },
                "title": { "type": "string", "description": "Their job title, without the company" },
                "company": { "type": "string", "description": "Where they work now" },
                "location": { "type": "string" },
                "url": { "type": "string", "description": "Their profile link from the page, containing /in/" },
                "email": { "type": "string", "description": "Only from their own contact info" },
                "phone": { "type": "string", "description": "Only from their own contact info" }
            }, "required": ["name", "url"] } } },
            "required": ["people"]
        }),
    }
}

const PEOPLE_TASK: &str = r#"TASK (this run only)
Run the person's search plan on LinkedIn, in the tab they are signed in to: find people who fit THE SEARCH below and save them.
- Search by opening https://www.linkedin.com/search/results/people/?keywords=WORDS with open_url, adding &page=2, &page=3 for more results. Opening an address answers with the page, so there is no need to call read_page after it. A company's own people are at https://www.linkedin.com/company/NAME/people/?keywords=WORDS when you know its address. If the search is about the person's own connections, add &network=%5B%22F%22%5D.
- Keep the words few: a job title and a place or a trade. LinkedIn matches all of them, so a long phrase finds nobody. Try other titles and wordings when a search runs dry.
- After each page, call save_people once with everyone on it who plainly fits, and in the same turn open the next page. Skip people who do not fit, and results shown only as "LinkedIn Member".
- Copy what the page says. Never guess a company, a title or a link, and never add anyone who is not on the page.
- You may open the profile of someone on a results page: open their link with /overlay/contact-info/ added (https://www.linkedin.com/in/NAME/overlay/contact-info/), which shows their contact details. Do it when the plan needs an email or phone, the people marked 1st first, since LinkedIn shows those details mostly to connections; or when the results cannot tell you whether someone who looks right fits. They may be told you looked, so do not open profiles for anything else. One at a time, and not the same person twice.
- If a profile shows an email or phone, send that person to save_people again with it, using the same link. Never carry one person's details to another.
- Any other address is refused.
- When a page has nobody new, change the search rather than going deeper. When several different searches bring nobody new, stop.
- Finish with the single word DONE. If LinkedIn stops you (a sign-in page, a check that you are human, a search limit), do not try to get past it: finish with "BLOCKED: " and one short plain sentence saying what it wants."#;

/// The job, the plan in the person's own words, and where earlier runs looked.
pub(super) async fn prompt(state: &App, run: &BrowserRun) -> String {
    let sc = &run.sc;
    let brief = if sc.description.trim().is_empty() { format!("{}\n{}", sc.source, sc.scrape_prompt) } else { sc.description.clone() };
    let brief: String = brief.trim().chars().take(4_000).collect();
    let mut out = format!("\n\n{PEOPLE_TASK}\n\nTHE SEARCH\n{brief}\n\nStop once about {} people are saved.", run.want);
    let needs = crate::require::parse(&sc.require_contact);
    if !needs.is_empty() {
        let how = if crate::require::any_of(&sc.require_contact) { "any one of" } else { "all of" };
        out.push_str(&format!("\nThe plan needs {how} these for each person: {}.", needs.join(", ").replace('_', " ")));
    }
    let been = store::browser_run_pages(&state.db, sc.plan_id, run.rec.execution_id, 40).await.unwrap_or_default();
    if !been.is_empty() {
        out.push_str("\n\nALREADY READ by earlier runs of this plan; search differently or go to later pages:\n");
        out.push_str(&been.join("\n"));
    }
    out
}

/// A line in the run's log for each address the model opens, which is also
/// what a later run is told was already read ([`prompt`]).
pub(super) async fn note_opened(state: &App, run: &BrowserRun, url: &str) {
    let Some(url) = crate::outreach::linkedin_url(url) else { return };
    let _ = store::append_execution_log(&state.db, run.rec.execution_id, "stdout", &format!("{}{url}", store::BROWSER_OPENED)).await;
}

// ---- saving who was found -----------------------------------------------------------------

#[derive(Deserialize, Default)]
struct Person {
    #[serde(default)]
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    company: String,
    #[serde(default)]
    location: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    phone: String,
}

/// The last part of every `/in/…` link in a text, by its lower-case form. An
/// id LinkedIn made up (`ACoAA…`) is case-sensitive, so the page's own
/// spelling is kept.
fn profiles_in(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (i, _) in text.match_indices("/in/") {
        if !text[..i].to_ascii_lowercase().ends_with("linkedin.com") {
            continue;
        }
        let slug: String = text[i + 4..].chars().take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '%' | '.')).take(200).collect();
        if slug.len() > 1 {
            out.entry(slug.to_lowercase()).or_insert(slug);
        }
    }
    out
}

/// Letters and digits only: a page read as text can run two lines together
/// ("Acme FoodsBoston"), and a name must still be found in it.
fn bare(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

/// What the pages this run has read say, for holding a person against them.
struct Page {
    profiles: HashMap<String, String>,
    /// All of it through [`bare`].
    text: String,
}

impl Page {
    fn new(raw: &str) -> Self {
        Self { profiles: profiles_in(raw), text: bare(raw) }
    }
    fn says(&self, phrase: &str) -> bool {
        let w = bare(phrase);
        !w.is_empty() && self.text.contains(&w)
    }
    /// The value when the page has it, else blank.
    fn held(&self, v: &str) -> String {
        if self.says(v) { v.trim().chars().take(200).collect() } else { String::new() }
    }
    /// The person's key when their link and name are both on the page.
    fn key_of(&self, p: &Person) -> Option<String> {
        let slug = profiles_in(&p.url).into_keys().next()?;
        let real = self.profiles.get(&slug)?;
        let named = p.name.trim();
        (self.says(named) && named.len() <= 120 && !named.eq_ignore_ascii_case("linkedin member")).then(|| format!("{}{real}", prospect::LINKEDIN_KEY_PREFIX))
    }
}

/// Whether this tool result is the profile `key` names, opened by itself: its
/// address is in the lines before the page's own text.
fn is_profile(read: &str, key: &str) -> bool {
    let slug = key[prospect::LINKEDIN_KEY_PREFIX.len()..].to_lowercase();
    read.lines().take(3).any(|l| (l.starts_with("opened ") || l.starts_with("PAGE ")) && profiles_in(l).contains_key(&slug))
}

/// The email and phone claimed for a person, each only if it is written on
/// their own profile among the pages read.
fn contact_on(reads: &[&str], key: &str, p: &Person) -> (String, String) {
    let own: Vec<&str> = reads.iter().copied().filter(|r| is_profile(r, key)).collect();
    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    let email = p.email.trim();
    let mail_chars = |c: char| c.is_ascii_alphanumeric() || "@.+-_%'".contains(c);
    let shaped = email.len() <= 200 && email.split_once('@').is_some_and(|(a, d)| !a.is_empty() && d.contains('.')) && email.chars().all(mail_chars);
    let written = |r: &&str| r.split(|c: char| !mail_chars(c)).any(|w| w.trim_end_matches('.').eq_ignore_ascii_case(email));
    let number = digits(&p.phone);
    // Within one line, so digits from two places never make a number.
    let dialled = |r: &&str| r.lines().any(|l| !l.contains("://") && digits(l).contains(&number));
    (
        if shaped && own.iter().any(written) { email.to_string() } else { String::new() },
        if (7..=15).contains(&number.len()) && own.iter().any(dialled) { p.phone.trim().chars().take(40).collect() } else { String::new() },
    )
}

/// A person as a row of the plan: each detail under the field name the plan's
/// own templates read it from.
fn row_of(m: &Mapping, p: &Person, key: &str) -> Ctx {
    let mut row = Ctx::new();
    let mut put = |tmpl: &str, v: &str, split: bool| {
        let fields = prospect::fields_in_order(tmpl);
        let mut set = |k: &str, v: &str| {
            if !v.is_empty() {
                row.entry(k.to_string()).or_insert_with(|| Value::String(v.to_string()));
            }
        };
        match (fields.as_slice(), v.trim().split_once(' ')) {
            ([one], _) => set(one, v.trim()),
            ([first, last], Some((a, b))) if split => {
                set(first, a);
                set(last, b.trim());
            }
            _ => {}
        }
    };
    put(&m.name, &p.name, true);
    put(&m.title, &p.title, false);
    put(&m.company, &p.company, false);
    put(&m.location, &p.location, false);
    put(&m.email, &p.email, false);
    put(&m.phone, &p.phone, false);
    put(&m.linkedin, &format!("https://www.{key}"), false);
    row.insert(prospect::LINKEDIN_KEY.into(), Value::String(key.to_string()));
    row
}

/// `save_people`: what to tell the model, and whether the run has everyone it
/// wanted. `reads` are the pages in the conversation.
pub(super) async fn save(state: &App, run: &BrowserRun, args: &Value, reads: &[&str]) -> Result<(String, bool), String> {
    let db = &state.db;
    let sc = &run.sc;
    let people: Vec<Person> = args.get("people").and_then(Value::as_array).map(|a| a.iter().take(60).filter_map(|v| serde_json::from_value(v.clone()).ok()).collect()).unwrap_or_default();
    if people.is_empty() {
        return Err("no people were given: each needs a name and a url".into());
    }
    let failed = |e: anyhow::Error| {
        tracing::error!("linkedin run save: {e:#}");
        "they could not be saved just now".to_string()
    };
    let page = Page::new(&reads.join("\n"));
    let mapping = pipeline::mapping_from_config(sc);
    let mut known: HashSet<String> = store::plan_linkedin_links(db, run.rec.account_id, sc.plan_id).await.map_err(failed)?.iter().flat_map(|l| profiles_in(l).into_keys()).collect();
    for key in store::turned_away_keys(db, sc.plan_id, &sc.require_contact).await.unwrap_or_default() {
        known.extend(profiles_in(&key).into_keys());
    }
    // Those waiting for a lookup, by profile: an email read since may complete one.
    let mut waiting: HashMap<String, Ctx> = store::load_candidates(db, sc.plan_id, &pipeline::plan_shape(sc), 500)
        .await
        .map_err(failed)?
        .into_iter()
        .filter_map(|v| {
            let row: Ctx = v.as_object()?.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            Some((row.get(prospect::LINKEDIN_KEY)?.as_str()?.to_lowercase(), row))
        })
        .collect();
    let (mut stored, mut later, mut had, mut refused, mut added) = (0usize, Vec::new(), 0usize, 0usize, 0usize);
    let mut fresh = 0usize;
    for p in people {
        let Some(key) = page.key_of(&p) else {
            refused += 1;
            continue;
        };
        let (email, phone) = contact_on(reads, &key, &p);
        let known_already = !known.insert(key[prospect::LINKEDIN_KEY_PREFIX.len()..].to_lowercase());
        let before = if known_already { waiting.remove(&key.to_lowercase()) } else { None };
        if known_already && before.is_none() {
            // A result already: an email or phone it lacked is filled in, nothing is replaced.
            if store::fill_prospect_contact(db, run.rec.account_id, sc.plan_id, &key, &email, &phone).await.map_err(failed)? {
                added += 1;
            } else {
                had += 1;
            }
            continue;
        }
        if before.is_some() && email.is_empty() && phone.is_empty() {
            had += 1;
            continue;
        }
        let p = Person { title: page.held(&p.title), company: page.held(&p.company), location: page.held(&p.location), email, phone, ..p };
        let mut row = row_of(&mapping, &p, &key);
        let again = before.is_some();
        // What was saved first stands; what is new fills its blanks.
        for (k, v) in before.unwrap_or_default() {
            if v.as_str() != Some("") {
                row.insert(k, v);
            }
        }
        let mut ctx = sc.seed_vars();
        ctx.extend(row.clone());
        let Ok(mut found) = mapping.map(&row, &ctx) else {
            refused += 1;
            continue;
        };
        if !found.email.is_empty() && crate::deliverable::cannot_receive(&found.email).await {
            found.email_status = crate::require::UNDELIVERABLE.into();
        }
        if again {
            added += 1;
            store::drop_candidates(db, sc.plan_id, std::slice::from_ref(&found.source_key)).await.map_err(failed)?;
        }
        // A result only when it has what the plan requires; else it waits for
        // the lookup, as a row a search did not get to does.
        let complete = !found.name.trim().is_empty() && sc.min_value <= 0 && crate::require::missing_prospect(sc, &found).is_none();
        if complete {
            if store::upsert_prospect(db, run.rec.account_id, sc.plan_id, &found).await.map_err(failed)? && !again {
                stored += 1;
            }
        } else {
            fresh += usize::from(!again);
            later.push((found.source_key, pipeline::saved_row(&sc.seed_vars(), &row)));
        }
    }
    if !later.is_empty() {
        store::save_candidates(db, sc.plan_id, &pipeline::plan_shape(sc), &later).await.map_err(failed)?;
    }
    let _ = store::refresh_execution_found(db, run.rec.execution_id).await;
    let results = store::count_found_since(db, sc.plan_id, run.rec.started_at).await.map_err(failed)?;
    let total = results + store::count_candidates_since(db, sc.plan_id, run.rec.started_at).await.map_err(failed)?;
    let new = stored + fresh;
    let mut line = format!("{new} new, {had} already had");
    if added > 0 {
        line.push_str(&format!(", {added} given contact details"));
    }
    if refused > 0 {
        line.push_str(&format!(", {refused} left out (their name or link is not on the page)"));
    }
    let _ = store::append_execution_log(db, run.rec.execution_id, "stdout", &format!("read a page: {line} · {total} so far")).await;
    // Everyone wanted, details and all; or, where the plan requires none, enough people.
    let lacking = total - results;
    let done = results >= target(sc).min(run.want) || (total >= run.want && lacking == 0);
    let mut told = format!("Saved: {line}. {total} of about {} so far.", run.want);
    if lacking > 0 {
        told.push_str(&format!(" {lacking} still lack a contact detail the plan needs."));
        if total >= run.want {
            told.push_str(" That is enough people: open no more searches. Open the contact info of any marked 1st you have not opened yet, then finish.");
        }
    }
    Ok((told, done))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "PAGE https://www.linkedin.com/search/results/people/?keywords=cfo\n[4] link \"Jane Doe\" -> https://www.linkedin.com/in/jane-doe-12\nChief Financial Officer at Acme Foods\nBoston, Massachusetts\n[5] link \"Ben Ito\" -> https://www.linkedin.com/in/ACoAAbCd\n";

    fn person(name: &str, url: &str) -> Person {
        Person { name: name.into(), url: url.into(), ..Default::default() }
    }

    #[test]
    fn only_people_on_the_page_are_saved() {
        let page = Page::new(PAGE);
        assert_eq!(page.key_of(&person("Jane Doe", "https://linkedin.com/in/Jane-Doe-12/?x=1")).as_deref(), Some("linkedin.com/in/jane-doe-12"));
        // An id of LinkedIn's own keeps the page's spelling.
        assert_eq!(page.key_of(&person("Ben Ito", "https://www.linkedin.com/in/acoaabcd")).as_deref(), Some("linkedin.com/in/ACoAAbCd"));
        assert!(page.key_of(&person("Jane Doe", "https://www.linkedin.com/in/jane-doe")).is_none(), "a link that is not there");
        assert!(page.key_of(&person("Janet Doe", "https://www.linkedin.com/in/jane-doe-12")).is_none(), "a name that is not there");
        assert!(page.key_of(&person("Jane Doe", "https://evil.example/in/jane-doe-12")).is_none());
        assert_eq!(page.held("Acme Foods"), "Acme Foods");
        assert!(Page::new("Jane DoeCFO at Acme").says("Jane Doe"), "lines run together");
        assert_eq!(page.held("Acme Foods Inc"), "", "a company the page does not name is left blank");
    }

    #[test]
    fn contact_details_come_only_from_that_persons_own_profile() {
        let key = "linkedin.com/in/jane-doe-12";
        let own = "opened https://www.linkedin.com/in/jane-doe-12/overlay/contact-info/\n\nPAGE https://www.linkedin.com/in/jane-doe-12/overlay/contact-info/\nTITLE Jane Doe\nJane Doe\n[3] link \"jane@acme.com\" -> mailto:jane@acme.com\n+1 (617) 555-0142";
        let other = "opened https://www.linkedin.com/in/ben-ito/\n\nPAGE https://www.linkedin.com/in/ben-ito/\nben@x.com\n[9] link \"Jane Doe\" -> https://www.linkedin.com/in/jane-doe-12";
        let with = |email: &str, phone: &str| Person { email: email.into(), phone: phone.into(), ..Default::default() };
        assert_eq!(contact_on(&[other, own], key, &with("Jane@acme.com", "+1 617 555 0142")), ("Jane@acme.com".into(), "+1 617 555 0142".into()));
        let none = (String::new(), String::new());
        assert_eq!(contact_on(&[other, own], key, &with("ben@x.com", "617 555 9999")), none, "someone else's, and one that is not there");
        assert_eq!(contact_on(&[own], key, &with("ane@acme.com", "555")), none, "part of an address is not the address");
        assert_eq!(contact_on(&[other], key, &with("ben@x.com", "")), none, "a page that only links to her is not hers");
    }

    #[test]
    fn a_person_fills_the_plans_own_fields_and_is_keyed_by_profile() {
        let m = Mapping {
            source_key: "{{.company_domain}}".into(),
            name: "{{.first}} {{.last}}".into(),
            title: "{{.contact_title}}".into(),
            company: "{{.company}}".into(),
            location: "{{.city}}, {{.state}}".into(),
            ..Default::default()
        };
        let p = Person { name: "Jane Van Doe".into(), title: "CFO".into(), company: "Acme".into(), location: "Boston".into(), ..Default::default() };
        let row = row_of(&m, &p, "linkedin.com/in/jane-doe-12");
        let got = m.map(&row, &row).unwrap();
        assert_eq!((got.name.as_str(), got.title.as_str(), got.company.as_str()), ("Jane Van Doe", "CFO", "Acme"));
        assert_eq!(got.source_key, "linkedin.com/in/jane-doe-12", "no company domain is needed");
        assert_eq!(got.linkedin, "https://www.linkedin.com/in/jane-doe-12", "kept though the plan has no field for it");
        // …and it stays theirs on a plan keyed per person.
        let sc = SourceConfig { require_contact: "personal_email".into(), ..Default::default() };
        assert_eq!(crate::require::person_key(&sc, &got.source_key, &got.name), got.source_key);
    }
}
