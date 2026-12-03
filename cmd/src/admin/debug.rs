//! The plan debugger's reading of a run's log.
//!
//! A run already prints everything it does. This turns those lines into the
//! figures somebody improving the process asks for first: how many agent calls
//! there were and what each cost, which searches were made and which pages
//! opened, who was looked up, who was kept and why the rest were not. It is a
//! reading of the log and nothing more, so it can never disagree with it; the
//! log itself goes in the export beside it.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Value};

/// The most of any one list kept in a digest: an export is for reading.
const LIST_MAX: usize = 400;

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("a fixed pattern"))
}

/// `%41` and `+` as typed into a search engine's address, read back. Bytes
/// that do not decode are kept as they are: this is for a reader.
fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
                match (hex(b[i + 1]), hex(b[i + 2])) {
                    (Some(hi), Some(lo)) => {
                        out.push(hi * 16 + lo);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The words of a search, from the results page's address. The log shortens
/// long addresses, so the words may end in "…".
fn search_words(url: &str) -> Option<String> {
    if !crate::trail::is_search(url) {
        return None;
    }
    let query = url.split_once('?')?.1;
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| matches!(*k, "q" | "query" | "p" | "text" | "wd"))
        .map(|(_, v)| unquote(v))
}

/// What a run did, read off its log lines in order.
pub fn digest(lines: &[String]) -> Value {
    static STAGE: OnceLock<Regex> = OnceLock::new();
    static TOOL: OnceLock<Regex> = OnceLock::new();
    static TOKENS: OnceLock<Regex> = OnceLock::new();
    static CHARGED: OnceLock<Regex> = OnceLock::new();
    static LOOKUP: OnceLock<Regex> = OnceLock::new();
    static NOT_KEPT: OnceLock<Regex> = OnceLock::new();
    static STORED: OnceLock<Regex> = OnceLock::new();
    static PROBLEM: OnceLock<Regex> = OnceLock::new();
    let stage_re = re(&STAGE, r"^\[(\d)/(\d) ([a-z ]+)\]");
    let tool_re = re(&TOOL, r"^\s+(\S+)\s+→\s+(\S+)(?:\s+(.*))?$");
    let tokens_re = re(&TOKENS, r"^\s+tokens\s+(.+)$");
    let charged_re = re(&CHARGED, r"^\s+searches\s+(\d+) through the search API — charged as (\S+) tokens");
    let lookup_re = re(&LOOKUP, r"^\s+\[(\d+)/(\d+)\] (.+)$");
    let not_kept_re = re(&NOT_KEPT, r"^\s*· not kept \((.+?)\): (.+)$");
    let stored_re = re(&STORED, r"^\s*✓ stored \d+/\d+\s+(.+)$");
    let problem_re = re(&PROBLEM, r"(?i)^\s*(!|✖)|^\s+\S+\s+[⚠✖]\s|^\[warn\]|\berror\b|_error\b|\bfailed\b|panicked|refused|\bcould not\b|\bunavailable\b|exhausted");

    let mut stage = String::from("start");
    let mut tools: BTreeMap<String, i64> = BTreeMap::new();
    // One entry per agent call: a call ends with its `tokens` line.
    let mut calls: Vec<Value> = Vec::new();
    let (mut call_tools, mut call_searches, mut call_pages) = (0i64, 0i64, 0i64);
    let mut searches: Vec<Value> = Vec::new();
    let mut pages: Vec<Value> = Vec::new();
    let mut lookups: Vec<String> = Vec::new();
    let mut stored: Vec<String> = Vec::new();
    let mut not_kept: Vec<Value> = Vec::new();
    let mut reasons: BTreeMap<String, i64> = BTreeMap::new();
    let mut problems: Vec<String> = Vec::new();
    let mut by_stage: Vec<String> = Vec::new();
    let (mut api_searches, mut search_tokens) = (0i64, String::new());
    let mut in_summary = false;
    let (mut total_searches, mut total_pages) = (0i64, 0i64);

    for line in lines {
        let line = line.trim_end();
        if in_summary {
            // The end-of-run table: indented rows until something else.
            if line.starts_with("  ") && !line.trim().is_empty() {
                by_stage.push(line.trim().to_string());
                continue;
            }
            in_summary = false;
        }
        if line.starts_with("[tokens] by stage") {
            in_summary = true;
            continue;
        }
        if let Some(c) = stage_re.captures(line) {
            stage = c[3].trim().to_string();
            continue;
        }
        if let Some(c) = tool_re.captures(line) {
            let (at, name, rest) = (&c[1], &c[2], c.get(3).map(|m| m.as_str()).unwrap_or(""));
            *tools.entry(name.to_string()).or_default() += 1;
            call_tools += 1;
            if name.ends_with("web_search") {
                call_searches += 1;
                total_searches += 1;
                if searches.len() < LIST_MAX {
                    searches.push(json!({ "at": at, "stage": stage, "through": "api", "words": rest }));
                }
            } else if name == "browser.navigate" {
                let url = rest.split_whitespace().next().unwrap_or("");
                match search_words(url) {
                    Some(words) => {
                        call_searches += 1;
                        total_searches += 1;
                        if searches.len() < LIST_MAX {
                            searches.push(json!({ "at": at, "stage": stage, "through": "browser", "words": words }));
                        }
                    }
                    None => {
                        call_pages += 1;
                        total_pages += 1;
                        if pages.len() < LIST_MAX {
                            pages.push(json!({ "at": at, "stage": stage, "url": url }));
                        }
                    }
                }
            }
            continue;
        }
        if let Some(c) = tokens_re.captures(line) {
            calls.push(json!({
                "stage": stage, "tool_calls": call_tools, "searches": call_searches, "pages": call_pages, "tokens": c[1].trim(),
            }));
            (call_tools, call_searches, call_pages) = (0, 0, 0);
            continue;
        }
        if let Some(c) = charged_re.captures(line) {
            api_searches += c[1].parse::<i64>().unwrap_or(0);
            search_tokens = c[2].to_string();
            continue;
        }
        if let Some(c) = not_kept_re.captures(line) {
            *reasons.entry(c[1].to_string()).or_default() += 1;
            if not_kept.len() < LIST_MAX {
                not_kept.push(json!({ "why": &c[1], "who": c[2].trim() }));
            }
            continue;
        }
        if let Some(c) = stored_re.captures(line) {
            if stored.len() < LIST_MAX {
                stored.push(c[1].trim().to_string());
            }
            continue;
        }
        if let Some(c) = lookup_re.captures(line) {
            if lookups.len() < LIST_MAX {
                lookups.push(c[3].trim().to_string());
            }
            continue;
        }
        if problem_re.is_match(line) && problems.len() < LIST_MAX {
            problems.push(line.trim().to_string());
        }
    }

    json!({
        "counts": {
            "agent_calls": calls.len(),
            "tool_calls": tools.values().sum::<i64>(),
            "searches": total_searches,
            "searches_charged_through_api": api_searches,
            "pages_opened": total_pages,
            "lookups": lookups.len(),
            "stored": stored.len(),
            "not_kept": reasons.values().sum::<i64>(),
            "problems": problems.len(),
        },
        "tools": tools,
        "tokens_by_stage": by_stage,
        "last_search_charge_tokens": search_tokens,
        "agent_calls": calls,
        "searches": searches,
        "pages": pages,
        "lookups": lookups,
        "stored": stored,
        "not_kept": not_kept,
        "not_kept_reasons": reasons,
        "problems": problems,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_is_read_into_what_the_run_did() {
        let log = r#"huntwell run "Realtors"  (run #7)
[1/4 scrape] stored prompt, prompt 3.2 KB
     10.4s  → GetMcpTools
     21.7s  → browser.navigate https://www.google.com/search?q=%22realtor%22+%22gmail.com%22+Austin&start=10
     29.2s  → browser.snapshot depth=8
     31.0s  → web_search "Jane Doe" "gmail.com"
     40.0s  → browser.navigate https://janedoe.example/contact
     41.0s  ⚠ browser call timed out — usually a slow or hung page
  tokens     12.4k in · 800 out
  searches   1 through the search API — charged as 5,000 tokens
  → 3 rows returned in 40s
[3/4 enrich] 3 to look up
  [1/3] Doe Realty
     5.0s  → browser.navigate https://doerealty.example/
  tokens     4.0k in · 200 out
  ✓ stored 1/3  Jane Doe | doerealty.example~jane-doe | Doe Realty
  [2/3] Roe & Co
        enrichment_error: the model returned nothing
  · not kept (no personal email): Sam Roe | Roe & Co
[tokens] by stage
  scrape       1 call(s)  12.4k in · 800 out
  total        2 call(s)  16.4k in · 1.0k out
[done] 1 new"#;
        let lines: Vec<String> = log.lines().map(str::to_string).collect();
        let d = digest(&lines);
        assert_eq!(d["counts"]["agent_calls"], 2);
        assert_eq!(d["counts"]["searches"], 2);
        assert_eq!(d["counts"]["pages_opened"], 2);
        assert_eq!(d["counts"]["searches_charged_through_api"], 1);
        assert_eq!(d["counts"]["stored"], 1);
        assert_eq!(d["counts"]["not_kept"], 1);
        // A search in the browser is read back as the words typed.
        assert_eq!(d["searches"][0]["words"], "\"realtor\" \"gmail.com\" Austin");
        assert_eq!(d["searches"][0]["through"], "browser");
        assert_eq!(d["searches"][1]["through"], "api");
        assert_eq!(d["pages"][1]["stage"], "enrich");
        // Each call with what it did and what it cost.
        assert_eq!(d["agent_calls"][0], json!({ "stage": "scrape", "tool_calls": 5, "searches": 2, "pages": 1, "tokens": "12.4k in · 800 out" }));
        assert_eq!(d["tools"]["browser.navigate"], 3);
        assert_eq!(d["not_kept_reasons"]["no personal email"], 1);
        assert_eq!(d["tokens_by_stage"].as_array().unwrap().len(), 2);
        // The timeout and the failed lookup are the problems; nothing else is.
        assert_eq!(d["counts"]["problems"], 2);
    }

    #[test]
    fn an_address_is_read_back_whatever_it_holds() {
        assert_eq!(unquote("a%20b+c"), "a b c");
        assert_eq!(unquote("100%"), "100%");
        assert_eq!(unquote("%zz%4"), "%zz%4");
        assert_eq!(search_words("https://example.com/page?q=x"), None);
    }
}
