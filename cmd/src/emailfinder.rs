//! Email finder: the likeliest address for a named person at a company, from
//! what the company's own site publishes. A module (`store::MODULE_EMAIL_FINDER`),
//! off unless an operator switched it on for the workspace; `web/emailfinder.rs`
//! is who may ask and what it costs.
//!
//! Three steps, each bounded:
//!
//! 1. **Read the site** ([`read_site`]): its home page and the pages it links
//!    to, contact and team pages first, over plain HTTP (`thrift::page`, so
//!    the SSRF guards and the HuntwellBot name are the ones every fetch has).
//!    Every address published at the company's mail domain is kept, and every
//!    pair of words that reads as a person's name.
//! 2. **Find the pattern** ([`classify`]): an address beside a name it can be
//!    built from (`jane.doe@` on a page that says "Jane Doe") says how the
//!    company writes addresses. Shared inboxes say nothing.
//! 3. **Check candidates with NeverBounce** ([`decide`]): the person's address
//!    under each pattern, the site's own first, until one is confirmed.
//!
//! Unlike everything a run stores, the answer here may be **constructed**, so
//! it is always labelled with how it was arrived at ([`Guess::confidence`])
//! and is never written into a plan's results by this module.
//!
//! Needs `NEVERBOUNCE_API_KEY`. Each check is a paid request.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::thrift::page;

pub const KEY: &str = "NEVERBOUNCE_API_KEY";

/// Pages read on one site, and how long reading may take in all. The request
/// waits on this, and a proxy in front of the website gives up at 100 seconds.
const MAX_PAGES: usize = 30;
const READ_FOR: Duration = Duration::from_secs(25);
/// Pages fetched at once: a small site should not notice us.
const AT_ONCE: usize = 5;
/// Addresses kept from one site, and names read off its pages.
const MAX_ADDRESSES: usize = 60;
const MAX_NAMES: usize = 3000;
/// Paid checks made for one person, and how long they may take in all.
pub const MAX_CHECKS: usize = 6;
pub const CHECK_FOR: Duration = Duration::from_secs(45);
/// A site's reading is kept this long, so a second person at the same company
/// costs no second crawl.
const SITE_KEPT: Duration = Duration::from_secs(60 * 60);

pub fn configured() -> bool {
    crate::config::get(KEY).is_some_and(|k| !k.trim().is_empty())
}

// ---- names ------------------------------------------------------------------

/// A person's name as an address would carry it: lower-case ASCII letters only.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Name {
    pub first: String,
    pub last: String,
}

const TITLES: [&str; 12] = ["dr", "mr", "mrs", "ms", "miss", "mx", "prof", "professor", "sir", "rev", "hon", "capt"];
const SUFFIXES: [&str; 14] = ["jr", "sr", "ii", "iii", "iv", "phd", "md", "esq", "cpa", "mba", "dds", "rn", "pe", "cfa"];

