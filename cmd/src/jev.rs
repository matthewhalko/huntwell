//! A cheap second opinion before a paid lookup: TypeSafe's Jev.
//!
//! Jev is a decision model, not a text model: given some text and a yes/no
//! question it returns a probability and nothing else. It cannot browse, call
//! tools or write a word, so it replaces no stage. What it can do is read the
//! pages `thrift::contact` already fetched for free and say whether a lookup
//! is likely to find what the plan requires, at about a fortieth of a cent a
//! page where the lookup it may spare costs tens of thousands of tokens
//! (run 132: seven of twelve lookups kept nothing, about 65k tokens each).
//!
//! An experiment, switched on per workspace: the `jev` module (admin → Users →
//! Modules, [`crate::store::MODULE_JEV`]), read once by each run as it starts,
//! so the same plan can be run with and without it and the two compared in the
//! Debugger. `HUNTWELL_JEV=on|off` overrides it for one process. It needs
//! `TYPESAFE_API_KEY`; without one nothing changes.
//!
//! The rule is the one every cost-saving piece follows: **when in doubt, do
//! what the run did before.** A lookup is skipped only on a confident "no"
//! ([`skip_below`]); no key, an error, a timeout, an answer that does not
//! parse or anything in between all leave the lookup to run as it always did.
//! Page text goes to TypeSafe, which is a third party like a model provider.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

pub const KEY: &str = "TYPESAFE_API_KEY";

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether the run's workspace has the module, as read when the run began.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::SeqCst);
}

pub fn configured() -> bool {
    crate::config::get(KEY).is_some_and(|k| !k.trim().is_empty())
}

/// Whether this process asks Jev: the workspace has the module (or
/// `HUNTWELL_JEV` says so for this one process) and there is a key.
pub fn on() -> bool {
    let switched = match crate::config::get("HUNTWELL_JEV").as_deref().map(str::trim) {
        Some("on") | Some("1") | Some("true") => true,
        Some("off") | Some("0") | Some("false") => false,
        _ => ENABLED.load(Ordering::SeqCst),
    };
    switched && configured()
}

/// The model asked. `jev-latest` rather than a pinned version: a retired id
/// would only fail open here, but it would also quietly end the experiment.
fn model() -> String {
    crate::config::get("HUNTWELL_JEV_MODEL").map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).unwrap_or_else(|| "jev-latest".into())
}

/// Below this probability of "yes" a lookup is skipped. TypeSafe's own
/// starting point for a "no" is 0.3; lower here, because a skipped lookup is
/// a result that might have been found. `HUNTWELL_JEV_SKIP_BELOW` (0 to 0.5;
/// 0 never skips, which still logs every answer).
pub fn skip_below() -> f64 {
    crate::config::get("HUNTWELL_JEV_SKIP_BELOW")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && (0.0..=0.5).contains(v))
        .unwrap_or(0.2)
}

/// What `tokens` of input cost us, in µUSD: `HUNTWELL_JEV_USD_PER_MTOKEN`
/// (default 0.042, TypeSafe's list price as read when this was written;
/// output is free). Rounded up, so a call is never booked as nothing.
pub fn cost_micros(tokens: i64) -> i64 {
    let per_m = crate::config::get("HUNTWELL_JEV_USD_PER_MTOKEN")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.042);
    // Less a hair before rounding up: 6,000 × 0.042 is 252.00000000000003 in floating point.
    (tokens.max(0) as f64 * per_m - 1e-9).ceil().max(0.0) as i64
}

/// The setting holding what a workspace is charged per million tokens Jev
/// reads (admin → Models → Jev layer).
pub const CHARGE_SETTING: &str = "jev_charge_usd_per_mtoken";

/// The operator's price, read from the settings as a run starts; `None` =
/// not set there.
static CHARGE: Mutex<Option<f64>> = Mutex::new(None);

