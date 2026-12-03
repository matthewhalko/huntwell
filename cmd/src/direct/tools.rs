//! The tools the model is given, and nothing else.
//!
//! Six browser verbs and the plan's own memory. No shell, no files, no
//! `evaluate`, no way to run code of the model's choosing — which is the whole
//! of what `sandbox.rs` exists to fence off when the Cursor CLI is driving.
//! Here the fence is the list: a tool that is not below cannot be called
//! because the model is never told it exists.
//!
//! The guard judges a call **before** it runs. With the CLI it could only
//! judge afterwards, from the stream, by which time the page had been fetched;
//! a refusal here means the request never leaves the process. A refused call is
//! returned to the model as a failed tool result, not as the end of the run:
//! being told "not that host" is something it can act on.
//!
//! Every browser tool answers with the page in the same shape Playwright's
//! server used, because the scrape prompts, `thrift::trim`, `trail` and the
//! guard's host scan were all written against it.

use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::cdp::Cdp;
use crate::guard::Guard;
use crate::llm::ToolDef;

/// The page snapshot script, run in the page.
const SNAPSHOT_JS: &str = include_str!("snapshot.js");

/// How long to let a page settle after a navigation.
const SETTLE: Duration = Duration::from_secs(12);

/// What a tool call did.
pub struct Outcome {
    /// What the model is told.
    pub content: String,
    pub is_error: bool,
    /// What the trail and the guard see. Deliberately *not* the snapshot: a
    /// listing page carries hundreds of links, and recording them all as
    /// "pages this plan visited" would drown the record it is meant to keep.
    pub observed: Value,
}

impl Outcome {
    fn ok(content: String, observed: Value) -> Self {
        Self { content, is_error: false, observed }
    }
    fn failed(why: impl std::fmt::Display) -> Self {
        Self { content: why.to_string(), is_error: true, observed: Value::Null }
    }
}

/// The tools the model is offered. A free function, and the order is fixed:
/// this list is part of the prefix every provider caches on.
pub fn definitions(with_memory: bool) -> Vec<ToolDef> {
    let mut out = vec![
        ToolDef {
            name: "browser_navigate".into(),
            description: "Open a web page and return what is on it. Use this for search-engine \
                          queries and for listing pages. Returns the page as an outline: every \
                          line is an element, and `[ref=e12]` is how you name one to click or type in."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": { "url": { "type": "string", "description": "The full URL, including https://" } },
                "required": ["url"]
            }),
        },
        ToolDef {
            name: "browser_snapshot".into(),
            description: "Read the current page again. Use after something on the page changed \
                          — a filter applied, more results loaded — and you need to see the result."
                .into(),
            parameters: json!({ "type": "object", "properties": {} }),
        },
        ToolDef {
            name: "browser_click".into(),
            description: "Click an element, named by the `ref` the page outline gave it.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "ref": { "type": "string", "description": "A ref from the outline, e.g. e12" } },
                "required": ["ref"]
            }),
        },
        ToolDef {
            name: "browser_type".into(),
            description: "Type into a field, named by its `ref`. Set `submit` to press Enter afterwards.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "string", "description": "A ref from the outline" },
                    "text": { "type": "string" },
                    "submit": { "type": "boolean", "description": "Press Enter after typing" }
                },
                "required": ["ref", "text"]
            }),
        },
        ToolDef {
            name: "browser_press_key".into(),
            description: "Press a key on the page: Enter, Tab, Escape, PageDown, PageUp, Home, End or an arrow key.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "key": { "type": "string" } },
                "required": ["key"]
            }),
        },
        ToolDef {
            name: "browser_back".into(),
            description: "Go back to the previous page. Cheaper than opening a listing page again by URL.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        },
        ToolDef {
            name: "browser_more".into(),
            description: "Read the next part of the page you are on. A long page is given in parts; \
                          ask for the next only when what you need is not in the part you have."
                .into(),
            parameters: json!({ "type": "object", "properties": {} }),
        },
    ];
    // Web search through the provider's API, when the operator has it on
    // (`websearch.rs`). Fixed for the life of the process, so the cached
    // prefix does not move.
    if crate::websearch::on() {
        out.push(ToolDef {
            name: "web_search".into(),
            description: format!(
                "Search the web. Returns up to {} results — title, link and snippet — without opening a page, \
                 and does not use up your pages. Use this for every web search instead of opening a \
                 search engine in the browser; then open the results worth reading with browser_navigate. \
                 Give several searches at once in `queries` rather than one per step.",
                crate::websearch::per_page_word()
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "The search words. Operators work: \"exact phrase\", site:example.com, -word" },
                    "queries": { "type": "array", "items": { "type": "string" }, "description": "Several searches to run at once, up to five, in place of `query`. Use this whenever you can name more than one." },
                    "page": { "type": "integer", "description": "Results page, starting at 1. Ask for 2, 3… for more results on the same words." }
                }
            }),
        });
    }
    // The plan's own memory: what it has already stored and already
    // searched. Descriptions are the ones written for the MCP server.
    if with_memory {
        for t in crate::mcp::tool_definitions() {
            out.push(ToolDef {
                name: t["name"].as_str().unwrap_or_default().to_string(),
                description: t["description"].as_str().unwrap_or_default().to_string(),
                parameters: t["inputSchema"].clone(),
            });
        }
    }
    out
}