/// Letters as a mailbox name spells them: accents dropped, everything that is
/// not a letter removed ("O'Brien-Smith" is `obriensmith`).
fn fold(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().flat_map(char::to_lowercase) {
        match c {
            'a'..='z' => out.push(c),
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => out.push('a'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' => out.push('e'),
            'ì' | 'í' | 'î' | 'ï' | 'ī' => out.push('i'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => out.push('o'),
            'ù' | 'ú' | 'û' | 'ü' | 'ū' => out.push('u'),
            'ý' | 'ÿ' => out.push('y'),
            'ñ' | 'ń' => out.push('n'),
            'ç' | 'ć' | 'č' => out.push('c'),
            'š' | 'ś' => out.push('s'),
            'ž' | 'ź' | 'ż' => out.push('z'),
            'ł' => out.push('l'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            _ => {}
        }
    }
    out
}

/// The first and last name in what someone typed: titles, suffixes, middle
/// initials and anything in brackets left out; "Doe, Jane" read as Jane Doe.
/// `None` without both.
pub fn parse_name(typed: &str) -> Option<Name> {
    static BRACKETS: OnceLock<Regex> = OnceLock::new();
    let brackets = BRACKETS.get_or_init(|| Regex::new(r#"\([^)]*\)|"[^"]*""#).unwrap());
    let typed = brackets.replace_all(typed, " ");
    let word = |w: &str| {
        let f = fold(w);
        (!f.is_empty() && !TITLES.contains(&f.as_str()) && !SUFFIXES.contains(&f.as_str())).then_some(f)
    };
    let mut parts: Vec<Vec<String>> = typed.split(',').map(|p| p.split_whitespace().filter_map(word).collect()).filter(|p: &Vec<String>| !p.is_empty()).collect();
    // "Doe, Jane": the family name came first.
    let words: Vec<String> = if parts.len() == 2 { parts.swap(0, 1); parts.concat() } else { parts.concat() };
    // An initial is no name, unless initials are all there is.
    let full: Vec<&String> = words.iter().filter(|w| w.len() > 1).collect();
    let (first, last) = (full.first()?, full.last()?);
    (full.len() >= 2).then(|| Name { first: first.to_string(), last: last.to_string() })
}

/// Pairs of words on a page that read as a person's name. Loose on purpose
/// ("Contact Us" is one): a pair only ever matters when an address on the same
/// site can be built from it.
fn names_in(text: &str, out: &mut Vec<Name>, seen: &mut BTreeSet<(String, String)>) {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\b(\p{Lu}[\p{Ll}'’]{1,20})[ \t]+(?:\p{Lu}\.?[ \t]+)?(\p{Lu}[\p{L}'’-]{1,25})\b").unwrap());
    for c in re.captures_iter(text) {
        if out.len() >= MAX_NAMES {
            return;
        }
        let (first, last) = (fold(&c[1]), fold(&c[2]));
        if first.len() < 2 || last.len() < 2 {
            continue;
        }
        if seen.insert((first.clone(), last.clone())) {
            out.push(Name { first, last });
        }
    }
}

// ---- patterns ---------------------------------------------------------------

/// The ways a company writes a person's mailbox, the commonest first: with no
/// evidence from the site, this is the order they are tried in.
pub const PATTERNS: [&str; 14] = [
    "first.last", "flast", "first", "firstlast", "first_last", "f.last", "lastf", "firstl", "last", "first.l", "last.first", "first-last", "lastfirst", "fl",
];

/// `name` under `pattern`: the part of the address before the `@`.
pub fn render(pattern: &str, name: &Name) -> String {
    let (first, last) = (name.first.as_str(), name.last.as_str());
    let (f, l) = (&first[..1], &last[..1]);
    match pattern {
        "first.last" => format!("{first}.{last}"),
        "flast" => format!("{f}{last}"),
        "first" => first.to_string(),
        "firstlast" => format!("{first}{last}"),
        "first_last" => format!("{first}_{last}"),
        "f.last" => format!("{f}.{last}"),
        "lastf" => format!("{last}{f}"),
        "firstl" => format!("{first}{l}"),
        "last" => last.to_string(),
        "first.l" => format!("{first}.{l}"),
        "last.first" => format!("{last}.{first}"),
        "first-last" => format!("{first}-{last}"),
        "lastfirst" => format!("{last}{first}"),
        "fl" => format!("{f}{l}"),
        _ => String::new(),
    }
}

/// How sure a published address makes us of the pattern it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Evidence {
    /// A name on the site builds this address under the pattern.
    Named,
    /// Only its shape says so (`word.word`): no name on the site matched.
    Shaped,
}

/// The pattern one published mailbox name shows, given the names on its site.
fn classify(local: &str, names: &[Name]) -> Option<(&'static str, Evidence)> {
    let local = local.split('+').next().unwrap_or("");
    for p in PATTERNS {
        if names.iter().any(|n| render(p, n) == local) {
            return Some((p, Evidence::Named));
        }
    }
    let letters = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase());
    for (sep, whole, initial) in [('.', "first.last", Some("f.last")), ('_', "first_last", None), ('-', "first-last", None)] {
        if let Some((a, b)) = local.split_once(sep) {
            if !letters(a) || !letters(b) || b.len() < 2 {
                continue;
            }
            if a.len() >= 2 {
                return Some((whole, Evidence::Shaped));
            }
            if let Some(p) = initial {
                return Some((p, Evidence::Shaped));
            }
        }
    }
    None
}

// ---- reading a site -----------------------------------------------------------

/// An address a site publishes.
#[derive(Debug, Clone, Serialize)]
pub struct Published {
    pub email: String,
    /// The page it is on.
    pub page: String,
    /// The pattern it shows; empty for a shared inbox or one that shows none.
    pub pattern: String,
    /// A team's inbox (info@, sales@): no evidence of how people's are written.
    pub shared: bool,
}

/// What reading a company's site gave.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Site {
    /// The site, as a host without `www.`.
    pub host: String,
    /// Where its people's mail goes: the host, unless its addresses say otherwise.
    pub mail_domain: String,
    /// Pages read. 0 = the site would not be read at all.
    pub pages: usize,
    /// Addresses at the mail domain, in the order found.
    pub addresses: Vec<Published>,
    /// Patterns the addresses show, the best supported first, with how many
    /// addresses show each.
    pub patterns: Vec<(String, usize)>,
    /// Votes behind `patterns`, a named match counting twice a shaped one.
    #[serde(skip)]
    votes: Vec<(&'static str, usize)>,
}

/// The host in what someone typed as a website (`acme.com`,
/// `https://www.acme.com/about`, `jane@acme.com`), or `None` when it is not a
/// public host name.
pub fn host_of_input(typed: &str) -> Option<String> {
    let t = typed.trim().to_ascii_lowercase();
    let t = t.rsplit('@').next().unwrap_or("");
    let t = t.split_once("://").map(|(_, r)| r).unwrap_or(t);
    let host = t.split(['/', '?', '#', ':']).next().unwrap_or("").trim_start_matches("www.").trim_end_matches('.');
    let ok = host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && host.rsplit('.').next().is_some_and(|tld| tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()));
    ok.then(|| host.to_string())
}

/// A mail provider anyone can open a mailbox with: not a company's own domain,
/// and nobody's address there follows from their name.
pub fn is_mail_provider(host: &str) -> bool {
    crate::require::email_kind(&format!("someone@{host}"), "") == Some(crate::require::PERSONAL)
}

const PEOPLE_WORDS: [&str; 12] = ["contact", "about", "team", "staff", "people", "leadership", "management", "directory", "who", "attorneys", "partners", "bios"];
const NOT_PAGES: [&str; 22] = [
    ".pdf", ".jpg", ".jpeg", ".png", ".gif", ".svg", ".webp", ".zip", ".mp4", ".mp3", ".mov", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx", ".css", ".js", ".xml",
    ".ico", ".json",
];
const NOT_WORTH: [&str; 10] = ["/wp-json", "/wp-content", "/cart", "/checkout", "/login", "/signin", "/account", "/feed", "/tag/", "/cdn-cgi"];

/// Lower is read sooner: pages about the people, then short addresses (the
/// top of the site) before long ones (one blog post among hundreds).
fn rank(key: &str) -> (u8, usize) {
    let path = key.split_once('/').map(|(_, p)| p).unwrap_or("").to_ascii_lowercase();
    // A whole word of a short address: "/about-us", not a post with "about" in its title.
    let words: Vec<&str> = path.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let people = words.len() <= 4 && words.iter().any(|w| PEOPLE_WORDS.contains(w));
    (if people { 0 } else { 1 }, key.len())
}

fn worth_reading(key: &str) -> bool {
    let path = key.split('?').next().unwrap_or("").to_ascii_lowercase();
    key.len() <= 200 && !NOT_PAGES.iter().any(|e| path.ends_with(e)) && !NOT_WORTH.iter().any(|w| path.contains(w))
}

/// Read `host`'s site: at most [`MAX_PAGES`] pages in [`READ_FOR`]. Never an
/// error: a site that will not be read is a `Site` with no pages, and the
/// commonest patterns are then all there is to go on.
pub async fn read_site(host: &str) -> Site {
    let started = Instant::now();
    // Some sites answer only with `www.`, some only without.
    let mut origin = format!("https://{host}");
    let mut first = page::fetch(&format!("{origin}/")).await;
    if first.is_err() {
        origin = format!("https://www.{host}");
        first = page::fetch(&format!("{origin}/")).await;
    }
    let Ok(first) = first else {
        return Site { host: host.to_string(), mail_domain: host.to_string(), ..Site::default() };
    };
    let www = origin.contains("://www.");
    let url_of = |key: &str| format!("https://{}{key}", if www { "www." } else { "" });

    let mut found: Vec<(String, String)> = Vec::new();
    let mut names: Vec<Name> = Vec::new();
    let mut seen_names = BTreeSet::new();
    let home = page::link_key(&first.url);
    let mut seen: BTreeSet<String> = BTreeSet::from([home]);
    let mut queue: Vec<String> = Vec::new();
    let mut pages = 0usize;
    let mut take = |html: &str, url: &str, queue: &mut Vec<String>, seen: &mut BTreeSet<String>| {
        for addr in crate::thrift::contact::addresses(html) {
            if found.len() < MAX_ADDRESSES && !found.iter().any(|(a, _)| *a == addr) {
                found.push((addr, url.to_string()));
            }
        }
        names_in(&page::text(html, 80_000), &mut names, &mut seen_names);
        for key in page::same_site_links(html, url) {
            if worth_reading(&key) && seen.insert(key.clone()) {
                queue.push(key);
            }
        }
    };
    take(&first.html, &first.url, &mut queue, &mut seen);
    pages += 1;

    while pages < MAX_PAGES && !queue.is_empty() {
        let Some(left) = READ_FOR.checked_sub(started.elapsed()).filter(|d| !d.is_zero()) else { break };
        queue.sort_by_key(|k| rank(k));
        let wave: Vec<String> = queue.drain(..queue.len().min(AT_ONCE).min(MAX_PAGES - pages)).map(|k| url_of(&k)).collect();
        let fetched = tokio::time::timeout(left, futures_util::future::join_all(wave.iter().map(|u| page::fetch(u)))).await;
        let Ok(fetched) = fetched else { break };
        for p in fetched.into_iter().flatten() {
            take(&p.html, &p.url, &mut queue, &mut seen);
            pages += 1;
        }
    }
    build(host, pages, found, names)
}

/// The mail domain a site's addresses point to: the site's own, or the one it
/// is a subdomain of (`shop.acme.com` writes from `acme.com`), or failing both
/// a company domain several of its addresses share.
fn mail_domain_of(host: &str, found: &[(String, String)]) -> String {
    let mut count: Vec<(String, usize)> = Vec::new();
    for (addr, _) in found {
        let Some(d) = addr.rsplit('@').next().filter(|d| !is_mail_provider(d)) else { continue };
        match count.iter_mut().find(|(k, _)| k == d) {
            Some((_, n)) => *n += 1,
            None => count.push((d.to_string(), 1)),
        }
    }
    let related = |d: &str| d == host || host.ends_with(&format!(".{d}")) || d.ends_with(&format!(".{host}"));
    if let Some((d, _)) = count.iter().filter(|(d, _)| related(d)).max_by_key(|(_, n)| *n) {
        return d.clone();
    }
    // A site on one domain whose people write from another (acme.io, @acme.com):
    // only when more than one address says so. One is as likely the web agency's.
    match count.iter().max_by_key(|(_, n)| *n) {
        Some((d, n)) if *n >= 2 => d.clone(),
        _ => host.to_string(),
    }
}

fn build(host: &str, pages: usize, found: Vec<(String, String)>, names: Vec<Name>) -> Site {
    let mail_domain = mail_domain_of(host, &found);
    let mut votes: Vec<(&'static str, usize, usize, bool)> = Vec::new(); // pattern, votes, addresses, proven
    let mut addresses = Vec::new();
    for (email, page) in found {
        let Some((local, domain)) = email.rsplit_once('@') else { continue };
        if domain != mail_domain {
            continue;
        }
        let shared = crate::require::email_kind(&email, "") == Some(crate::require::SHARED_EMAIL);
        let shown = if shared { None } else { classify(local, &names) };
        if let Some((p, how)) = shown {
            let weight = if how == Evidence::Named { 2 } else { 1 };
            // Both parts of a name in one address is proof on its own. One
            // word that happens to be a name on the site, or a shape, is not:
            // `grants@` beside "Grants Programme", `python-announce@`.
            let proof = how == Evidence::Named && !matches!(p, "first" | "last" | "fl");
            match votes.iter_mut().find(|(k, ..)| *k == p) {
                Some((_, v, n, proven)) => {
                    *v += weight;
                    *n += 1;
                    *proven |= proof;
                }
                None => votes.push((p, weight, 1, proof)),
            }
        }
        addresses.push(Published { email, page, pattern: shown.map(|(p, _)| p.to_string()).unwrap_or_default(), shared });
    }
    // A pattern is one that is proven, or that two addresses show.
    votes.retain(|(_, _, n, proven)| *proven || *n >= 2);
    for a in &mut addresses {
        if !votes.iter().any(|(p, ..)| *p == a.pattern) {
            a.pattern.clear();
        }
    }
    // Most votes first; a tie goes to the commoner pattern (the sort is stable
    // and `votes` is not in that order, so say it).
    votes.sort_by_key(|(p, v, ..)| (std::cmp::Reverse(*v), PATTERNS.iter().position(|q| q == p)));
    Site {
        host: host.to_string(),
        mail_domain,
        pages,
        addresses,
        patterns: votes.iter().map(|(p, _, n, _)| (p.to_string(), *n)).collect(),
        votes: votes.iter().map(|(p, v, ..)| (*p, *v)).collect(),
    }
}

/// [`read_site`], remembered for an hour in this process.
pub async fn read_site_cached(host: &str) -> Arc<Site> {
    static KEPT: OnceLock<Mutex<HashMap<String, (Instant, Arc<Site>)>>> = OnceLock::new();
    let kept = KEPT.get_or_init(Default::default);
    if let Some((at, site)) = kept.lock().ok().and_then(|k| k.get(host).cloned()) {
        if at.elapsed() < SITE_KEPT {
            return site;
        }
    }
    let site = Arc::new(read_site(host).await);
    if let Ok(mut k) = kept.lock() {
        k.retain(|_, (at, _)| at.elapsed() < SITE_KEPT);
        // A site that would not be read may be read the next time.
        if site.pages > 0 && k.len() < 500 {
            k.insert(host.to_string(), (Instant::now(), site.clone()));
        }
    }
    site
}

// ---- candidates ---------------------------------------------------------------

/// Where a candidate address came from.
pub const PUBLISHED: &str = "published";
pub const PATTERN: &str = "pattern";
pub const COMMON: &str = "common";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub email: String,
    pub pattern: &'static str,
    /// [`PUBLISHED`]: the site itself publishes this address and the name
    /// builds it. [`PATTERN`]: built from a pattern the site's addresses show.
    /// [`COMMON`]: built from a pattern companies commonly use, no evidence.
    pub source: &'static str,
}

/// The person's possible addresses at the site's mail domain, likeliest first.
pub fn candidates(site: &Site, name: &Name) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    let add = |pattern: &'static str, source: &'static str, out: &mut Vec<Candidate>| {
        let email = format!("{}@{}", render(pattern, name), site.mail_domain);
        if !out.iter().any(|c| c.email == email) {
            out.push(Candidate { email, pattern, source });
        }
    };
    // Theirs, published: an address on the site that their name builds. The
    // two-letter and one-name patterns are too loose to say whose it is.
    for p in PATTERNS {
        if matches!(p, "fl" | "first" | "last") {
            continue;
        }
        let local = render(p, name);
        if site.addresses.iter().any(|a| !a.shared && a.email.split('@').next().map(|l| l.split('+').next().unwrap_or("")) == Some(local.as_str())) {
            add(p, PUBLISHED, &mut out);
        }
    }
    for (p, _) in &site.votes {
        add(p, PATTERN, &mut out);
    }
    for p in PATTERNS {
        add(p, COMMON, &mut out);
    }
    out
}

// ---- NeverBounce ----------------------------------------------------------------

/// What NeverBounce says of one address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The mailbox exists.
    Valid,
    /// It does not (or is a throwaway).
    Invalid,
    /// The domain accepts mail for any name: no address there can be confirmed.
    Catchall,
    /// The mail server would not say.
    Unknown,
}