/// A price as an operator typed it: 0 (Jev is free to the workspace) to 100.
pub fn parse_price(raw: Option<&str>) -> Option<f64> {
    raw.and_then(|s| s.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
}

pub fn set_charge(raw: Option<&str>) {
    *CHARGE.lock().unwrap_or_else(|e| e.into_inner()) = parse_price(raw);
}

/// What Jev costs us per million input tokens.
pub fn cost_usd_per_mtoken() -> f64 {
    cost_micros(1_000_000) as f64 / 1_000_000.0
}

/// What a workspace is charged per million tokens Jev reads: the operator's
/// price, else what it costs us, so by default it is passed through at cost.
pub fn charge_usd_per_mtoken() -> f64 {
    let set = *CHARGE.lock().unwrap_or_else(|e| e.into_inner());
    set.unwrap_or_else(cost_usd_per_mtoken)
}

/// What a workspace is charged for `tokens` read by Jev, in µUSD, rounded up
/// (so a charged call is never nothing); 0 when the price is 0.
pub fn charge_micros(tokens: i64) -> i64 {
    (tokens.max(0) as f64 * charge_usd_per_mtoken() - 1e-9).ceil().max(0.0) as i64
}

/// Tokens Jev has read since the last [`take_tokens`], for the run to book
/// (`pipeline::book_jev`): what they cost us, and what the workspace pays.
static TOKENS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

pub fn take_tokens() -> i64 {
    TOKENS.swap(0, Ordering::SeqCst)
}

/// A stand-in for local testing (`HUNTWELL_TYPESAFE_API_BASE`), honoured only
/// on a dev server.
fn base() -> String {
    crate::config::is_dev()
        .then(|| crate::config::get("HUNTWELL_TYPESAFE_API_BASE"))
        .flatten()
        .map(|b| b.trim().trim_end_matches('/').to_string())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "https://api.typesafe.ai".into())
}

fn client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    // Short: the lookup it stands in front of is waiting, and a slow answer
    // is treated as no answer.
    C.get_or_init(|| reqwest::Client::builder().timeout(Duration::from_secs(8)).build().unwrap_or_default())
}

/// The pieces of the layer, each of which `HUNTWELL_JEV_OFF=skip,pick,…`
/// switches off for a process (as `HUNTWELL_THRIFT_OFF` does thrift's):
/// `skip` (no lookup where the site publishes no email), `pick` (whose
/// address it is, in place of a lookup), `rank` (likeliest candidates looked
/// up first), `results` (unrelated search results left out), `page` (a page
/// with nothing for the task is not shown to the model).
pub const PIECES: [&str; 5] = ["skip", "pick", "rank", "results", "page"];

/// Whether a piece acts in this process: the layer is on and the piece is
/// not named in `HUNTWELL_JEV_OFF`.
pub fn piece(name: &str) -> bool {
    on() && !crate::config::get("HUNTWELL_JEV_OFF").is_some_and(|raw| raw.split([',', ' ']).map(str::trim).any(|p| p.eq_ignore_ascii_case(name) || p.eq_ignore_ascii_case("all")))
}

/// Below this probability of "useful" a search result or a page is left out.
/// Lower than [`skip_below`]: these are judged from a title and a snippet, or
/// a page outline, against a task said in a sentence. `HUNTWELL_JEV_DROP_BELOW`
/// (0 to 0.5; 0 leaves nothing out).
pub fn drop_below() -> f64 {
    crate::config::get("HUNTWELL_JEV_DROP_BELOW").and_then(|s| s.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && (0.0..=0.5).contains(v)).unwrap_or(0.1)
}

/// How sure Jev must be that an address is the person's own before it is
/// taken without a lookup: both its confidence and the address's probability.
pub const PICK_AT: f64 = 0.85;

/// What the model call about to be made is for, in a sentence: what a search
/// result or a page is judged against. Set by the pipeline around a search or
/// a lookup, like `direct::set_page_budget`, and empty otherwise, when nothing
/// is judged at all (a report, a draft, the files search).
static PURPOSE: Mutex<String> = Mutex::new(String::new());

