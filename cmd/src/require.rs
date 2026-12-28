//! What a result must have to be kept (`plan.require_contact`).
//!
//! A people search that comes back with names and no way to reach them reads
//! as money wasted. So a plan can say which contact details a result has to
//! carry — a work email, a personal email, a phone number, a LinkedIn
//! profile, an address — and a row without them is not stored. The agent is
//! told (`scrape_block`, `enrich_block`) so it looks where they are
//! published, but the rule is held here, in code, after enrich: the model's
//! word is not what keeps a row out.
//!
//! The two email ticks are alternatives, not both-at-once: a row is kept when
//! its address is of a ticked kind. Either way it must be a person's own — a
//! shared inbox (info@, sales@) or one the agent marked `generic` is neither.
//! Work or personal is told by the domain: a free-mail provider (gmail.com,
//! yahoo.com) is personal, anything else is work. With neither ticked, email
//! is not required at all, and shared inboxes and blanks come back.
//!
//! Ticking "personal email" also tells the agent that published personal
//! addresses are wanted, over a plan's standing "business contact info only"
//! line (`personal_block`); it is still found-only, never guessed.
//!
//! The address ticks work the same way: a business address and a home address
//! are alternatives. Unlike an email, nothing in an address says whose it is,
//! so which kind is wanted is the agent's instruction; code holds the kind
//! only where a table's column names it ("Home address", "Office address").
//!
//! The groups (email, phone, LinkedIn, address) must all be met — or, with
//! `any` in the stored value, just one of them.
//!
//! Fail open on what the plan cannot hold: a requirement for a detail the plan
//! has no column for is ignored rather than emptying every run.

use serde_json::Value;

use crate::artifact::FieldSpec;
use crate::prospect::Prospect;
use crate::store::{PlanKind, SourceConfig};

pub const WORK: &str = "work_email";
pub const PERSONAL: &str = "personal_email";
/// A team's or role's mailbox (info@, sales@). Never asked for by default:
/// ticked by someone for whom the business's inbox is reach enough — at a
/// one-person firm it is the owner's.
pub const SHARED_EMAIL: &str = "shared_email";
/// `email_status` for an address whose domain publishes nowhere to deliver
/// mail (`crate::deliverable`). Never counts as an email of any kind.
pub const UNDELIVERABLE: &str = "undeliverable";

/// Every detail that can be required, in the order they are shown.
pub const CHANNELS: &[&str] = &[WORK, PERSONAL, SHARED_EMAIL, "phone", "linkedin", WORK_ADDRESS, HOME_ADDRESS];

/// Where the business is: its office, shop or premises.
pub const WORK_ADDRESS: &str = "work_address";
/// Where the person lives, when that is published. Like the email ticks, the
/// two address ticks are alternatives: an address of a ticked kind is enough.
pub const HOME_ADDRESS: &str = "home_address";

/// In a stored value: any one of the ticked details is enough, instead of
/// every one of them ("email or address", not "email and address").
pub const ANY: &str = "any";

/// Whether a stored value asks for any one of its details rather than all.
pub fn any_of(raw: &str) -> bool {
    raw.split(',').any(|s| s.trim().eq_ignore_ascii_case(ANY))
}

/// A new plan before its draft has said what it collects; `run_draft`
/// replaces it with `default_for`.
pub const AUTO: &str = "auto";
/// Chosen, and nothing is required. Distinct from "" (a plan from before
/// this existed, which keeps everything too and is never defaulted).
pub const NONE: &str = "none";

/// The required details in a stored value. Unknown words, `auto`, `none` and
/// "" are nothing. `email` (the first day's single tick, any direct address)
/// reads as both kinds, and `address` (before there were two) as both of its.
pub fn parse(raw: &str) -> Vec<&'static str> {
    let asked: Vec<String> = raw.split(',').map(|s| s.trim().to_ascii_lowercase()).collect();
    let any_email = asked.iter().any(|a| a == "email");
    let any_address = asked.iter().any(|a| a == "address");
    CHANNELS
        .iter()
        .copied()
        .filter(|c| asked.iter().any(|a| a == c) || (any_email && (*c == WORK || *c == PERSONAL)) || (any_address && is_address_tick(c)))
        .collect()
}

/// A choice as it is stored.
pub fn normalize(asked: &[String]) -> String {
    let raw = asked.join(",");
    let list = parse(&raw);
    if list.is_empty() {
        NONE.to_string()
    } else if any_of(&raw) {
        format!("{ANY},{}", list.join(","))
    } else {
        list.join(",")
    }
}

/// Mailboxes that belong to a role or a team, not a person.
const SHARED: &[&str] = &[
    "info", "contact", "contactus", "contact-us", "hello", "hi", "hey", "sales", "support", "help", "admin", "administrator",
    "office", "enquiries", "enquiry", "inquiries", "inquiry", "press", "media", "pr", "marketing", "team", "mail", "email",
    "careers", "jobs", "recruiting", "hr", "billing", "accounts", "accounting", "finance", "service", "services",
    "customerservice", "customer-service", "customercare", "care", "noreply", "no-reply", "donotreply", "do-not-reply",
    "reception", "frontdesk", "front-desk", "bookings", "booking", "reservations", "general", "webmaster", "postmaster",
    "orders", "order", "feedback", "newsletter", "news", "events", "partnerships", "partners", "legal", "privacy", "abuse",
    "security", "it", "main", "welcome", "ask", "connect", "business", "bizdev", "membership", "members", "staff", "all",
];