impl Verdict {
    pub fn word(self) -> &'static str {
        match self {
            Verdict::Valid => "valid",
            Verdict::Invalid => "invalid",
            Verdict::Catchall => "catchall",
            Verdict::Unknown => "unknown",
        }
    }
}

/// A stand-in for local testing (`HUNTWELL_NEVERBOUNCE_API_BASE`), honoured
/// only on a dev server.
fn base() -> String {
    crate::config::is_dev()
        .then(|| crate::config::get("HUNTWELL_NEVERBOUNCE_API_BASE"))
        .flatten()
        .map(|b| b.trim().trim_end_matches('/').to_string())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "https://api.neverbounce.com".into())
}

fn client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| reqwest::Client::builder().timeout(Duration::from_secs(15)).build().unwrap_or_default())
}

fn verdict_of(body: &Value) -> Result<Verdict> {
    let status = body.get("status").and_then(Value::as_str).unwrap_or("");
    if status != "success" {
        // Their status word only (`auth_failure`, `throttle_error`…): the
        // message beside it is theirs to word and may repeat what was sent.
        let word: String = status.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(40).collect();
        bail!("NeverBounce refused the check ({})", if word.is_empty() { "no status" } else { &word });
    }
    Ok(match body.get("result").and_then(Value::as_str).unwrap_or("") {
        "valid" => Verdict::Valid,
        "invalid" | "disposable" => Verdict::Invalid,
        "catchall" => Verdict::Catchall,
        "unknown" => Verdict::Unknown,
        other => bail!("NeverBounce answered with a result we do not know ({})", other.chars().filter(|c| c.is_ascii_alphanumeric()).take(20).collect::<String>()),
    })
}