/// A `document.querySelector` argument for the ref the model named, as a JSON
/// string so nothing it sends can end the selector early and reach another
/// element.
fn selector(args: &Value) -> Result<String> {
    let r = args.get("ref").and_then(Value::as_str).unwrap_or_default().trim();
    if r.is_empty() || !r.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(anyhow!("'{}' is not a ref from the page outline", crate::guard::safe_for_log(r, 40)));
    }
    Ok(json!(format!("[data-hw-ref=\"{r}\"]")).to_string())
}

pub struct Tools {
    cdp: Cdp,
    guard: Guard,
    memory: Option<super::memory::Memory>,
    /// Pages opened so far, against the budget.
    opened: usize,
    budget: usize,
    /// Set once the call is out of turns: every tool call after is refused.
    closed: bool,
    /// Web searches made in this call, against `search_allowance`.
    searched: usize,
    /// This call's search allowance when the pipeline set one (0 = by pages).
    searches: usize,
    /// Sites that did not load in this call: not tried, or searched for, again.
    dead: Vec<String>,
    /// Site furniture already shown, so the trimmer can drop a repeat.
    seen: crate::thrift::trim::Seen,
    /// The parts of the current page not yet shown (`browser_more`).
    rest: Rest,
    /// Searches already answered in this call, by their words and page.
    asked: std::collections::HashSet<String>,
}

/// What is left of a long page: where it is, the parts still to show (next
/// first), and how many it came to.
#[derive(Default)]
struct Rest {
    url: String,
    title: String,
    parts: std::collections::VecDeque<String>,
    total: usize,
}

/// How much of a page the model is given at once, in characters (about a
/// quarter as many tokens). A page stays in the conversation for several
/// turns, and with no ceiling one long page was read again in full on each:
/// seven turns of 88k tokens in run 118. `HUNTWELL_PAGE_CHARS`.
const PAGE_CHARS: usize = 24_000;
/// Parts a page is given in at most; beyond them it is not shown.
const MAX_PARTS: usize = 6;

fn page_chars() -> usize {
    crate::config::get("HUNTWELL_PAGE_CHARS").and_then(|v| v.trim().parse().ok()).unwrap_or(PAGE_CHARS).clamp(4_000, 400_000)
}