/// Providers anyone can open a mailbox with: an address there is a person's
/// own, not their employer's. Names before the first dot, so every country's
/// yahoo/outlook/gmx is covered, then whole domains.
const FREE_MAIL_NAMES: &[&str] = &["gmail", "googlemail", "yahoo", "ymail", "rocketmail", "hotmail", "outlook", "live", "msn", "icloud", "aol", "protonmail", "proton", "gmx", "yandex", "zoho", "fastmail", "tutanota", "hushmail"];
const FREE_MAIL_DOMAINS: &[&str] = &[
    "me.com", "mac.com", "pm.me", "mail.com", "email.com", "hey.com", "tuta.io", "duck.com", "comcast.net", "verizon.net", "att.net",
    "sbcglobal.net", "bellsouth.net", "cox.net", "charter.net", "earthlink.net", "optonline.net", "frontier.com", "windstream.net",
    "btinternet.com", "sky.com", "web.de", "t-online.de", "orange.fr", "free.fr", "wanadoo.fr", "libero.it", "qq.com", "163.com",
    "126.com", "naver.com", "mail.ru", "shaw.ca", "rogers.com", "bigpond.com",
];

/// Whose address this is: `WORK` or `PERSONAL` when it is a person's own,
/// `SHARED_EMAIL` for a team's inbox (by its name, or marked generic), and
/// `None` when it is no address at all or one that cannot receive mail.
pub fn email_kind(addr: &str, status: &str) -> Option<&'static str> {
    if status.trim().eq_ignore_ascii_case(UNDELIVERABLE) {
        return None;
    }
    let found = crate::outreach::find_email(addr)?.to_ascii_lowercase();
    let (local, domain) = found.split_once('@')?;
    let local = local.split('+').next().unwrap_or("");
    if SHARED.contains(&local) || status.trim().eq_ignore_ascii_case("generic") {
        return Some(SHARED_EMAIL);
    }
    let name = domain.split('.').next().unwrap_or("");
    Some(if FREE_MAIL_NAMES.contains(&name) || FREE_MAIL_DOMAINS.contains(&domain) { PERSONAL } else { WORK })
}

/// Whether a plan's results are people in their own right, not one contact per
/// company: it asks for something only a person has (their own mailbox, their
/// home). Two people at one company are then two results.
pub fn per_person(sc: &SourceConfig) -> bool {
    let asked = asked(sc);
    personal_only(&asked) || (asked.contains(&HOME_ADDRESS) && !asked.contains(&WORK_ADDRESS))
}

/// A personal email is the one that counts: ticked, and a work address is not
/// accepted in its place. (Both ticked is "either kind", the default, and is
/// searched for the usual way.)
fn personal_only(asked: &[&'static str]) -> bool {
    asked.contains(&PERSONAL) && !asked.contains(&WORK)
}

/// [`personal_only`] for a plan.
pub fn personal_only_plan(sc: &SourceConfig) -> bool {
    personal_only(&asked(sc))
}

/// Whether a new plan is being drafted for personal emails: the must-haves
/// chosen with the prompt say so, or nothing was chosen and the brief does.
pub fn drafts_for_personal(require: &str, brief: &str) -> bool {
    let raw = require.trim();
    if raw.is_empty() || raw == AUTO {
        return brief_names(brief) == (true, false);
    }
    personal_only(&parse(raw))
}

/// Whether a brief names a personal email, and a work one.
fn brief_names(brief: &str) -> (bool, bool) {
    let b = brief.to_ascii_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| b.contains(w));
    (
        says(&["personal email", "personal e-mail", "private email", "gmail"]),
        says(&["work email", "work e-mail", "business email", "company email", "corporate email"]),
    )
}

/// For the plan drafter, when personal emails are what is wanted: a plan
/// written the usual way goes to company sites, where work addresses live.
pub const PERSONAL_DRAFT_GUIDE: &str = r#"PERSONAL EMAILS — the user wants people's personal email addresses (Gmail,
Yahoo, Outlook, iCloud and the like), not work ones. Author ScrapePrompt and
EnrichPrompt for that:
  - Sources: where people publish their own address — personal sites and
    portfolios, member directories, licence registers, association and club
    rosters, speaker, vendor and exhibitor lists, author and contributor bios,
    public profiles, PDFs of rosters, minutes and newsletters. Company team
    pages carry work addresses: a last resort.
  - Queries: pair the kind of person with "gmail.com", "yahoo.com" or
    "outlook.com" in quotes, plus the place or profession (add filetype:pdf for
    rosters). For a named person: their name in quotes with the same.
  - Favour people who work for themselves (freelancers, consultants, agents,
    solo practitioners, authors, artists, trades): they publish a personal
    address. Employees of large organisations rarely do.
  - One row per person: several people at one company are separate rows, each
    with their own name and, where they have one, their own page.
  - The email field is the personal address. A work address is not what is
    wanted. Leave out any "business contact info only" line for email.
  - Found-only still holds: never guess or construct an address.
"#;

/// How likely a person is to publish an address of their own, read off what
/// the search returned: they have a site and it, or their business, carries
/// their name. Those are looked up first when a personal email is wanted.
pub fn publishes_own(p: &Prospect) -> bool {
    let slug = name_slug(&p.name);
    let Some(last) = slug.rsplit('-').next().filter(|w| w.len() >= 3) else { return false };
    let squash = |v: &str| v.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    (!p.website.trim().is_empty() && squash(&p.website).contains(last)) || squash(&p.company).contains(last)
}

/// A key that is a mail provider's domain ("gmail.com") names no company:
/// everyone with a mailbox there would share it.
pub fn is_free_mail_domain(key: &str) -> bool {
    let key = key.trim().to_ascii_lowercase();
    let key = key.trim_start_matches("www.");
    let Some((name, rest)) = key.split_once('.') else { return false };
    !rest.is_empty() && !key.contains(['/', ' ', '@']) && (FREE_MAIL_NAMES.contains(&name) || FREE_MAIL_DOMAINS.contains(&key))
}

const NAME_NOISE: &[&str] = &[
    "dr", "mr", "mrs", "ms", "miss", "mx", "prof", "professor", "sir", "jr", "sr", "ii", "iii", "iv", "md", "dds", "dmd", "do", "phd", "cpa",
    "esq", "rn", "mba", "pe",
];

/// A person's name as part of a key: lowercase words, without titles, letters
/// after the name or initials, so "Dr. Jane A. Doe, DDS" and "Jane Doe" agree.
pub fn name_slug(name: &str) -> String {
    name.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 1 && !NAME_NOISE.contains(w))
        .collect::<Vec<_>>()
        .join("-")
}