/// Ask NeverBounce about one address. A paid request.
pub async fn check(email: &str) -> Result<Verdict> {
    let Some(key) = crate::config::get(KEY).filter(|k| !k.trim().is_empty()) else { bail!("{KEY} is not set") };
    // The key travels in the query, as their API takes it: an error is never
    // reported with its address.
    let reply = client()
        .get(format!("{}/v4.2/single/check", base()))
        .query(&[("key", key.trim()), ("email", email), ("timeout", "10")])
        .send()
        .await
        .map_err(|e| anyhow!("could not reach NeverBounce: {}", e.without_url()))?;
    let status = reply.status();
    if !status.is_success() {
        bail!("NeverBounce answered {}", status.as_u16());
    }
    let body: Value = reply.json().await.map_err(|e| anyhow!("could not read NeverBounce's answer: {}", e.without_url()))?;
    verdict_of(&body)
}

// ---- deciding -------------------------------------------------------------------

/// One address asked about, and what was said.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Tried {
    pub email: String,
    pub pattern: String,
    /// A [`Verdict::word`], or `error` when the check itself failed.
    pub verdict: String,
}

/// How an answer was arrived at, surest first.
pub const VERIFIED: &str = "verified";
/// The site publishes it beside their name, but its server would not confirm it.
pub const FOUND: &str = "found";
/// Built from the pattern the site's own addresses show; not confirmed.
pub const LIKELY: &str = "likely";
/// Built from the commonest pattern, with nothing from the site behind it.
pub const GUESS: &str = "guess";
pub const NONE: &str = "none";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Guess {
    /// Empty when there is nothing worth offering.
    pub email: String,
    pub confidence: &'static str,
    pub pattern: String,
    pub source: &'static str,
    /// Why it is not verified: `catchall`, `unanswered`, `check_failed`,
    /// `none_valid`, `no_mail_server`; empty when it is.
    pub reason: &'static str,
    /// Paid checks made.
    pub checks: i64,
    pub tried: Vec<Tried>,
    /// The best [`TOP`] addresses still possible, `email` first: the rest are
    /// what to try if it bounces. Never one that was ruled out.
    pub guesses: Vec<Ranked>,
}