/// A page outline as parts of about `max` characters, cut between lines.
fn parts_of(outline: &str, max: usize) -> Vec<String> {
    if outline.len() <= max + max / 4 {
        // A little over is not worth a second turn.
        return vec![outline.to_string()];
    }
    let mut parts: Vec<String> = vec![String::new()];
    for line in outline.lines() {
        if parts.last().is_some_and(|last| !last.is_empty() && last.len() + line.len() + 1 > max) {
            parts.push(String::new());
        }
        if let Some(last) = parts.last_mut() {
            last.push_str(line);
            last.push('\n');
        }
    }
    if parts.len() > MAX_PARTS {
        parts.truncate(MAX_PARTS);
        if let Some(last) = parts.last_mut() {
            last.push_str("[The page goes on beyond this; the rest is not shown.]\n");
        }
    }
    parts
}

fn page_text(url: &str, title: &str, part: usize, total: usize, body: &str) -> String {
    if total <= 1 {
        return format!("### Page\n- Page URL: {url}\n- Page Title: {title}\n### Snapshot\n{body}");
    }
    let more = if part < total { "call browser_more for the next part, only if what you need is not in this one" } else { "this is the last part" };
    format!("### Page\n- Page URL: {url}\n- Page Title: {title}\n- Part {part} of {total}: {more}\n### Snapshot\n{body}")
}

/// Searches one `web_search` call may carry.
pub const MAX_QUERIES: usize = 5;

/// The searches one `web_search` call asked for: `query`, then `queries`,
/// each once, five at most.
pub fn search_queries(args: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let one = args.get("query").and_then(Value::as_str).into_iter();
    let many = args.get("queries").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    for q in one.chain(many) {
        let q = q.trim();
        if !q.is_empty() && !out.iter().any(|o| o == q) {
            out.push(q.to_string());
        }
    }
    out.truncate(MAX_QUERIES);
    out
}

/// The site a URL is on, without `www.`: what a failed load is remembered by.
fn host_of(url: &str) -> String {
    reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_ascii_lowercase())).unwrap_or_default()
}

fn not_retried(host: &str) -> String {
    format!("not retried: {host} did not load earlier in this task and cannot be reached from here. Use another source, or answer with what you have.")
}

impl Tools {
    pub async fn open(guard: Guard, memory: Option<super::memory::Memory>, budget: usize) -> Result<Self> {
        let cdp = Cdp::connect(&crate::browser::cdp_endpoint()).await?;
        Ok(Self { cdp, guard, memory, opened: 0, budget, searched: 0, searches: super::search_budget(), dead: Vec::new(), closed: false, seen: crate::thrift::trim::Seen::default(), rest: Rest::default(), asked: Default::default() })
    }

    /// Pages opened so far in this call. Zero after an answer means the model
    /// replied out of its own memory rather than off the web.
    pub fn opened(&self) -> usize {
        // A page that would not load was still a page gone to.
        self.opened + self.dead.len()
    }

    /// How many turns this call's allowances come to: every page it may open
    /// and every search it may make, each a turn of its own when a model asks
    /// for one thing at a time. The loop's turn limit is set from this, so the
    /// limit cannot bite before the allowances do (it used to be a flat 40,
    /// which a call allowed 20 pages and 40 searches met half-way through).
    pub fn work_allowed(&self) -> usize {
        let pages = if self.budget == 0 { 30 } else { self.budget };
        pages + if crate::websearch::on() { self.search_allowance() } else { 0 }
    }

    /// No more tool calls: the call is out of turns and owes its answer.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// What the model is told it can do.
    pub fn definitions(&self) -> Vec<ToolDef> {
        definitions(self.memory.is_some())
    }