/// Whether two names read as the same person (see [`name_slug`]).
pub fn same_person(a: &str, b: &str) -> bool {
    let (a, b) = (name_slug(a), name_slug(b));
    !a.is_empty() && a == b
}

/// The key a person is stored under. A plan's key usually names a company
/// (`company_domain`), which is right for one contact per company and wrong
/// when the people are the results, or when the "company" is a mail provider:
/// the second person at the same key would overwrite the first. There the
/// person's name is added. Unchanged when the name is not known yet, or the
/// key already carries it (an individual plan's `person_key`).
pub fn person_key(sc: &SourceConfig, key: &str, name: &str) -> String {
    let slug = name_slug(name);
    // A LinkedIn profile is one person's already.
    if key.starts_with(crate::prospect::LINKEDIN_KEY_PREFIX) {
        return key.to_string();
    }
    if slug.is_empty() || !(per_person(sc) || is_free_mail_domain(key)) || key.to_lowercase().contains(&slug) {
        return key.to_string();
    }
    format!("{key}~{slug}")
}

fn is_phone(v: &str) -> bool {
    v.chars().filter(|c| c.is_ascii_digit()).count() >= 7
}

fn is_linkedin(v: &str) -> bool {
    v.to_ascii_lowercase().contains("linkedin.com/")
}

/// Something that reads as a place, not a way of saying there is none.
fn is_address(v: &str) -> bool {
    let t = v.trim().to_ascii_lowercase();
    t.len() >= 4 && !matches!(t.as_str(), "none" | "unknown" | "not found" | "not available" | "not listed" | "null")
}

/// Which detail a column holds, by its name: `email` (either kind), `phone`,
/// `linkedin`, `address`.
fn column_holds(f: &FieldSpec) -> Option<&'static str> {
    let label = if f.label.trim().is_empty() { &f.key } else { &f.label };
    let l = label.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| l.contains(w));
    if has(&["email", "e-mail"]) {
        Some("email")
    } else if has(&["linkedin"]) {
        Some("linkedin")
    } else if has(&["phone", "mobile", "telephone"]) {
        Some("phone")
    } else if has(&["address"]) && !has(&["web", "ip "]) {
        Some("address")
    } else {
        None
    }
}

/// What a tick is held in: the email ticks read the email field, the address
/// ticks the address.
fn held_as(channel: &str) -> &str {
    if is_email_tick(channel) {
        "email"
    } else if is_address_tick(channel) {
        "address"
    } else {
        channel
    }
}

fn is_address_tick(channel: &str) -> bool {
    channel == WORK_ADDRESS || channel == HOME_ADDRESS
}

/// Which kind of address a custom column is for, by its name: a "Home
/// address" column is never a business's, an "Office address" never a home.
/// A plain "Address" is `None` — it can be either.
fn address_column_kind(f: &FieldSpec) -> Option<&'static str> {
    let label = if f.label.trim().is_empty() { &f.key } else { &f.label };
    let l = label.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| l.contains(w));
    if has(&["home", "personal", "residential", "residence"]) {
        Some(HOME_ADDRESS)
    } else if has(&["business", "office", "work", "company", "headquarter", "hq", "store", "shop", "practice"]) {
        Some(WORK_ADDRESS)
    } else {
        None
    }
}

fn is_email_tick(channel: &str) -> bool {
    channel == WORK || channel == PERSONAL || channel == SHARED_EMAIL
}

/// A person's own address, of either kind.
fn is_own(kind: Option<&str>) -> bool {
    matches!(kind, Some(WORK) | Some(PERSONAL))
}

/// The details this plan can hold at all: what can be asked of it.
pub fn collects(sc: &SourceConfig) -> Vec<&'static str> {
    let holds: Vec<&str> = match sc.kind_of() {
        PlanKind::Prospects => [
            ("email", &sc.email_tmpl),
            ("phone", &sc.phone_tmpl),
            ("linkedin", &sc.linkedin_tmpl),
            ("address", &sc.location_tmpl),
        ]
        .iter()
        .filter(|(_, t)| !t.trim().is_empty())
        .map(|(c, _)| *c)
        .collect(),
        PlanKind::Artifacts => crate::artifact::parse_schema(&sc.fields_schema_json).iter().filter_map(column_holds).collect(),
        _ => Vec::new(),
    };
    CHANNELS.iter().copied().filter(|c| holds.contains(&held_as(c))).collect()
}

/// What a new plan requires before anyone has chosen, when it collects
/// emails: the person's own address of either kind, the one kind the brief
/// names when it names one — and nothing when the brief waves email off.
pub fn default_for(sc: &SourceConfig, brief: &str) -> String {
    let b = brief.to_ascii_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| b.contains(w));
    let waived = says(&["without email", "no email", "email optional", "emails optional", "email is optional", "emails are optional", "email if available", "emails if available"]);
    if waived || !collects(sc).contains(&WORK) {
        return NONE.to_string();
    }
    let (personal, work) = brief_names(brief);
    // Unnamed, either kind: plenty of people run a business from a Gmail
    // address, and "work only" turned every one of them away.
    match (personal, work) {
        (true, false) => PERSONAL.to_string(),
        (false, true) => WORK.to_string(),
        _ => format!("{WORK},{PERSONAL}"),
    }
}

/// What is asked of this plan and that it can hold.
fn asked(sc: &SourceConfig) -> Vec<&'static str> {
    let held = collects(sc);
    parse(&sc.require_contact).into_iter().filter(|c| held.contains(c)).collect()
}