/// How many addresses an answer offers.
pub const TOP: usize = 5;

/// One of an answer's offered addresses.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ranked {
    pub email: String,
    pub pattern: String,
    pub source: &'static str,
    /// A [`Verdict::word`], or `unchecked` when NeverBounce was not asked.
    pub verdict: String,
}

/// The candidates still possible, a confirmed one first, then in their own
/// order; at most [`TOP`].
fn ranked(candidates: &[Candidate], tried: &[Tried]) -> Vec<Ranked> {
    let said = |c: &Candidate| tried.iter().find(|t| t.email == c.email).map(|t| t.verdict.as_str()).filter(|v| *v != "error").unwrap_or("unchecked");
    let mut out: Vec<Ranked> = candidates
        .iter()
        .filter(|c| said(c) != Verdict::Invalid.word())
        .map(|c| Ranked { email: c.email.clone(), pattern: c.pattern.to_string(), source: c.source, verdict: said(c).to_string() })
        .collect();
    // Stable: a confirmed address leads, the rest keep their order.
    out.sort_by_key(|r| r.verdict != Verdict::Valid.word());
    out.truncate(TOP);
    out
}

impl Guess {
    pub fn nothing(reason: &'static str) -> Guess {
        Guess { email: String::new(), confidence: NONE, pattern: String::new(), source: "", reason, checks: 0, tried: Vec::new(), guesses: Vec::new() }
    }
}