pub fn set_purpose(purpose: &str) {
    *PURPOSE.lock().unwrap_or_else(|e| e.into_inner()) = purpose.trim().chars().take(600).collect();
}

pub fn purpose() -> String {
    PURPOSE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// A yes/no question: the probability of yes comes back.
pub fn noul_q(question: &str, yes: &str, no: &str) -> Value {
    json!({ "type": "noul", "instructions": question, "criteria": { "true": yes, "false": no } })
}

/// A pick among named options (option → what choosing it means).
pub fn choice_q(question: &str, options: &[(String, String)]) -> Value {
    let criteria: serde_json::Map<String, Value> = options.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
    json!({ "type": "choice", "instructions": question, "criteria": criteria })
}

/// Ask questions about `state` (text or JSON; someone else's text is fine:
/// every answer is a number or one of the options given, so nothing on a page
/// can come back as words). The answers, keyed as the questions were. The
/// tokens it read are counted for the run to book ([`take_tokens`]).
pub async fn ask(state: Value, questions: serde_json::Map<String, Value>) -> Result<Value> {
    let (answers, tokens) = ask_counted(state, questions).await?;
    TOKENS.fetch_add(tokens, Ordering::SeqCst);
    Ok(answers)
}

/// [`ask`], with the tokens it read handed back instead of counted for a
/// run: for the website, which serves everyone and has no run to book them to.
pub async fn ask_counted(state: Value, questions: serde_json::Map<String, Value>) -> Result<(Value, i64)> {
    let Some(key) = crate::config::get(KEY).filter(|k| !k.trim().is_empty()) else { bail!("{KEY} is not set") };
    let reply = client()
        .post(format!("{}/v1/systemone", base()))
        .bearer_auth(key.trim())
        .json(&json!({ "model": model(), "state": state, "questions": questions }))
        .send()
        .await
        .context("reach Jev")?;
    let status = reply.status();
    if !status.is_success() {
        // Never the body: it may quote the page back.
        bail!("Jev answered {}", status.as_u16());
    }
    let body: Value = reply.json().await.context("read Jev's answer")?;
    let tokens = body.pointer("/usage/input_tokens").and_then(Value::as_i64).unwrap_or(0).max(0);
    match body.get("answers") {
        Some(a) if a.is_object() => Ok((a.clone(), tokens)),
        _ => bail!("Jev's answer carried no answers"),
    }
}

/// The probability of yes for one question; anything that is not a number
/// from 0 to 1 is no answer at all.
pub fn yes(answers: &Value, name: &str) -> Option<f64> {
    answers.get(name)?.get("noul")?.as_f64().filter(|p| p.is_finite() && (0.0..=1.0).contains(p))
}

/// The option picked for one question, with the lesser of Jev's confidence
/// and that option's own probability.
pub fn picked(answers: &Value, name: &str) -> Option<(String, f64)> {
    let a = answers.get(name)?;
    let choice = a.get("choice")?.as_str()?.to_string();
    let confidence = a.get("confidence")?.as_f64().filter(|p| p.is_finite())?;
    let own = a.get("probabilities")?.get(&choice)?.as_f64().filter(|p| p.is_finite())?;
    Some((choice, confidence.min(own)))
}

/// One yes/no question, its probability of yes.
pub async fn noul(state: Value, question: &str, yes_means: &str, no_means: &str) -> Result<f64> {
    let mut q = serde_json::Map::new();
    q.insert("q".into(), noul_q(question, yes_means, no_means));
    yes(&ask(state, q).await?, "q").context("Jev's answer carried no probability")
}

/// Fewest results a search is ever cut to: a search whose every result reads
/// as unrelated is more likely a task said badly than twenty useless pages.
const RESULTS_KEPT_AT_LEAST: usize = 3;

/// A search's results with the ones unrelated to the task left out, and how
/// many those were. The order is the search engine's, except that results
/// Jev thinks likely come before the ones it is unsure of (the first eight
/// are the ones shown with a snippet). Unchanged when the piece is off, no
/// purpose is set, the list is short, or Jev does not answer for every result.
pub async fn sift(query: &str, hits: Vec<crate::websearch::Hit>) -> (Vec<crate::websearch::Hit>, usize) {
    let task = purpose();
    if !piece("results") || task.is_empty() || hits.len() <= RESULTS_KEPT_AT_LEAST {
        return (hits, 0);
    }
    let mut questions = serde_json::Map::new();
    for (i, h) in hits.iter().enumerate() {
        questions.insert(
            format!("r{i}"),
            noul_q(
                &format!("A search result. Title: {} | Address: {} | Snippet: {} | Could opening this result help with the task?", h.title, h.url, h.snippet),
                "The page could name the people or organisations the task is after, hold their details, or be a directory, listing, roster or site that leads to them.",
                "The page is plainly about something else: another subject, place or trade, a dictionary or news item, an advert, a job listing, a login.",
            ),
        );
    }
    let answers = match ask(json!({ "task": task, "search": crate::guard::safe_for_log(query, 200) }), questions).await {
        Ok(a) => a,
        Err(e) => {
            println!("  jev        search results: no answer ({e:#}) — all shown");
            return (hits, 0);
        }
    };
    let scores: Vec<f64> = match (0..hits.len()).map(|i| yes(&answers, &format!("r{i}"))).collect::<Option<Vec<f64>>>() {
        Some(s) => s,
        None => return (hits, 0),
    };
    let (kept, dropped) = sifted(hits, &scores, drop_below());
    let left_out = dropped.len();
    if left_out > 0 {
        println!("  jev        search results: {left_out} of {} left out as unrelated to the task", kept.len() + left_out);
        println!("{}", left_out_line(&dropped));
    }
    (kept, left_out)
}

/// The log's record of what a sift left out, so a run that came back short
/// can be checked for results that should have stayed: each as `[score,
/// title, link]`, one line, under what the log keeps of a line. Scraped text,
/// already sanitised in `websearch::hits_of`, and only ever shown as text.
fn left_out_line(dropped: &[(crate::websearch::Hit, f64)]) -> String {
    let mut shown: Vec<(String, String, String)> =
        dropped.iter().map(|(h, s)| (format!("{s:.2}"), crate::guard::safe_for_log(&h.title, 70), crate::guard::safe_for_log(&h.url, 110))).collect();
    loop {
        let line = format!("  jev        left out {}", serde_json::to_string(&shown).unwrap_or_else(|_| "[]".into()));
        if line.chars().count() <= 3900 || shown.pop().is_none() {
            return line;
        }
    }
}

/// [`sift`]'s decision, given a score for each result: the ones kept, and
/// the ones left out with their scores.
fn sifted(hits: Vec<crate::websearch::Hit>, scores: &[f64], below: f64) -> (Vec<crate::websearch::Hit>, Vec<(crate::websearch::Hit, f64)>) {
    let total = hits.len();
    let scored: Vec<(crate::websearch::Hit, f64)> = hits.into_iter().zip(scores.iter().copied()).collect();
    let mut floor = below;
    if scored.iter().filter(|(_, s)| *s >= floor).count() < RESULTS_KEPT_AT_LEAST.min(total) {
        // Too few would be left: keep the best few whatever their scores.
        let mut best: Vec<f64> = scored.iter().map(|(_, s)| *s).collect();
        best.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        floor = best[RESULTS_KEPT_AT_LEAST.min(total) - 1];
    }
    let (mut scored, dropped): (Vec<_>, Vec<_>) = scored.into_iter().partition(|(_, s)| *s >= floor);
    // Stable: the engine's order within the likely and within the rest.
    scored.sort_by_key(|(_, s)| *s < 0.5);
    (scored.into_iter().map(|(h, _)| h).collect(), dropped)
}

/// Whether a page just opened holds nothing for the task: `Some(probability
/// that it is useful)` only when that is under [`drop_below`], and the caller
/// then tells the model so in a line instead of showing it the page. `None`
/// (show the page) when the piece is off, no purpose is set, or on any doubt.
pub async fn page_adds_nothing(url: &str, title: &str, outline: &str) -> Option<f64> {
    let task = purpose();
    if !piece("page") || task.is_empty() || outline.trim().len() < 400 {
        // A near-empty outline is a page that did not load as expected: the
        // model should see that for itself.
        return None;
    }
    let state = json!({ "task": task, "page": { "address": crate::guard::safe_for_log(url, 300), "title": crate::guard::safe_for_log(title, 200), "outline": outline } });
    let p = noul(
        state,
        "Does this page hold anything useful for the task?",
        "It names people or organisations the task is after, gives their details (an email, a phone number, an address, a profile), or links to pages that would: a listing, a directory, a team or contact page, a site's own navigation to those.",
        "Nothing on it serves the task: another subject, an error or placeholder, a login or cookie wall, an article or advert with no such names, details or links.",
    )
    .await
    .ok()?;
    (p < drop_below()).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_probability_is_an_answer() {
        let ok = json!({ "q": { "type": "noul", "noul": 0.07 } });
        assert_eq!(yes(&ok, "q"), Some(0.07));
        assert_eq!(yes(&json!({ "q": { "type": "noul", "noul": 1.4 } }), "q"), None, "out of range");
        assert_eq!(yes(&json!({ "q": { "type": "noul", "noul": "yes" } }), "q"), None, "words");
        assert_eq!(yes(&ok, "other"), None);
        // A pick is as sure as the less sure of its two numbers.
        let pick = json!({ "whose": { "type": "choice", "choice": "jane@acme.com", "confidence": 0.97, "probabilities": { "jane@acme.com": 0.91, "none": 0.09 } } });
        assert_eq!(picked(&pick, "whose"), Some(("jane@acme.com".to_string(), 0.91)));
        assert_eq!(picked(&json!({ "whose": { "choice": "a@b.c", "confidence": 0.9, "probabilities": {} } }), "whose"), None);
    }

    #[test]
    fn unrelated_results_are_left_out_and_never_all_of_them() {
        let hit = |n: usize| crate::websearch::Hit { title: format!("T{n}"), url: format!("https://a.example/{n}"), snippet: String::new() };
        let titles = |hs: &[crate::websearch::Hit]| hs.iter().map(|h| h.title.clone()).collect::<Vec<_>>().join(",");
        // The unrelated one goes; the likely ones come before the unsure ones, each in the engine's order.
        let (kept, out) = sifted((0..5).map(hit).collect(), &[0.3, 0.9, 0.02, 0.6, 0.4], 0.1);
        assert_eq!((titles(&kept).as_str(), out.len()), ("T1,T3,T0,T4", 1));
        // What was left out is logged with its score, to be checked afterwards.
        assert_eq!(left_out_line(&out), r#"  jev        left out [["0.02","T2","https://a.example/2"]]"#);
        // Every result scored low: the best three are still shown.
        let (kept, out) = sifted((0..5).map(hit).collect(), &[0.01, 0.05, 0.02, 0.04, 0.03], 0.1);
        assert_eq!((titles(&kept).as_str(), out.len()), ("T1,T3,T4", 2));
        // A floor of 0 leaves nothing out.
        assert!(sifted((0..4).map(hit).collect(), &[0.0, 0.0, 0.0, 0.0], 0.0).1.is_empty());
    }

    /// With the layer off nothing is asked and nothing changes.
    #[tokio::test]
    async fn off_is_exactly_as_before() {
        let hits: Vec<crate::websearch::Hit> = (0..6).map(|n| crate::websearch::Hit { title: format!("T{n}"), url: format!("https://a.example/{n}"), snippet: "s".into() }).collect();
        assert_eq!(sift("words", hits.clone()).await, (hits, 0));
        assert_eq!(page_adds_nothing("https://a.example/", "T", &"x".repeat(2000)).await, None);
    }

    #[test]
    fn a_call_costs_a_fraction_of_a_cent() {
        // 6,000 tokens of pages at $0.042 per million: 252 µUSD.
        assert_eq!(cost_micros(6_000), 252);
        assert_eq!(cost_micros(1), 1, "never booked as nothing");
        assert_eq!(cost_micros(0), 0);
        assert!((skip_below() - 0.2).abs() < 1e-9);
        // Passed through at cost unless an operator set a price.
        assert_eq!(charge_micros(6_000), 252);
        assert_eq!(parse_price(Some(" 0.5 ")), Some(0.5));
        assert_eq!(parse_price(Some("0")), Some(0.0), "free to the workspace");
        assert!(parse_price(Some("-1")).is_none() && parse_price(Some("x")).is_none() && parse_price(None).is_none());
    }

    /// Against a stand-in: the request is the one TypeSafe documents, a
    /// refusal is an error (so the lookup runs), and the switch needs a key.
    #[tokio::test]
    #[ignore = "sets this process's environment"]
    async fn a_question_is_asked_the_documented_way() {
        use axum::http::{HeaderMap, StatusCode};
        let app = axum::Router::new().route(
            "/v1/systemone",
            axum::routing::post(|headers: HeaderMap, axum::Json(q): axum::Json<Value>| async move {
                if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer jev-key") {
                    return (StatusCode::UNAUTHORIZED, axum::Json(json!({ "detail": "secret detail" })));
                }
                let shaped = q["model"] == "jev-latest"
                    && q["questions"]["q"]["type"] == "noul"
                    && q["questions"]["q"]["instructions"].is_string()
                    && q["questions"]["q"]["criteria"]["true"].is_string()
                    && q["questions"]["q"]["criteria"]["false"].is_string();
                let yes = if q["state"]["pages"][0]["text"].as_str().unwrap_or_default().contains('@') { 0.93 } else { 0.04 };
                (if shaped { StatusCode::OK } else { StatusCode::UNPROCESSABLE_ENTITY }, axum::Json(json!({ "model": "jev-1.14.0", "answers": { "q": { "type": "noul", "noul": yes } }, "usage": { "input_tokens": 300, "output_tokens": 9 } })))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::env::set_var("HUNTWELL_DEV", "1");
        std::env::set_var("HUNTWELL_TYPESAFE_API_BASE", format!("http://{addr}"));
        std::env::remove_var(KEY);
        set_enabled(true);
        assert!(!on(), "the module alone is not enough: there must be a key");
        std::env::set_var(KEY, "jev-key");
        assert!(on());
        std::env::set_var("HUNTWELL_JEV", "off");
        assert!(!on(), "one process can be held off for a comparison");
        std::env::remove_var("HUNTWELL_JEV");

        let page = |text: &str| json!({ "pages": [{ "url": "https://acme.com/team", "text": text }] });
        assert_eq!(noul(page("Jane Doe, jane@acme.com"), "q?", "y", "n").await.unwrap(), 0.93);
        assert_eq!(noul(page("Use our contact form."), "q?", "y", "n").await.unwrap(), 0.04);
        // One piece can be held off while the rest act.
        assert!(piece("skip") && piece("page"));
        std::env::set_var("HUNTWELL_JEV_OFF", "page, results");
        assert!(piece("skip") && !piece("page") && !piece("results"));
        std::env::remove_var("HUNTWELL_JEV_OFF");
        std::env::set_var(KEY, "wrong");
        let refused = noul(page("x"), "q?", "y", "n").await.unwrap_err().to_string();
        assert!(refused.contains("401") && !refused.contains("secret detail"), "{refused}");
        set_enabled(false);
    }
}