/// Why an address does not meet the email ticks, or `None` when one of
/// `found` does (or no email tick is on). `found` is (address, status).
fn email_missing(asked: &[&'static str], found: &[(String, String)]) -> Option<String> {
    let kinds: Vec<&str> = asked.iter().copied().filter(|c| is_email_tick(c)).collect();
    if kinds.is_empty() {
        return None;
    }
    let got: Vec<(&str, &str, Option<&'static str>)> =
        found.iter().filter(|(a, _)| !a.trim().is_empty()).map(|(a, s)| (a.trim(), s.trim(), email_kind(a, s))).collect();
    if got.iter().any(|(_, _, k)| k.is_some_and(|k| kinds.contains(&k))) {
        return None;
    }
    let own: Vec<&str> = kinds.iter().copied().filter(|k| *k != SHARED_EMAIL).collect();
    let want = match own.as_slice() {
        [k] if *k == WORK => "work email",
        [k] if *k == PERSONAL => "personal email",
        [] => "shared inbox",
        _ => "direct email",
    };
    Some(match got.first() {
        None if kinds.contains(&SHARED_EMAIL) => "no email".to_string(),
        None => format!("no {want}"),
        Some((a, s, _)) if s.eq_ignore_ascii_case(UNDELIVERABLE) => format!("{a} cannot receive mail"),
        Some((a, _, None)) => format!("{a} is not an email address"),
        Some((a, _, Some(k))) if *k == SHARED_EMAIL => format!("{a} is a shared inbox, not a {want}"),
        Some((a, _, Some(k))) => format!("{a} is a {} address, not a {want}", if *k == WORK { "work" } else { "personal" }),
    })
}

/// What a row holds, as far as the must-haves go.
struct Held<'a> {
    emails: &'a [(String, String)],
    phone: bool,
    linkedin: bool,
    /// Whether an address that can be of this kind is there.
    address: &'a dyn Fn(&str) -> bool,
}

/// Why a row is not kept, or `None` when it is. The ticks fall into groups
/// (email, phone, LinkedIn, address); the ticks inside the email and the
/// address group are alternatives. Every group must be met, or with `any`
/// just one of them.
fn missing(asked: &[&'static str], any: bool, held: &Held) -> Option<String> {
    let mut groups = 0usize;
    let mut failed: Vec<String> = Vec::new();
    if asked.iter().any(|c| is_email_tick(c)) {
        groups += 1;
        failed.extend(email_missing(asked, held.emails));
    }
    if asked.contains(&"phone") {
        groups += 1;
        if !held.phone {
            failed.push("no phone number".into());
        }
    }
    if asked.contains(&"linkedin") {
        groups += 1;
        if !held.linkedin {
            failed.push("no LinkedIn profile".into());
        }
    }
    let places: Vec<&str> = asked.iter().copied().filter(|c| is_address_tick(c)).collect();
    if !places.is_empty() {
        groups += 1;
        if !places.iter().any(|k| (held.address)(k)) {
            failed.push(
                match places.as_slice() {
                    [k] if *k == WORK_ADDRESS => "no business address",
                    [k] if *k == HOME_ADDRESS => "no home address",
                    _ => "no address",
                }
                .into(),
            );
        }
    }
    if any {
        // One met group is enough.
        (groups > 0 && failed.len() == groups).then(|| failed.join(", "))
    } else {
        failed.into_iter().next()
    }
}

/// Why this person is not kept, or `None` when they are.
pub fn missing_prospect(sc: &SourceConfig, p: &Prospect) -> Option<String> {
    // A person has one address field, and nothing in it says whose it is:
    // which kind to put there is the agent's instruction (`list`).
    let here = is_address(&p.location);
    missing(
        &asked(sc),
        any_of(&sc.require_contact),
        &Held { emails: &[(p.email.clone(), p.email_status.clone())], phone: is_phone(&p.phone), linkedin: is_linkedin(&p.linkedin), address: &|_| here },
    )
}

/// The same for a custom-columns row: a detail is there when any column named
/// for it holds one.
///
/// `dead` is the mail domains found unable to receive (`email_domains`,
/// `crate::deliverable`); an address at one counts for nothing.
pub fn missing_artifact(sc: &SourceConfig, fields: &Value, schema: &[FieldSpec], dead: &[String]) -> Option<String> {
    let value = |f: &FieldSpec| -> String {
        match fields.get(&f.key) {
            Some(Value::String(v)) => v.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    };
    let values = |holds: &str| -> Vec<String> { schema.iter().filter(|f| column_holds(f) == Some(holds)).map(value).collect() };
    let emails: Vec<(String, String)> = values("email")
        .into_iter()
        .map(|v| {
            let gone = crate::deliverable::domain_of(&v).is_some_and(|d| dead.contains(&d));
            (v, if gone { UNDELIVERABLE.to_string() } else { String::new() })
        })
        .collect();
    // A column named for one kind of address never counts as the other.
    let address = |kind: &str| {
        schema
            .iter()
            .filter(|f| column_holds(f) == Some("address"))
            .any(|f| address_column_kind(f).map_or(true, |k| k == kind) && is_address(&value(f)))
    };
    missing(
        &asked(sc),
        any_of(&sc.require_contact),
        &Held {
            emails: &emails,
            phone: values("phone").iter().any(|v| is_phone(v)),
            linkedin: values("linkedin").iter().any(|v| is_linkedin(v)),
            address: &address,
        },
    )
}

/// What a custom-columns row holds in its email columns.
pub fn email_values(fields: &Value, schema: &[FieldSpec]) -> Vec<String> {
    schema
        .iter()
        .filter(|f| column_holds(f) == Some("email"))
        .filter_map(|f| fields.get(&f.key).and_then(Value::as_str))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect()
}

/// The must-haves in words, for the agent.
fn list(asked: &[&'static str], any: bool) -> String {
    let (work, personal, shared) = (asked.contains(&WORK), asked.contains(&PERSONAL), asked.contains(&SHARED_EMAIL));
    let mut out: Vec<&str> = Vec::new();
    match (work, personal, shared) {
        (true, true, false) => out.push("the person's own email address (work or personal)"),
        (true, false, false) => out.push("the person's own work email (at their company's domain — not Gmail, Yahoo or another free-mail provider)"),
        (false, true, false) => out.push("the person's personal email (Gmail, Yahoo, Outlook, iCloud or the like — not their company address)"),
        (true, true, true) => out.push("an email address: the person's own (work or personal) when it is published, else the business's shared inbox (info@, contact@)"),
        (true, false, true) => out.push("an email address: the person's own work email when it is published, else the business's shared inbox (info@, contact@)"),
        (false, true, true) => out.push("an email address: the person's personal email when it is published, else the business's shared inbox (info@, contact@)"),
        (false, false, true) => out.push("an email address for the business (a shared inbox such as info@ or contact@ is what is wanted)"),
        _ => {}
    }
    for c in asked {
        match *c {
            "phone" => out.push("a phone number"),
            "linkedin" => out.push("a LinkedIn profile"),
            _ => {}
        }
    }
    match (asked.contains(&WORK_ADDRESS), asked.contains(&HOME_ADDRESS)) {
        (true, true) => out.push("a street or mailing address (the business's or the person's own)"),
        (true, false) => out.push("the business's address (its office, shop or premises — not anyone's home)"),
        (false, true) => out.push("the person's home address, where they have published it (not their employer's office)"),
        _ => {}
    }
    if any && out.len() > 1 {
        format!("at least one of these (any one is enough) — {}", out.join("; OR "))
    } else {
        out.join("; ")
    }
}

/// When a personal email is wanted: said outright, because a plan's own
/// prompts tell the agent to keep to business details.
fn personal_block(asked: &[&'static str], lookup: bool) -> String {
    let how = match (personal_only(asked), lookup) {
        (false, _) => "",
        (true, false) => PERSONAL_SEARCH,
        (true, true) => PERSONAL_LOOKUP,
    };
    format!("{}{how}", personal_wanted(asked))
}

/// Finding people with a personal address: it is published by the person, not
/// their employer, so the search goes where people list themselves.
const PERSONAL_SEARCH: &str = "HOW TO FIND PERSONAL ADDRESSES — only a personal address counts here; a work\naddress does not.\n  - Search for the address itself: the kind of person wanted with \"gmail.com\",\n    \"yahoo.com\", \"outlook.com\", \"hotmail.com\" or \"icloud.com\" in quotes, plus\n    the place or profession. For a named person: \"Jane Doe\" \"gmail.com\".\n  - Search for lists that print them: member directories, licence registers,\n    association and club rosters, speaker, vendor and exhibitor lists, author\n    bios, and PDFs of rosters and minutes (add filetype:pdf).\n  - Prefer people who work for themselves (freelancers, consultants, agents,\n    solo practitioners, authors, artists, trades): they publish a personal\n    address. Employees of large organisations rarely do.\n  - Give a person's own site or profile as their page when they have one.\n  Company team pages mostly carry work addresses: a last resort.\n";

/// Looking one person's personal address up.
const PERSONAL_LOOKUP: &str = "HOW TO FIND IT — only a personal address counts; a work address does not meet\nthis. In this order:\n  1. Search their name in quotes with \"gmail.com\", then \"yahoo.com\",\n     \"outlook.com\", \"hotmail.com\", \"icloud.com\" — adding their city, profession\n     or company when the name is common.\n  2. Their own site, portfolio, link-in-bio page and public profiles: the\n     contact or about page.\n  3. Directories, registers, rosters and PDFs that list them.\n  Take an address only when it is plainly theirs: their name is in it, or it is\n  printed beside their name.\n";

fn personal_wanted(asked: &[&'static str]) -> &'static str {
    if asked.contains(&PERSONAL) {
        "PERSONAL EMAIL WANTED — the user asked for it. This replaces any \"business\ncontact info only\" or \"never a personal address\" line above, for email:\nreturn the person's personal address when it is published (their own site,\nbio, portfolio, public profile, directory listing).\n"
    } else {
        ""
    }
}

/// When the people are the results ([`per_person`]): a plan's own prompt is
/// usually written around one contact per company.
fn people_block(sc: &SourceConfig) -> &'static str {
    if per_person(sc) && !sc.is_artifacts() {
        "EACH PERSON IS A RESULT — list every person who fits, with their own name,\nincluding several at the same company. This replaces any \"one contact per\ncompany\" line above, and a company listed as already stored may still have\nother people who fit.\n"
    } else {
        ""
    }
}

/// The same for a home address.
fn home_block(asked: &[&'static str]) -> &'static str {
    if asked.contains(&HOME_ADDRESS) {
        "HOME ADDRESS WANTED — the user asked for it. This replaces any \"business\ncontact info only\" line above, for the address: return the person's home\naddress when they or a public listing publish it. Never work one out from\nother details.\n"
    } else {
        ""
    }
}

fn shared_note(asked: &[&'static str]) -> &'static str {
    if asked.contains(&SHARED_EMAIL) {
        ""
    } else if asked.contains(&WORK) || asked.contains(&PERSONAL) {
        "A shared inbox (info@, contact@, sales@) does not count as the person's email.\n"
    } else {
        ""
    }
}

/// For the search: look where these are published.
pub fn scrape_block(sc: &SourceConfig) -> String {
    let asked = asked(sc);
    if asked.is_empty() {
        return String::new();
    }
    format!(
        "\n\nMUST-HAVE — a result is only kept if it ends up with: {}.\n{}{}{}{}Favour sources that publish these details (team and staff pages,\ndirectories, bios, author pages) and people for whom they can be found; skip\npeople for whom they clearly cannot. Never guess or construct one.\n",
        list(&asked, any_of(&sc.require_contact)),
        shared_note(&asked),
        personal_block(&asked, false),
        home_block(&asked),
        people_block(sc),
    )
}

/// For enrich: finding these is the point of the step.
pub fn enrich_block(sc: &SourceConfig) -> String {
    let asked = asked(sc);
    if asked.is_empty() {
        return String::new();
    }
    format!(
        "\n\nMUST-HAVE — this result is discarded unless you find: {}.\n{}{}{}Finding it is the priority of this step: check the person's own page, the\nteam/staff/contact pages and public professional directories before giving\nup. The found-only rule still holds: never guess, infer or construct one —\nleave it empty if it is not published.\n",
        list(&asked, any_of(&sc.require_contact)),
        shared_note(&asked),
        personal_block(&asked, true),
        home_block(&asked),
    )
}

/// The plan collects an email and this person has none of their own yet.
pub fn wants_email_prospect(sc: &SourceConfig, p: &Prospect) -> bool {
    let kind = email_kind(&p.email, &p.email_status);
    // Where only a personal address counts, a work one is not the answer yet.
    let have = if personal_only_plan(sc) { kind == Some(PERSONAL) } else { is_own(kind) };
    collects(sc).contains(&WORK) && !have
}

/// The same for a custom-columns row.
pub fn wants_email_artifact(sc: &SourceConfig, fields: &Value, schema: &[FieldSpec]) -> bool {
    collects(sc).contains(&WORK)
        && !schema
            .iter()
            .filter(|f| column_holds(f) == Some("email"))
            .any(|f| fields.get(&f.key).and_then(Value::as_str).is_some_and(|v| is_own(email_kind(v, ""))))
}

/// How many candidates to gather for each result still wanted, when a
/// must-have is on. Most people do not publish the detail asked for, so a run
/// that gathers only as many as its target keeps a fraction of it; this many
/// are gathered instead and looked up in order until the target is met.
pub const GATHER_PER_RESULT: i64 = 3;

/// Whether this plan turns rows away at all.
pub fn active(sc: &SourceConfig) -> bool {
    !asked(sc).is_empty()
}

/// How many candidates to gather when `remaining` results are still wanted.
pub fn gather(sc: &SourceConfig, remaining: i64) -> i64 {
    if personal_only_plan(sc) {
        remaining.saturating_mul(GATHER_PERSONAL)
    } else if active(sc) {
        remaining.saturating_mul(GATHER_PER_RESULT)
    } else {
        remaining
    }
}

/// The same when only a personal email counts: fewer people publish one.
pub const GATHER_PERSONAL: i64 = 5;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn people(require: &str) -> SourceConfig {
        SourceConfig {
            kind: "prospects".into(),
            email_tmpl: "{{.contact_email}}".into(),
            phone_tmpl: "{{.contact_phone}}".into(),
            linkedin_tmpl: "{{.contact_linkedin}}".into(),
            require_contact: require.into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_address_is_work_personal_or_nobodys() {
        assert_eq!(email_kind("jane.doe@acme.com", "verified"), Some(WORK));
        assert_eq!(email_kind("Jane <jane@acme.co.uk>", ""), Some(WORK));
        assert_eq!(email_kind("jane.doe@gmail.com", ""), Some(PERSONAL));
        assert_eq!(email_kind("jane@yahoo.co.uk", ""), Some(PERSONAL));
        assert_eq!(email_kind("jane@me.com", ""), Some(PERSONAL));
        assert_eq!(email_kind("info@acme.com", ""), Some(SHARED_EMAIL));
        assert_eq!(email_kind("Sales+west@acme.com", ""), Some(SHARED_EMAIL));
        assert_eq!(email_kind("jane@acme.com", "generic"), Some(SHARED_EMAIL));
        assert_eq!(email_kind("jane@acme.com", UNDELIVERABLE), None);
        assert_eq!(email_kind("", ""), None);
        assert_eq!(email_kind("not an address", ""), None);
    }

    #[test]
    fn the_email_ticks_are_the_kinds_that_are_accepted() {
        let mut p = Prospect { name: "Jane".into(), ..Default::default() };
        assert_eq!(missing_prospect(&people(WORK), &p).as_deref(), Some("no work email"));
        p.email = "info@acme.com".into();
        assert!(missing_prospect(&people(WORK), &p).unwrap().contains("shared inbox"));
        p.email = "jane@gmail.com".into();
        assert!(missing_prospect(&people(WORK), &p).unwrap().contains("personal address, not a work email"));
        assert_eq!(missing_prospect(&people(PERSONAL), &p), None);
        assert_eq!(missing_prospect(&people("work_email,personal_email"), &p), None);
        p.email = "jane@acme.com".into();
        assert_eq!(missing_prospect(&people(WORK), &p), None);
        assert!(missing_prospect(&people(PERSONAL), &p).unwrap().contains("work address, not a personal email"));
        let both = people("work_email,phone");
        assert_eq!(missing_prospect(&both, &p).as_deref(), Some("no phone number"));
        p.phone = "+1 (503) 555-0100".into();
        assert_eq!(missing_prospect(&both, &p), None);
    }

    #[test]
    fn no_email_tick_lets_shared_inboxes_and_blanks_back() {
        let mut p = Prospect::default();
        for raw in ["", "none", "auto", "fax", "linkedin"] {
            p.linkedin = "https://www.linkedin.com/in/jane".into();
            assert_eq!(missing_prospect(&people(raw), &p), None, "{raw}");
            p.email = "info@acme.com".into();
            assert_eq!(missing_prospect(&people(raw), &p), None, "{raw}");
            p.email.clear();
        }
    }

    #[test]
    fn the_first_days_single_email_tick_reads_as_either_kind() {
        assert_eq!(parse("email,phone"), vec![WORK, PERSONAL, "phone"]);
    }

    #[test]
    fn a_detail_the_plan_cannot_hold_is_not_demanded() {
        // No address template: requiring one would empty every run.
        let sc = people("address");
        assert_eq!(missing_prospect(&sc, &Prospect::default()), None);
        assert_eq!(missing_prospect(&people(WORK_ADDRESS), &Prospect::default()), None);
    }

    #[test]
    fn custom_columns_are_read_by_name() {
        let cols = vec![
            crate::artifact::ColumnRequest { name: "Owner".into(), prompt: String::new() },
            crate::artifact::ColumnRequest { name: "Owner email".into(), prompt: String::new() },
        ];
        let schema = crate::artifact::columns_to_schema(&cols);
        let sc = SourceConfig {
            kind: "artifacts".into(),
            fields_schema_json: serde_json::to_string(&schema).unwrap(),
            require_contact: "work_email,phone".into(),
            ..Default::default()
        };
        assert_eq!(collects(&sc), vec![WORK, PERSONAL, SHARED_EMAIL]);
        let key = schema.iter().find(|f| f.label == "Owner email").unwrap().key.clone();
        assert!(missing_artifact(&sc, &json!({ &key: "hello@shop.com" }), &schema, &[]).unwrap().contains("shared inbox"));
        // The phone is asked for but the table has no phone column.
        assert_eq!(missing_artifact(&sc, &json!({ &key: "sam@shop.com" }), &schema, &[]), None);
    }

    #[test]
    fn a_new_people_search_asks_for_the_email_its_brief_implies() {
        let sc = people(AUTO);
        assert_eq!(default_for(&sc, "hotel GMs on the Oregon coast"), "work_email,personal_email");
        assert_eq!(default_for(&sc, "hotel GMs with a work email"), WORK);
        assert_eq!(default_for(&sc, "hotel GMs, email optional"), NONE);
        assert_eq!(default_for(&sc, "indie authors with a personal email"), PERSONAL);
        assert_eq!(default_for(&sc, "founders, work email or personal email"), "work_email,personal_email");
        let private = SourceConfig { plan_type: "individual".into(), ..people(AUTO) };
        assert_eq!(default_for(&private, "retired teachers in Ohio"), "work_email,personal_email");
        let table = SourceConfig { kind: "artifacts".into(), ..Default::default() };
        assert_eq!(default_for(&table, "used Land Cruisers in Texas"), NONE);
    }

    #[test]
    fn a_shared_inbox_counts_only_when_it_is_ticked() {
        let mut p = Prospect { name: "Jane".into(), email: "info@acme.com".into(), ..Default::default() };
        assert!(missing_prospect(&people(WORK), &p).unwrap().contains("shared inbox, not a work email"));
        assert_eq!(missing_prospect(&people("work_email,shared_email"), &p), None);
        assert_eq!(missing_prospect(&people(SHARED_EMAIL), &p), None);
        // Ticked alongside a kind, the person's own address still counts.
        p.email = "jane@acme.com".into();
        assert_eq!(missing_prospect(&people("work_email,shared_email"), &p), None);
        assert!(missing_prospect(&people(SHARED_EMAIL), &p).unwrap().contains("not a shared inbox"));
        p.email.clear();
        assert_eq!(missing_prospect(&people("work_email,shared_email"), &p).as_deref(), Some("no email"));
        // The agent is no longer told a shared inbox does not count.
        assert!(scrape_block(&people(WORK)).contains("does not count"));
        assert!(!scrape_block(&people("work_email,shared_email")).contains("does not count"));
        assert!(scrape_block(&people("work_email,shared_email")).contains("shared inbox"));
    }

    #[test]
    fn an_address_that_cannot_receive_mail_is_no_email_at_all() {
        let p = Prospect { name: "Jane".into(), email: "jane@acme.con".into(), email_status: UNDELIVERABLE.into(), ..Default::default() };
        assert_eq!(missing_prospect(&people("work_email,personal_email,shared_email"), &p).as_deref(), Some("jane@acme.con cannot receive mail"));
        let cols = vec![crate::artifact::ColumnRequest { name: "Owner email".into(), prompt: String::new() }];
        let schema = crate::artifact::columns_to_schema(&cols);
        let sc = SourceConfig { kind: "artifacts".into(), fields_schema_json: serde_json::to_string(&schema).unwrap(), require_contact: WORK.into(), ..Default::default() };
        let fields = json!({ &schema[0].key: "sam@shop.con" });
        assert_eq!(missing_artifact(&sc, &fields, &schema, &[]), None);
        assert_eq!(missing_artifact(&sc, &fields, &schema, &["shop.con".to_string()]).as_deref(), Some("sam@shop.con cannot receive mail"));
        assert_eq!(email_values(&fields, &schema), vec!["sam@shop.con"]);
    }

    #[test]
    fn a_must_have_gathers_more_candidates_than_the_target() {
        assert_eq!(gather(&people(WORK), 25), 75);
        assert_eq!(gather(&people(NONE), 25), 25);
        // Nothing the plan can hold is asked: nothing is turned away.
        assert_eq!(gather(&people("address"), 25), 25);
    }

    #[test]
    fn asking_for_a_personal_email_tells_the_agent_so() {
        assert!(enrich_block(&people(PERSONAL)).contains("PERSONAL EMAIL WANTED"));
        assert!(!enrich_block(&people(WORK)).contains("PERSONAL EMAIL WANTED"));
        assert_eq!(enrich_block(&people(NONE)), "");
    }

    fn located(require: &str) -> SourceConfig {
        SourceConfig { location_tmpl: "{{.location}}".into(), ..people(require) }
    }

    #[test]
    fn any_one_of_the_must_haves_can_be_enough() {
        let mut p = Prospect { name: "Jane".into(), ..Default::default() };
        let all = located("work_email,personal_email,work_address");
        let any = located("any,work_email,personal_email,work_address");
        assert_eq!(missing_prospect(&any, &p).as_deref(), Some("no direct email, no business address"));
        p.location = "12 Main St, Bend, OR".into();
        assert_eq!(missing_prospect(&any, &p), None, "an address alone is enough");
        assert_eq!(missing_prospect(&all, &p).as_deref(), Some("no direct email"));
        p.location.clear();
        p.email = "jane@acme.com".into();
        assert_eq!(missing_prospect(&any, &p), None, "an email alone is enough");
        assert_eq!(missing_prospect(&all, &p).as_deref(), Some("no business address"));
        // With one detail asked, any and all are the same thing.
        assert_eq!(missing_prospect(&located("any,phone"), &p).as_deref(), Some("no phone number"));
        assert!(scrape_block(&any).contains("any one is enough") && scrape_block(&any).contains("; OR "));
        assert!(!scrape_block(&all).contains("any one is enough"));
        assert_eq!(normalize(&["address".into(), "ANY".into(), "phone".into()]), "any,phone,work_address,home_address");
        assert_eq!(normalize(&["any".into()]), NONE);
        assert_eq!(parse("any,phone"), vec!["phone"]);
    }

    #[test]
    fn a_business_address_and_a_home_address_are_told_apart() {
        // The one tick there used to be reads as either kind.
        assert_eq!(parse("address"), vec![WORK_ADDRESS, HOME_ADDRESS]);
        assert!(enrich_block(&located(HOME_ADDRESS)).contains("HOME ADDRESS WANTED"));
        assert!(enrich_block(&located(WORK_ADDRESS)).contains("not anyone's home"));
        assert!(!enrich_block(&located(WORK_ADDRESS)).contains("HOME ADDRESS WANTED"));
        // A table's columns say which kind they hold.
        let cols = ["Owner", "Home address", "Office address"].map(|n| crate::artifact::ColumnRequest { name: n.into(), prompt: String::new() });
        let schema = crate::artifact::columns_to_schema(&cols);
        let key = |label: &str| schema.iter().find(|f| f.label == label).unwrap().key.clone();
        let table = |require: &str| SourceConfig { kind: "artifacts".into(), fields_schema_json: serde_json::to_string(&schema).unwrap(), require_contact: require.into(), ..Default::default() };
        let at_home = json!({ key("Home address"): "4 Elm Rd, Bend, OR" });
        let at_work = json!({ key("Office address"): "12 Main St, Bend, OR" });
        assert_eq!(missing_artifact(&table(HOME_ADDRESS), &at_home, &schema, &[]), None);
        assert_eq!(missing_artifact(&table(HOME_ADDRESS), &at_work, &schema, &[]).as_deref(), Some("no home address"));
        assert_eq!(missing_artifact(&table(WORK_ADDRESS), &at_work, &schema, &[]), None);
        assert_eq!(missing_artifact(&table(WORK_ADDRESS), &at_home, &schema, &[]).as_deref(), Some("no business address"));
        assert_eq!(missing_artifact(&table("work_address,home_address"), &at_home, &schema, &[]), None);
    }

    #[test]
    fn people_wanted_for_themselves_each_get_their_own_key() {
        // Either kind of email (the default) is still one contact per company.
        let either = SourceConfig { require_contact: format!("{WORK},{PERSONAL}"), email_tmpl: "{{.email}}".into(), ..Default::default() };
        assert!(!per_person(&either) && !personal_only_plan(&either));
        let people = SourceConfig { require_contact: PERSONAL.into(), email_tmpl: "{{.email}}".into(), ..Default::default() };
        let companies = SourceConfig { require_contact: WORK.into(), email_tmpl: "{{.email}}".into(), ..Default::default() };
        // Two people at one company are two results where the people are the point…
        assert_eq!(person_key(&people, "acme.com", "Jane Doe"), "acme.com~jane-doe");
        assert_ne!(person_key(&people, "acme.com", "Jane Doe"), person_key(&people, "acme.com", "Sam Roe"));
        // …and one contact per company where they are not.
        assert_eq!(person_key(&companies, "acme.com", "Jane Doe"), "acme.com");
        // A mail provider is nobody's company, whatever the plan asks for.
        assert_eq!(person_key(&companies, "gmail.com", "Jane Doe"), "gmail.com~jane-doe");
        assert!(is_free_mail_domain("yahoo.co.uk") && is_free_mail_domain("me.com") && !is_free_mail_domain("acme.com") && !is_free_mail_domain("gmail"));
        // Titles and initials do not make a second person; no name, no change.
        assert!(same_person("Dr. Jane A. Doe, DDS", "jane doe") && !same_person("Jane Doe", "Sam Roe") && !same_person("", ""));
        assert_eq!(person_key(&people, "acme.com", " "), "acme.com");
        // An individual plan's key already names the person.
        assert_eq!(person_key(&people, "jane-doe-austin-tx", "Jane Doe"), "jane-doe-austin-tx");
        assert!(scrape_block(&people).contains("EACH PERSON IS A RESULT") && !scrape_block(&companies).contains("EACH PERSON"));
    }

    #[test]
    fn a_personal_email_search_is_told_where_personal_addresses_are() {
        let plan = |require: &str| SourceConfig { require_contact: require.into(), email_tmpl: "{{.email}}".into(), ..Default::default() };
        let only = plan(PERSONAL);
        assert!(scrape_block(&only).contains("HOW TO FIND PERSONAL ADDRESSES") && scrape_block(&only).contains("\"gmail.com\""));
        assert!(enrich_block(&only).contains("HOW TO FIND IT") && enrich_block(&only).contains("never guess"));
        // Either kind accepted: the usual search, with the personal note only.
        let either = plan("work_email,personal_email");
        assert!(scrape_block(&either).contains("PERSONAL EMAIL WANTED") && !scrape_block(&either).contains("HOW TO FIND"));
        assert!(!enrich_block(&either).contains("HOW TO FIND IT"));
        // More candidates per result, since fewer people publish one.
        assert_eq!((gather(&only, 10), gather(&either, 10)), (50, 30));
        // A work address is not the answer yet, so the lookup still reads the site.
        let at_work = Prospect { email: "jane@acme.com".into(), ..Default::default() };
        assert!(wants_email_prospect(&only, &at_work) && !wants_email_prospect(&either, &at_work));
        assert!(!wants_email_prospect(&only, &Prospect { email: "jane.doe@gmail.com".into(), ..Default::default() }));
        // The drafter is told when the ticks, or failing those the brief, say so.
        assert!(drafts_for_personal("personal_email,phone", "") && !drafts_for_personal("work_email,personal_email", "gmail"));
        assert!(drafts_for_personal("auto", "realtors in Austin with a personal email") && !drafts_for_personal("", "realtors in Austin"));
        // Someone whose site or business carries their name is looked up first.
        let own = |website: &str, company: &str| publishes_own(&Prospect { name: "Jane Doe".into(), website: website.into(), company: company.into(), ..Default::default() });
        assert!(own("https://janedoe.com", "") && own("", "Doe Realty") && !own("https://acme.com", "Acme Inc"));
    }

    #[test]
    fn a_choice_is_stored_in_a_fixed_order() {
        assert_eq!(normalize(&["phone".into(), "Work_Email".into(), "fax".into()]), "work_email,phone");
        assert_eq!(normalize(&[]), NONE);
    }
}