/// Ask about `candidates` in order, at most `max`, until one is confirmed.
///
/// A catch-all domain ends the asking at once (every answer there is the same,
/// and each is paid for), as does a check that failed or two the server would
/// not answer: the best candidate not ruled out is then offered, unconfirmed.
/// When every candidate asked about was ruled out there is nothing to offer:
/// an address NeverBounce says does not exist is worse than none.
pub async fn decide<F, Fut>(candidates: &[Candidate], max: usize, within: Duration, mut check: F) -> Guess
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Verdict>>,
{
    let started = Instant::now();
    let mut tried: Vec<Tried> = Vec::new();
    let mut checks = 0i64;
    let mut ruled_out: Vec<&str> = Vec::new();
    let mut unanswered: Vec<&Candidate> = Vec::new();
    let mut stopped: &'static str = "";
    for c in candidates.iter().take(max) {
        if started.elapsed() >= within {
            stopped = "unanswered";
            break;
        }
        let said = check(c.email.clone()).await;
        let mut note = |verdict: &str| tried.push(Tried { email: c.email.clone(), pattern: c.pattern.to_string(), verdict: verdict.to_string() });
        match said {
            Err(e) => {
                tracing::warn!("email finder: {e:#}");
                note("error");
                stopped = "check_failed";
                break;
            }
            Ok(v) => {
                checks += 1;
                note(v.word());
                match v {
                    Verdict::Valid => {
                        let guesses = ranked(candidates, &tried);
                        return Guess { email: c.email.clone(), confidence: VERIFIED, pattern: c.pattern.to_string(), source: c.source, reason: "", checks, tried, guesses };
                    }
                    Verdict::Invalid => ruled_out.push(&c.email),
                    Verdict::Catchall => {
                        stopped = "catchall";
                        break;
                    }
                    Verdict::Unknown => {
                        unanswered.push(c);
                        if unanswered.len() >= 2 {
                            stopped = "unanswered";
                            break;
                        }
                    }
                }
            }
        }
    }
    // Asked about every candidate we were going to: only one the server would
    // not answer for is still possible.
    let best = if stopped.is_empty() {
        stopped = if unanswered.is_empty() { "none_valid" } else { "unanswered" };
        unanswered.first().copied()
    } else {
        candidates.iter().find(|c| !ruled_out.contains(&c.email.as_str()))
    };
    let mut guesses = ranked(candidates, &tried);
    // The answer leads its own list (one the server would not answer for can
    // sit behind addresses never asked about).
    if let Some(c) = best {
        if let Some(i) = guesses.iter().position(|r| r.email == c.email) {
            let own = guesses.remove(i);
            guesses.insert(0, own);
        }
    }
    match best {
        Some(c) => Guess {
            email: c.email.clone(),
            confidence: match c.source {
                PUBLISHED => FOUND,
                PATTERN => LIKELY,
                _ => GUESS,
            },
            pattern: c.pattern.to_string(),
            source: c.source,
            reason: stopped,
            checks,
            tried,
            guesses,
        },
        // Nothing asked about exists: what was never asked about is still
        // listed, as what it is.
        None => Guess { checks, tried, guesses, ..Guess::nothing(stopped) },
    }
}

// ---- price ----------------------------------------------------------------------

fn usd_per_1000(setting: &str, default: f64) -> f64 {
    crate::config::get(setting).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(default)
}

/// What a workspace pays for 1,000 checks (`HUNTWELL_EMAIL_CHECK_CHARGE_USD_PER_1000`,
/// default 10: a cent a check), charged as tokens at its own rate.
pub fn charge_usd_per_1000() -> f64 {
    usd_per_1000("HUNTWELL_EMAIL_CHECK_CHARGE_USD_PER_1000", 10.0)
}