    /// Run one call the model asked for.
    pub async fn run(&mut self, name: &str, args: &Value) -> Outcome {
        // Before anything happens. `judge_before` sees the arguments only,
        // which for a navigation is the URL — the one thing worth stopping.
        if let Some(v) = self.guard.judge_before(name, args) {
            return Outcome::failed(format!(
                "refused: {}. {}",
                v.detail,
                "Stay on the sites the task named and their search pages."
            ));
        }
        if self.closed {
            return Outcome::failed("no more tool calls in this task — reply now with the rows you have, in the format the task asked for.");
        }
        let result = match name {
            "browser_navigate" => self.navigate(args).await,
            "browser_snapshot" => self.page("").await,
            "browser_click" => self.click(args).await,
            "browser_type" => self.type_into(args).await,
            "browser_press_key" => self.press(args).await,
            "browser_back" => self.back().await,
            "browser_more" => self.more(),
            "web_search" if crate::websearch::on() => self.web_search(args).await,
            other => self.memory_tool(other, args).await,
        };
        match result {
            Ok(o) => o,
            // A page that would not load is a fact about the page, so the
            // model is told and the run goes on.
            Err(e) => Outcome::failed(crate::guard::safe_for_log(&format!("{e:#}"), 300)),
        }
    }

    async fn navigate(&mut self, args: &Value) -> Result<Outcome> {
        let url = args.get("url").and_then(Value::as_str).unwrap_or_default().trim().to_string();
        if url.is_empty() {
            return Ok(Outcome::failed("browser_navigate needs a url"));
        }
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Ok(Outcome::failed(format!("'{}' is not a web address — give a full https:// URL", crate::guard::safe_for_log(&url, 80))));
        }
        // With the search API on, a search engine's results page is the one
        // thing the browser is not for: it is the costly way to get what
        // web_search returns, and where a cloud browser meets a bot wall.
        if crate::websearch::on() && crate::websearch::is_engine_results(&url) {
            return Ok(Outcome::failed(
                "search engines are not opened in the browser here — call web_search with those words instead (it returns the results directly and uses none of your pages).",
            ));
        }
        // The budget is real here, not advice: beyond it a page costs more in
        // re-reading than it can add, so the tool says no and the model
        // answers with what it has.
        if self.budget > 0 && self.opened >= self.budget {
            return Ok(Outcome::failed(format!(
                "page budget spent ({} of {} opened). Do not open more pages — answer now with what you have, in the format the task asked for.",
                self.opened, self.budget
            )));
        }
        // A site that did not load a moment ago will not load now: run 115's
        // lookups went back to one such registry, and searched for it, until
        // their allowances were gone.
        let host = host_of(&url);
        if self.dead.contains(&host) {
            return Ok(Outcome::failed(not_retried(&host)));
        }
        if let Err(e) = self.cdp.navigate(&url, SETTLE).await {
            // Not counted against the pages: nothing was read.
            if !host.is_empty() {
                self.dead.push(host.clone());
            }
            return Ok(Outcome::failed(format!(
                "{} That site cannot be reached from here: do not open it or search for it again in this task — use another source, or answer with what you have.",
                crate::guard::safe_for_log(&format!("{e:#}"), 240)
            )));
        }
        self.opened += 1;
        self.page(&url).await
    }

    /// How many searches one call may make: each is a paid request, so a
    /// model that only ever searches is stopped the way one that only ever
    /// opens pages is. Generous beside the page budget — searching is cheap,
    /// it is searching without end that is not.
    fn search_allowance(&self) -> usize {
        // As many as pages (it was twice that): a search returns twenty
        // results now, not ten, and every one the call was allowed was used.
        if self.searches > 0 {
            self.searches
        } else if self.budget == 0 {
            15
        } else {
            self.budget.clamp(8, 20)
        }
    }

    async fn web_search(&mut self, args: &Value) -> Result<Outcome> {
        let query = args.get("query").and_then(Value::as_str).unwrap_or_default().trim().to_string();
        if query.is_empty() {
            return Ok(Outcome::failed("web_search needs a query"));
        }
        let page = args.get("page").and_then(Value::as_i64).unwrap_or(1).clamp(1, crate::websearch::MAX_PAGE);
        if self.searched >= self.search_allowance() {
            return Ok(Outcome::failed(format!(
                "search allowance spent ({} searches). Open the results you have, or answer now with what you have, in the format the task asked for.",
                self.searched
            )));
        }
        // The plan ran these words on an earlier run and took what they
        // returned: not run again, not charged, not counted.
        if page == 1 && crate::websearch::ran_on_an_earlier_run(&query) {
            return Ok(Outcome::failed(
                "not run: this plan ran that search on an earlier run and already has what it returned. Search other words (another segment, directory or phrasing), ask for page 2 of it, or answer with what you have.",
            ));
        }
        let lower = query.to_ascii_lowercase();
        if let Some(host) = self.dead.iter().find(|h| lower.contains(h.as_str())) {
            return Ok(Outcome::failed(not_retried(host)));
        }
        // The same words twice in one call return the same list: a turn and
        // a second reading of it for nothing (run 130 did it within five turns).
        if !self.asked.insert(format!("{}|{page}", crate::websearch::same_words(&query))) {
            return Ok(Outcome::failed(format!(
                "not run again: you already made this search in this task and it returns the same results. Search other words, ask for page {} of it, or go on with what you have.",
                (page + 1).min(crate::websearch::MAX_PAGE)
            )));
        }
        self.searched += 1;
        let hits = crate::websearch::search(&query, page).await?;
        // Where the workspace has the Jev layer: results plainly unrelated to
        // the task are left out before the model reads the list (`jev::sift`).
        let (hits, left_out) = crate::jev::sift(&query, hits).await;
        // For whoever is watching the run: there is no page to look at.
        println!("{}", crate::websearch::log_line(&hits));
        // The trail sees a search — these words, this page of results — the
        // same way it sees one made in the browser.
        let at = crate::websearch::trail_url(&query, page);
        let mut shown = crate::websearch::render(&query, page, &hits);
        if left_out > 0 {
            shown.push_str(&format!("\n({left_out} more results were plainly unrelated to the task and are not listed.)"));
        }
        Ok(Outcome::ok(shown, json!({ "requested": at, "url": at })))
    }

    async fn click(&mut self, args: &Value) -> Result<Outcome> {
        let target = selector(args)?;
        // Scrolled into view first: a click on an element off-screen is the
        // commonest reason a page ignores one.
        let script = format!(
            "(() => {{ const el = document.querySelector({target}); if (!el) return 'gone'; \
              el.scrollIntoView({{block:'center'}}); el.click(); return 'ok'; }})()"
        );
        match self.cdp.eval(&script).await?.as_str() {
            Some("ok") => {
                // A click may navigate; let it.
                tokio::time::sleep(Duration::from_millis(900)).await;
                self.page("").await
            }
            _ => Ok(Outcome::failed("that ref is not on the page any more — take a fresh snapshot first")),
        }
    }

    async fn type_into(&mut self, args: &Value) -> Result<Outcome> {
        let target = selector(args)?;
        let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
        let script = format!(
            "(() => {{ const el = document.querySelector({target}); if (!el) return 'gone'; \
              el.focus(); el.value = {}; \
              el.dispatchEvent(new Event('input', {{bubbles:true}})); \
              el.dispatchEvent(new Event('change', {{bubbles:true}})); return 'ok'; }})()",
            json!(text)
        );
        if self.cdp.eval(&script).await?.as_str() != Some("ok") {
            return Ok(Outcome::failed("that ref is not on the page any more — take a fresh snapshot first"));
        }
        if args.get("submit").and_then(Value::as_bool).unwrap_or(false) {
            self.cdp.press("Enter").await?;
            tokio::time::sleep(Duration::from_millis(1200)).await;
        }
        self.page("").await
    }

    async fn press(&mut self, args: &Value) -> Result<Outcome> {
        let key = args.get("key").and_then(Value::as_str).unwrap_or_default();
        self.cdp.press(key).await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.page("").await
    }

    async fn back(&mut self) -> Result<Outcome> {
        self.cdp.eval("history.back()").await?;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        self.page("").await
    }


    /// The current page, in the shape the prompts expect.
    async fn page(&mut self, requested: &str) -> Result<Outcome> {
        let url = self.cdp.url().await;
        let title = self.cdp.title().await;
        let yaml = self.cdp.eval(SNAPSHOT_JS).await?.as_str().unwrap_or_default().to_string();
        let host = super::super::thrift::page::host_of(&url).unwrap_or_default();
        // Trimmed in memory, before the model ever sees it — no file, and no
        // second process to go wrong.
        let yaml = crate::thrift::trim::trim_snapshot(&yaml, &host, &mut self.seen).unwrap_or(yaml);

        // A long page is given a part at a time; the refs in a later part
        // still name the elements, since the page itself has not changed.
        let mut parts: std::collections::VecDeque<String> = parts_of(&yaml, page_chars()).into();
        let total = parts.len();
        let first = parts.pop_front().unwrap_or_default();
        let mut content = page_text(&url, &title, 1, total, &first);
        // Where the workspace has the Jev layer: a page gone to that holds
        // nothing for the task is said in a line instead of read, and stays a
        // `browser_more` away (`jev::page_adds_nothing`). Only a page just
        // navigated to: one the model clicked into or asked to see again is shown.
        if !requested.is_empty() {
            if let Some(p) = crate::jev::page_adds_nothing(&url, &title, &first).await {
                println!("  jev        page left out ({p:.2} that it helps): {}", crate::guard::safe_for_log(&url, 120));
                content = format!(
                    "### Page\n- Page URL: {url}\n- Page Title: {title}\n### Not shown\nA quick check of this page found nothing on it for this task, so its contents are left out. \
                     Go on to another source. Only if you have a specific reason to think what you need is here, call browser_more to read it."
                );
                parts.push_front(first);
            }
        }
        // Only the addresses, never the snapshot: the trail records where a
        // plan has been, not every link it saw.
        let observed = json!({ "requested": requested, "url": url });
        self.rest = Rest { url, title, parts, total };
        Ok(Outcome::ok(content, observed))
    }

    /// The next part of the page last read. No browser call: the outline was
    /// taken when the page was opened.
    fn more(&mut self) -> Result<Outcome> {
        let Some(next) = self.rest.parts.pop_front() else {
            return Ok(Outcome::failed("there is no more of this page: you have all of it. Go on with what you have."));
        };
        let part = self.rest.total - self.rest.parts.len();
        Ok(Outcome::ok(page_text(&self.rest.url, &self.rest.title, part, self.rest.total, &next), Value::Null))
    }

    async fn memory_tool(&mut self, name: &str, args: &Value) -> Result<Outcome> {
        let Some(memory) = self.memory.clone() else {
            return Ok(Outcome::failed(format!("there is no tool called {name}")));
        };
        // Over a channel to the thread that owns the records — see
        // `direct::memory` for why it cannot simply be called here.
        match memory.call(name, args).await {
            Ok(text) => Ok(Outcome::ok(text, Value::Null)),
            Err(e) => Ok(Outcome::failed(format!("{e:#}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tool list is the security boundary, so what is *not* on it matters
    /// as much as what is.
    #[test]
    fn the_model_is_offered_browsing_and_nothing_else() {
        let names: Vec<String> = definitions(false).iter().map(|t| t.name.clone()).collect();
        assert_eq!(
            names,
            vec!["browser_navigate", "browser_snapshot", "browser_click", "browser_type", "browser_press_key", "browser_back", "browser_more"]
        );
        for forbidden in ["shell", "bash", "read", "write", "glob", "evaluate", "run_code", "websearch", "fetch"] {
            assert!(!names.iter().any(|n| n.to_lowercase().contains(forbidden)), "{forbidden} must not be offered");
        }
        // Plan memory is added only when the run has a plan behind it.
        let with = definitions(true);
        assert!(with.len() > names.len());
        assert!(with.iter().any(|t| t.name == "prospect_known"));
        // Every tool must carry a schema a provider will accept.
        for t in with {
            assert_eq!(t.parameters["type"], "object", "{}", t.name);
            assert!(!t.description.trim().is_empty(), "{}", t.name);
        }
    }

    /// Run 118 read one 88k-token page again on seven turns. A page is now
    /// given in parts, cut between elements, nothing lost up to the limit.
    #[test]
    fn a_long_page_comes_in_parts_and_a_short_one_whole() {
        let short = "- link \"x\"\n".repeat(100);
        assert_eq!(parts_of(&short, 24_000), vec![short.clone()]);
        let long: String = (0..6000).map(|i| format!("- link \"row {i}\" [ref=e{i}]\n")).collect();
        let parts = parts_of(&long, 24_000);
        assert_eq!(parts.len(), MAX_PARTS);
        assert!(parts.iter().all(|p| p.len() <= 24_100), "no part over the limit");
        assert!(parts.iter().all(|p| p.starts_with("- link")), "cut between lines, never inside one");
        assert!(long.starts_with(&parts[..2].concat()), "the parts are the page, in order");
        assert!(parts.last().unwrap().contains("the rest is not shown"), "and the reader is told where it was cut short");
        // What the model reads says there is more, and how to get it.
        let shown = page_text("https://a.test", "T", 1, 3, "- link");
        assert!(shown.starts_with("### Page\n") && shown.contains("### Snapshot") && shown.contains("Part 1 of 3") && shown.contains("browser_more"));
        assert!(!page_text("https://a.test", "T", 1, 1, "- link").contains("Part"));
    }

    #[test]
    fn one_search_call_can_carry_several_searches() {
        assert_eq!(search_queries(&json!({ "query": " a " })), vec!["a"]);
        assert_eq!(search_queries(&json!({ "queries": ["a", "b", "a", "", 3] })), vec!["a", "b"]);
        assert_eq!(search_queries(&json!({ "query": "z", "queries": ["a", "b", "c", "d", "e", "f"] })).len(), MAX_QUERIES);
        assert!(search_queries(&json!({})).is_empty());
    }

    #[test]
    fn a_ref_from_the_model_cannot_become_a_selector_of_its_own() {
        assert_eq!(selector(&json!({ "ref": "e12" })).unwrap(), r#""[data-hw-ref=\"e12\"]""#);
        for bad in ["e12\"], script", "*", "", "e12 a", "e1\']", "e1\\"] {
            assert!(selector(&json!({ "ref": bad })).is_err(), "{bad:?} must be refused");
        }
    }

    /// Against a real browser, for comparing with Playwright's own snapshot of
    /// the same page. Start Chrome with `--remote-debugging-port=9222`, then:
    ///
    /// ```text
    /// HUNTWELL_CDP_PORT=9222 HUNTWELL_PAGE=https://… \
    ///   cargo test live_snapshot -- --ignored --nocapture
    /// ```
    #[tokio::test]
    #[ignore]
    async fn live_snapshot() {
        let url = std::env::var("HUNTWELL_PAGE").expect("set HUNTWELL_PAGE");
        let mut tools = Tools::open(Guard::new(vec![]), None, 0).await.expect("a browser");
        let out = tools.run("browser_navigate", &json!({ "url": url })).await;
        assert!(!out.is_error, "{}", out.content);
        if let Ok(dest) = std::env::var("HUNTWELL_SNAPSHOT_OUT") {
            std::fs::write(dest, &out.content).unwrap();
        }
        println!("{}", out.content);
    }

    #[test]
    fn the_guard_answers_before_a_page_is_fetched() {
        let guard = Guard::new(vec!["cars.test".into()]);
        assert!(guard.judge_before("browser_navigate", &json!({ "url": "https://cars.test/x" })).is_none());
        let refused = guard.judge_before("browser_navigate", &json!({ "url": "https://elsewhere.test/x" }));
        assert!(refused.is_some(), "an off-allowlist host must be stopped before the request");
        // And a tool with no host in it is not the host check's business.
        assert!(guard.judge_before("browser_snapshot", &json!({})).is_none());
    }
}