/// What `checks` cost us, in µUSD (`HUNTWELL_NEVERBOUNCE_USD_PER_1000`, default
/// 8: NeverBounce's pay-as-you-go price, unverified).
pub fn fee_micros(checks: i64) -> i64 {
    (checks.max(0) as f64 * usd_per_1000("HUNTWELL_NEVERBOUNCE_USD_PER_1000", 8.0) * 1000.0).round() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(first: &str, last: &str) -> Name {
        Name { first: first.into(), last: last.into() }
    }

    fn site(host: &str, found: &[&str], people: &[(&str, &str)]) -> Site {
        build(host, 3, found.iter().map(|a| (a.to_string(), format!("https://{host}/team"))).collect(), people.iter().map(|(f, l)| name(f, l)).collect())
    }

    #[test]
    fn a_name_is_its_first_and_last_words() {
        assert_eq!(parse_name("Dr. Jane A. Doe Jr."), Some(name("jane", "doe")));
        assert_eq!(parse_name("Doe, Jane"), Some(name("jane", "doe")));
        assert_eq!(parse_name("José O'Brien-Smith (he/him)"), Some(name("jose", "obriensmith")));
        assert_eq!(parse_name("Jane Doe, PhD"), Some(name("jane", "doe")));
        assert_eq!(parse_name("Jane"), None);
        assert_eq!(parse_name("  "), None);
    }

    #[test]
    fn a_website_is_read_from_whatever_was_typed() {
        assert_eq!(host_of_input("https://www.Acme.com/about?x=1").as_deref(), Some("acme.com"));
        assert_eq!(host_of_input("acme.co.uk").as_deref(), Some("acme.co.uk"));
        assert_eq!(host_of_input("jane@acme.com").as_deref(), Some("acme.com"));
        for bad in ["localhost", "10.0.0.1", "acme", "http://[::1]/", "a b.com", "-x.com", ""] {
            assert_eq!(host_of_input(bad), None, "{bad}");
        }
        assert!(is_mail_provider("gmail.com") && !is_mail_provider("acme.com"));
    }

    #[test]
    fn the_pattern_comes_from_addresses_beside_the_names_that_build_them() {
        let s = site(
            "acme.com",
            &["info@acme.com", "jdoe@acme.com", "ssmith@acme.com", "pat.lee@acme.com", "kim.roe@acme.com", "someone@gmail.com", "x@agency.io"],
            &[("jane", "doe"), ("sam", "smith"), ("contact", "us")],
        );
        assert_eq!(s.mail_domain, "acme.com");
        assert_eq!(s.addresses.len(), 5, "only addresses at the company's domain");
        assert!(s.addresses[0].shared && s.addresses[0].pattern.is_empty());
        // Two named matches outvote two addresses that only have the shape.
        assert_eq!(s.patterns, vec![("flast".to_string(), 2), ("first.last".to_string(), 2)]);

        let c = candidates(&s, &name("robin", "hood"));
        assert_eq!(c[0], Candidate { email: "rhood@acme.com".into(), pattern: "flast", source: PATTERN });
        assert_eq!(c[1], Candidate { email: "robin.hood@acme.com".into(), pattern: "first.last", source: PATTERN });
        assert_eq!((c[2].email.as_str(), c[2].source), ("robin@acme.com", COMMON));
        assert_eq!(c.len(), PATTERNS.len(), "each address once");
    }

    #[test]
    fn one_address_that_only_looks_like_a_pattern_is_not_one() {
        // A mailing list, and a role word that is also a "name" on the site.
        let s = site("acme.org", &["acme-announce@acme.org", "grants@acme.org", "pat.lee@acme.org"], &[("grants", "programme")]);
        assert!(s.patterns.is_empty(), "{:?}", s.patterns);
        assert!(s.addresses.iter().all(|a| a.pattern.is_empty()));
        assert_eq!(candidates(&s, &name("jane", "doe"))[0].source, COMMON);
        // One address a whole name builds is proof by itself.
        let s = site("acme.org", &["jdoe@acme.org"], &[("jane", "doe")]);
        assert_eq!(s.patterns, vec![("flast".to_string(), 1)]);
    }

    #[test]
    fn their_own_published_address_comes_first() {
        let s = site("acme.com", &["jdoe@acme.com", "sam.smith@acme.com"], &[("sam", "smith")]);
        let c = candidates(&s, &name("jane", "doe"));
        assert_eq!(c[0], Candidate { email: "jdoe@acme.com".into(), pattern: "flast", source: PUBLISHED });
        assert_eq!((c[1].email.as_str(), c[1].source), ("jane.doe@acme.com", PATTERN));
    }

    #[test]
    fn the_mail_domain_follows_the_addresses() {
        assert_eq!(site("shop.acme.com", &["a.b@acme.com"], &[]).mail_domain, "acme.com");
        assert_eq!(site("acme.io", &["a.b@acme.com", "c.d@acme.com"], &[]).mail_domain, "acme.com");
        // One address elsewhere is as likely whoever built the site.
        assert_eq!(site("acme.io", &["hello@agency.com"], &[]).mail_domain, "acme.io");
        assert_eq!(site("acme.io", &["a@gmail.com", "b@gmail.com"], &[]).mail_domain, "acme.io");
    }

    #[test]
    fn names_on_a_page_are_pairs_of_capitalised_words() {
        let (mut out, mut seen) = (Vec::new(), BTreeSet::new());
        names_in("Our team: Jane Doe, CEO. Sam Q. Smith leads sales. reach José Núñez today. Jane Doe again.", &mut out, &mut seen);
        assert!(out.contains(&name("jane", "doe")) && out.contains(&name("sam", "smith")) && out.contains(&name("jose", "nunez")));
        assert_eq!(out.iter().filter(|n| **n == name("jane", "doe")).count(), 1);
    }

    #[test]
    fn people_pages_are_read_first_and_files_never() {
        let mut keys = vec!["acme.com/blog/a-long-post-about-things", "acme.com/pricing", "acme.com/our-team", "acme.com/contact"];
        keys.sort_by_key(|k| rank(k));
        assert_eq!(keys, vec!["acme.com/contact", "acme.com/our-team", "acme.com/pricing", "acme.com/blog/a-long-post-about-things"]);
        assert!(!worth_reading("acme.com/brochure.PDF") && !worth_reading("acme.com/wp-json/x") && worth_reading("acme.com/team"));
    }

    fn cands(emails: &[(&str, &'static str)]) -> Vec<Candidate> {
        emails.iter().map(|(e, s)| Candidate { email: e.to_string(), pattern: "first.last", source: s }).collect()
    }

    async fn run(c: &[Candidate], answers: &[(&str, Result<Verdict, ()>)]) -> Guess {
        let answers: Vec<(String, Result<Verdict, ()>)> = answers.iter().map(|(e, v)| (e.to_string(), *v)).collect();
        decide(c, MAX_CHECKS, Duration::from_secs(60), |email| {
            let said = answers.iter().find(|(e, _)| *e == email).map(|(_, v)| *v).unwrap_or(Ok(Verdict::Invalid));
            async move { said.map_err(|_| anyhow!("down")) }
        })
        .await
    }

    #[tokio::test]
    async fn the_first_confirmed_address_is_the_answer() {
        let c = cands(&[("a@x.com", PATTERN), ("b@x.com", COMMON), ("c@x.com", COMMON)]);
        let g = run(&c, &[("b@x.com", Ok(Verdict::Valid))]).await;
        assert_eq!((g.email.as_str(), g.confidence, g.reason, g.checks), ("b@x.com", VERIFIED, "", 2));
        assert_eq!(g.tried.iter().map(|t| t.verdict.as_str()).collect::<Vec<_>>(), vec!["invalid", "valid"]);
        // The list: the confirmed one, then what was never asked; never the one ruled out.
        assert_eq!(g.guesses.iter().map(|r| (r.email.as_str(), r.verdict.as_str())).collect::<Vec<_>>(), vec![("b@x.com", "valid"), ("c@x.com", "unchecked")]);
    }

    #[tokio::test]
    async fn a_catch_all_domain_is_asked_once_and_the_pattern_is_the_answer() {
        let c = cands(&[("a@x.com", PATTERN), ("b@x.com", COMMON)]);
        let g = run(&c, &[("a@x.com", Ok(Verdict::Catchall)), ("b@x.com", Ok(Verdict::Catchall))]).await;
        assert_eq!((g.email.as_str(), g.confidence, g.reason, g.checks), ("a@x.com", LIKELY, "catchall", 1));
        assert_eq!(g.guesses.iter().map(|r| (r.email.as_str(), r.verdict.as_str())).collect::<Vec<_>>(), vec![("a@x.com", "catchall"), ("b@x.com", "unchecked")]);
        // With nothing from the site behind it, it is called a guess.
        let g = run(&cands(&[("a@x.com", COMMON)]), &[("a@x.com", Ok(Verdict::Catchall))]).await;
        assert_eq!((g.confidence, g.source), (GUESS, COMMON));
        let g = run(&cands(&[("a@x.com", PUBLISHED)]), &[("a@x.com", Ok(Verdict::Catchall))]).await;
        assert_eq!(g.confidence, FOUND);
    }

    #[tokio::test]
    async fn an_address_that_does_not_exist_is_never_the_answer() {
        let c = cands(&[("a@x.com", PATTERN), ("b@x.com", COMMON)]);
        let g = run(&c, &[]).await;
        assert_eq!((g.email.as_str(), g.confidence, g.reason, g.checks), ("", NONE, "none_valid", 2));
        // The first was ruled out before the checks stopped working: the next
        // is offered, unconfirmed, and never the one known not to exist.
        let g = run(&c, &[("b@x.com", Err(()))]).await;
        assert_eq!((g.email.as_str(), g.confidence, g.reason, g.checks), ("b@x.com", GUESS, "check_failed", 1));
    }

    #[tokio::test]
    async fn a_server_that_will_not_say_is_asked_twice_at_most() {
        let c = cands(&[("a@x.com", PATTERN), ("b@x.com", COMMON), ("c@x.com", COMMON)]);
        let all = [("a@x.com", Ok(Verdict::Unknown)), ("b@x.com", Ok(Verdict::Unknown)), ("c@x.com", Ok(Verdict::Unknown))];
        let g = run(&c, &all).await;
        assert_eq!((g.email.as_str(), g.confidence, g.reason, g.checks), ("a@x.com", LIKELY, "unanswered", 2));
        // One unanswered among the ruled out: it is the only one still possible.
        let g = run(&c, &[("b@x.com", Ok(Verdict::Unknown))]).await;
        assert_eq!((g.email.as_str(), g.confidence, g.reason, g.checks), ("b@x.com", GUESS, "unanswered", 3));
        assert_eq!(g.guesses.len(), 1);
    }

    #[tokio::test]
    async fn an_answer_offers_five_addresses_at_most_its_own_first() {
        let site = site("acme.com", &[], &[]);
        let c = candidates(&site, &name("jane", "doe"));
        let g = run(&c, &[("jane.doe@acme.com", Ok(Verdict::Catchall))]).await;
        assert_eq!(g.guesses.len(), TOP);
        assert_eq!(g.guesses.iter().map(|r| r.email.as_str()).collect::<Vec<_>>(), vec!["jane.doe@acme.com", "jdoe@acme.com", "jane@acme.com", "janedoe@acme.com", "jane_doe@acme.com"]);
        // Six asked about and none exists: the headline is nothing, and the
        // list is what was never asked.
        let g = run(&c, &[]).await;
        assert_eq!((g.email.as_str(), g.confidence), ("", NONE));
        assert!(g.guesses.len() == TOP && g.guesses.iter().all(|r| r.verdict == "unchecked") && g.guesses[0].email == "doej@acme.com");
    }

    #[test]
    fn neverbounces_answer_is_read_and_its_refusals_carry_no_message() {
        let v = |s: &str| verdict_of(&serde_json::from_str::<Value>(s).unwrap());
        assert_eq!(v(r#"{"status":"success","result":"valid","flags":["has_dns"]}"#).unwrap(), Verdict::Valid);
        assert_eq!(v(r#"{"status":"success","result":"disposable"}"#).unwrap(), Verdict::Invalid);
        assert_eq!(v(r#"{"status":"success","result":"catchall"}"#).unwrap(), Verdict::Catchall);
        let e = v(r#"{"status":"auth_failure","message":"key abc123 is wrong"}"#).unwrap_err().to_string();
        assert!(e.contains("auth_failure") && !e.contains("abc123"));
        assert!(v(r#"{"status":"success","result":"maybe"}"#).is_err());
    }

    #[test]
    fn checks_have_a_price_and_a_cost() {
        assert_eq!(fee_micros(1), 8_000);
        assert_eq!(fee_micros(0), 0);
        assert_eq!(charge_usd_per_1000(), 10.0);
    }
}
