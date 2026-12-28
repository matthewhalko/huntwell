//! Postgres persistence. Every function that reads or writes tenant data takes
//! the owning `account_id`, and every query filters by it: a bare `PlanId` is
//! never trusted, because an id is a guessable integer and a cross-tenant
//! read is one missing `WHERE` away.
//!
//! The schema itself lives in `local-infra/db/public/*.sql`; `build.rs`
//! concatenates it and [`migrate`] applies it at startup. Nothing in this
//! file creates a table.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Datelike, Duration, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::{FromRow, Row};

use crate::prospect::Prospect;

pub type Db = PgPool;

const SCHEMA: &str = include_str!(concat!(env!("OUT_DIR"), "/schema.sql"));

pub const PLAN_TYPE_BUSINESS: &str = "business";
pub const PLAN_TYPE_INDIVIDUAL: &str = "individual";

/// Per-plan caps on the search trail, trimmed after every scrape.
pub const MAX_QUERIES_PER_PLAN: i64 = 400;
pub const MAX_PAGES_PER_PLAN: i64 = 2_000;
/// Audit rows kept per account.
pub const AUDIT_KEEP_ROWS: i64 = 2_000;

/// Connect, creating the database first if the server says it does not exist.
///
/// The control plane is the first thing to start on a fresh server, so it is
/// the one that finds an empty Postgres. Normal starts pay nothing for this:
/// the extra connection happens only after a real `3D000` (invalid catalog
/// name), never on the happy path.
///
/// `CREATE DATABASE` needs a role with CREATEDB. If the deploy uses a
/// least-privilege role that lacks it, the error says so and names the
/// database, rather than reporting a permission failure with no context.
pub async fn connect_or_create(url: &str, max: u32) -> Result<Db> {
    match connect(url, max).await {
        Ok(db) => Ok(db),
        Err(e) if is_missing_database(&e) => {
            let name = create_database(url).await?;
            tracing::info!("created database {name}");
            connect(url, max).await
        }
        Err(e) => Err(e),
    }
}

/// `3D000` — invalid_catalog_name: the server answered, and the database in
/// the URL is not there. Anything else (bad host, bad password, TLS) must
/// surface unchanged, so we never try to create a database in response to a
/// connection problem that creating one cannot fix.
fn is_missing_database(e: &anyhow::Error) -> bool {
    matches!(
        e.downcast_ref::<sqlx::Error>(),
        Some(sqlx::Error::Database(db)) if db.code().as_deref() == Some("3D000")
    )
}

/// Connects to the `postgres` maintenance database on the same server and
/// creates the one the URL names. Returns the created name.
async fn create_database(url: &str) -> Result<String> {
    use sqlx::postgres::PgConnectOptions;
    use sqlx::{ConnectOptions, Executor};
    use std::str::FromStr;

    let opts = PgConnectOptions::from_str(url).with_context(|| format!("parse {}", redact(url)))?;
    let name = opts.get_database().unwrap_or_default().to_string();
    if name.is_empty() {
        bail!("{} names no database to create", redact(url));
    }

    // `postgres` is present on every server; `template1` is the fallback for
    // the rare cluster where it was dropped.
    let mut last: Option<sqlx::Error> = None;
    for maintenance in ["postgres", "template1"] {
        match opts.clone().database(maintenance).connect().await {
            Ok(mut conn) => {
                // Identifier, not a value — it cannot be a bind parameter, and
                // CREATE DATABASE cannot run inside a transaction. Quote it so
                // a name needing quoting works and one containing a quote
                // cannot break out.
                let stmt = format!("CREATE DATABASE \"{}\"", name.replace('"', "\"\""));
                return match conn.execute(stmt.as_str()).await {
                    Ok(_) => Ok(name),
                    // 42P04 — another process won the race. That is the
                    // outcome we wanted, so it is not an error.
                    Err(sqlx::Error::Database(db)) if db.code().as_deref() == Some("42P04") => Ok(name),
                    Err(e) => Err(anyhow::Error::new(e))
                        .with_context(|| format!("create database {name} (the role needs CREATEDB)")),
                };
            }
            Err(e) => last = Some(e),
        }
    }
    Err(anyhow::Error::new(last.expect("loop ran at least once")))
        .with_context(|| format!("connect to the maintenance database to create {name}"))
}

pub async fn connect(url: &str, max: u32) -> Result<Db> {
    // Said before trying, and bounded: a firewall that drops packets makes a
    // connect hang for minutes with nothing on the screen, and the last line
    // logged is then about something else entirely.
    tracing::info!("database: connecting to {}", redact(url));
    let db = PgPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(std::time::Duration::from_secs(15))
        .connect(url)
        .await
        .with_context(|| {
            format!(
                "connect to {} — is Postgres listening there, is this address in its pg_hba, and does its firewall let this host in?",
                redact(url)
            )
        })?;
    // Every process that opens the database gets its operator settings — the
    // layer that sits above Secrets Manager. Best effort: on a brand-new
    // database the table does not exist until the schema is applied, and
    // `migrate` loads it again then.
    if let Ok(rows) = load_config_settings(&db).await {
        crate::config::install_db_settings(rows);
    }
    Ok(db)
}

/// Every operator setting, from the `setting` table.
pub async fn load_config_settings(db: &Db) -> Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(r#"SELECT key, value FROM setting ORDER BY key"#).fetch_all(db).await?)
}

/// Set, or with an empty value clear, one operator setting. Refuses a
/// credential-shaped name: this table is readable by every worker VM.
pub async fn set_config_setting(db: &Db, key: &str, value: &str) -> Result<()> {
    let key = key.trim();
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
        anyhow::bail!("a setting name is UPPER_SNAKE_CASE, e.g. HUNTWELL_ADMIN_ADDR");
    }
    if crate::config::is_credential_name(key) {
        anyhow::bail!(
            "{key} looks like a credential. Put it in the Secrets Manager secret instead — every \
             worker VM can read the setting table, and a credential there reaches all of them"
        );
    }
    if value.trim().is_empty() {
        sqlx::query(r#"DELETE FROM setting WHERE key=$1"#).bind(key).execute(db).await?;
    } else {
        sqlx::query(
            r#"INSERT INTO setting (key, value) VALUES ($1, $2)
               ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = now()"#,
        )
        .bind(key)
        .bind(value.trim())
        .execute(db)
        .await?;
    }
    crate::config::install_db_settings(load_config_settings(db).await?);
    Ok(())
}

/// Same pool, but every connection is opened read-only at the session level,
/// so the MCP server handed to a web-reading agent *cannot* write regardless
/// of what SQL an injected instruction talks it into.
pub async fn connect_read_only(url: &str) -> Result<Db> {
    use sqlx::Executor;
    PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _| {
            Box::pin(async move {
                conn.execute("SET default_transaction_read_only = on").await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .with_context(|| format!("connect read-only to {}", redact(url)))
}

fn redact(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(a), Some(b)) if b > a => format!("{}://***@{}", &url[..a], &url[b + 1..]),
        _ => url.to_string(),
    }
}

/// Applies the schema. Every statement is `IF NOT EXISTS`, so this is safe on
/// every start; it is serialised with an advisory lock so two processes
/// starting together do not race on the same `CREATE`.
pub async fn migrate(db: &Db) -> Result<()> {
    migrate_sql(db, SCHEMA).await?;
    // The first start on a new database: the setting table exists only now.
    if let Ok(rows) = load_config_settings(db).await {
        crate::config::install_db_settings(rows);
    }
    Ok(())
}

async fn migrate_sql(db: &Db, schema: &str) -> Result<()> {
    let mut conn = db.acquire().await?;
    sqlx::query("SELECT pg_advisory_lock(7411)").execute(&mut *conn).await?;
    let result = sqlx::raw_sql(schema).execute(&mut *conn).await;
    sqlx::query("SELECT pg_advisory_unlock(7411)").execute(&mut *conn).await?;
    result.context("apply schema")?;
    Ok(())
}


pub fn normalize_plan_type(s: &str) -> String {
    if s.trim().eq_ignore_ascii_case(PLAN_TYPE_INDIVIDUAL) {
        PLAN_TYPE_INDIVIDUAL.to_string()
    } else {
        PLAN_TYPE_BUSINESS.to_string()
    }
}

pub fn is_individual(plan_type: &str) -> bool {
    plan_type.trim().eq_ignore_ascii_case(PLAN_TYPE_INDIVIDUAL)
}

pub fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn ts(t: Option<DateTime<Utc>>) -> String {
    t.map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Accounts and sessions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Account {
    pub account_id: i64,
    pub email: String,
    pub display_name: String,
    /// The Cognito subject this account is. Empty only on a row from before
    /// the pool, until its first sign-in binds it.
    pub cognito_sub: String,
    pub timezone: String,
    /// True while the timezone follows the browser. Set false the moment
    /// somebody picks one in Settings.
    pub timezone_auto: bool,
    pub theme: String,
    pub created_at: DateTime<Utc>,
    /// When first-run setup was completed. `None` until it is, which is what
    /// the UI shows the setup dialog on.
    pub onboarded_at: Option<DateTime<Utc>>,
    /// The workspace this person is working in, when it is not their own.
    /// Resolved and membership-checked at authentication time.
    pub active_workspace_id: Option<i64>,
    /// When the address was proven theirs. `None` gates everything but
    /// sign-out and resend (see `web::auth::AuthUser`).
    pub email_verified_at: Option<DateTime<Utc>>,
    /// When two-factor was turned on; `None` means it is off.
    pub mfa_enabled_at: Option<DateTime<Utc>>,
    /// What this account's workspace is called. Empty until somebody names it.
    pub workspace_name: String,
    /// Plan kinds this account may create, comma-separated. Empty defers to the
    /// installation default — see [`allowed_kinds`].
    pub enabled_kinds: String,
    /// When this workspace claimed the right to collect from the restricted
    /// platforms. `None` means runs refuse those hosts.
    pub platform_ack_at: Option<DateTime<Utc>>,
    /// The person who accepted, and the wording they accepted.
    pub platform_ack_by: Option<i64>,
    pub platform_ack_text: String,
    /// May this workspace connect an authenticated session? Off unless an
    /// operator turned it on — see the column comment in account.sql.
    pub connected_logins: bool,
    /// Advanced mode (the top-bar toggle): which pages the app shows them.
    /// Presentation only — nothing on the server is gated on it.
    pub advanced: bool,
    /// Their home page's backdrop: one of [`HOME_BACKGROUNDS`], '' = plain.
    pub home_background: String,
}

/// The themes a person can pick: light, dark, the system's, and the colour
/// themes (`PALETTES` in the UI's theme.tsx, which lists the same ids).
pub const THEMES: &[&str] = &["light", "dark", "system", "ocean", "forest", "sunset", "grape", "rose", "slate", "midnight", "nebula", "abyss", "ember", "terminal"];

/// The home page backdrops a person can pick (Settings → Appearance). The
/// browser draws them (`HomeBackdrop.tsx`, which lists the same ids).
pub const HOME_BACKGROUNDS: &[&str] = &["", "aurora", "ribbons", "flow", "constellation", "radar", "stars", "horizon", "bokeh", "honeycomb", "contours", "dots"];

pub async fn set_home_background(db: &Db, account_id: i64, id: &str) -> Result<()> {
    sqlx::query(r#"UPDATE account SET home_background=$2 WHERE account_id=$1"#).bind(account_id).bind(id).execute(db).await?;
    Ok(())
}

impl Account {
    /// The tenant every data query filters by: the workspace being worked in.
    /// Their own account unless they have switched into a shared one — which
    /// is why nothing downstream of authentication knows teams exist.
    pub fn tenant(&self) -> i64 {
        self.active_workspace_id.unwrap_or(self.account_id)
    }

    /// True when they are working in their own workspace.
    pub fn in_own_workspace(&self) -> bool {
        self.tenant() == self.account_id
    }
}

const ACCOUNT_COLS: &str =
    r#"account_id,email,display_name,cognito_sub,timezone,timezone_auto,theme,created_at,onboarded_at,active_workspace_id,email_verified_at,mfa_enabled_at,workspace_name,enabled_kinds,platform_ack_at,platform_ack_by,platform_ack_text,connected_logins,advanced,home_background"#;

pub async fn create_account(db: &Db, email: &str, display_name: &str, cognito_sub: &str) -> Result<Account> {
    let email = email.trim().to_lowercase();
    let row = sqlx::query(&format!(
        r#"INSERT INTO account (email,display_name,cognito_sub) VALUES ($1,$2,$3)
           RETURNING {ACCOUNT_COLS}"#
    ))
    .bind(&email)
    .bind(display_name.trim())
    .bind(cognito_sub)
    .fetch_one(db)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref d) if d.is_unique_violation() => anyhow!("an account with that email already exists"),
        e => anyhow!(e),
    })?;
    Ok(Account::from_row(&row)?)
}

/// Record the Cognito subject on an account that did not have one.
///
/// Written on a successful sign-in rather than by a migration: matching a row
/// to a pool user by email address alone is a guess, and a wrong guess hands
/// one person another's workspace.
pub async fn set_cognito_sub(db: &Db, account_id: i64, sub: &str) -> Result<()> {
    sqlx::query(r#"UPDATE account SET cognito_sub=$2 WHERE account_id=$1"#)
        .bind(account_id)
        .bind(sub)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn account_count(db: &Db) -> Result<i64> {
    Ok(sqlx::query_scalar(r#"SELECT count(*) FROM account"#).fetch_one(db).await?)
}

/// A sign-up for an address held by an account that never verified it. The
/// row is taken over — new credential, new name, nothing of the squatter's
/// kept, every session ended — rather than left blocking the address forever.
/// Whether an account has anything in it worth protecting: plans, API keys or
/// teammates. An unverified row made by `account create`, the website binary or
/// the operator endpoint can hold all three, and sign-up must never hand those
/// to whoever types the address first.
pub async fn account_holds_anything(db: &Db, account_id: i64) -> Result<bool> {
    let held: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM plan WHERE account_id=$1)
               OR EXISTS (SELECT 1 FROM api_key WHERE account_id=$1)
               OR EXISTS (SELECT 1 FROM membership WHERE workspace_id=$1 OR member_id=$1)"#,
    )
    .bind(account_id)
    .fetch_one(db)
    .await?;
    Ok(held)
}

pub async fn reclaim_unverified_account(db: &Db, account_id: i64, display_name: &str, cognito_sub: &str) -> Result<Account> {
    let row = sqlx::query(&format!(
        r#"UPDATE account SET display_name=$2, cognito_sub=$3, created_at=now(),
                  verify_token_hash='', verify_sent_at=NULL, verify_attempts=0, onboarded_at=NULL, active_workspace_id=NULL
           WHERE account_id=$1 AND email_verified_at IS NULL
           RETURNING {ACCOUNT_COLS}"#
    ))
    .bind(account_id)
    .bind(display_name.trim())
    .bind(cognito_sub)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| anyhow!("an account with that email already exists"))?;
    sqlx::query(r#"DELETE FROM session WHERE account_id=$1"#).bind(account_id).execute(db).await?;
    Ok(Account::from_row(&row)?)
}

/// Record the confirmation code just sent: its hash, and when. A new code
/// starts the guess count over — it is a new code.
pub async fn set_verify_token(db: &Db, account_id: i64, token_hash: &str) -> Result<()> {
    sqlx::query(r#"UPDATE account SET verify_token_hash=$2, verify_sent_at=now(), verify_attempts=0 WHERE account_id=$1"#)
        .bind(account_id)
        .bind(token_hash)
        .execute(db)
        .await?;
    Ok(())
}

/// Equal, in time that does not depend on where they differ.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// How many wrong guesses one code survives. Five, with a resend minting a
/// fresh code, keeps a six-digit code out of reach of guessing.
pub const VERIFY_MAX_ATTEMPTS: i32 = 5;
/// How long a code stays good.
pub const VERIFY_CODE_MINUTES: i64 = 15;

/// What typing a confirmation code came to.
pub enum CodeCheck {
    Verified(Account),
    /// Not the code; how many guesses this code has left.
    Wrong { left: i32 },
    /// Expired, spent, or never sent — a new one has to be asked for.
    NeedNew,
}

/// Check a confirmation code for the signed-in account. Constant-time on the
/// hash; a wrong guess is counted, and a code that is old or out of guesses is
/// refused whatever was typed.
pub async fn verify_email_code(db: &Db, account_id: i64, code_hash: &str) -> Result<CodeCheck> {
    let row: Option<(String, Option<DateTime<Utc>>, i32)> = sqlx::query_as(
        r#"SELECT verify_token_hash, verify_sent_at, verify_attempts FROM account
           WHERE account_id=$1 AND email_verified_at IS NULL"#,
    )
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    let Some((hash, sent_at, attempts)) = row else {
        // Already verified: whatever they typed, they are through.
        return get_account(db, account_id).await?.map(CodeCheck::Verified).ok_or_else(|| anyhow!("account not found"));
    };
    let fresh = sent_at.is_some_and(|t| Utc::now() - t < chrono::Duration::minutes(VERIFY_CODE_MINUTES));
    if hash.trim().is_empty() || !fresh || attempts >= VERIFY_MAX_ATTEMPTS {
        return Ok(CodeCheck::NeedNew);
    }
    if constant_time_eq(hash.trim().as_bytes(), code_hash.as_bytes()) {
        let row = sqlx::query(&format!(
            r#"UPDATE account SET email_verified_at=now(), verify_token_hash='', verify_attempts=0
               WHERE account_id=$1 RETURNING {ACCOUNT_COLS}"#
        ))
        .bind(account_id)
        .fetch_one(db)
        .await?;
        return Ok(CodeCheck::Verified(Account::from_row(&row)?));
    }
    let attempts: i32 = sqlx::query_scalar(
        r#"UPDATE account SET verify_attempts=verify_attempts+1 WHERE account_id=$1 RETURNING verify_attempts"#,
    )
    .bind(account_id)
    .fetch_one(db)
    .await?;
    let left = VERIFY_MAX_ATTEMPTS - attempts;
    if left <= 0 {
        // Spent: the hash is cleared so nothing can be gained by trying on.
        sqlx::query(r#"UPDATE account SET verify_token_hash='' WHERE account_id=$1"#).bind(account_id).execute(db).await?;
        return Ok(CodeCheck::NeedNew);
    }
    Ok(CodeCheck::Wrong { left })
}

/// How long a password reset — its code and its link — stays good. A day,
/// not the sign-up code's 15 minutes: a reset is often sent by an operator to
/// someone who reads it later. Guessing is no easier for it: the code still
/// takes five wrong tries, and the link is a long random token.
pub const RESET_VALID_HOURS: i64 = 24;

/// Record the password reset just sent for `email`: its code's hash and its
/// link's. A new one replaces the last. Nothing happens for an address with no
/// account — and the caller says nothing either way.
pub async fn set_reset_token(db: &Db, email: &str, code_hash: &str, link_hash: &str) -> Result<Option<Account>> {
    let row = sqlx::query(&format!(
        r#"UPDATE account SET reset_token_hash=$2, reset_link_hash=$3, reset_sent_at=now(), reset_attempts=0
           WHERE email=$1 RETURNING {ACCOUNT_COLS}"#
    ))
    .bind(email.trim().to_lowercase())
    .bind(code_hash)
    .bind(link_hash)
    .fetch_optional(db)
    .await?;
    row.map(|r| Account::from_row(&r).map_err(Into::into)).transpose()
}

/// The account a reset link is for, while it is good — for the reset page to
/// say whose password is being set. Looking does not spend it.
pub async fn reset_link_account(db: &Db, link_hash: &str) -> Result<Option<Account>> {
    if link_hash.is_empty() {
        return Ok(None);
    }
    let row = sqlx::query(&format!(
        r#"SELECT {ACCOUNT_COLS} FROM account
           WHERE reset_link_hash=$1 AND reset_sent_at > now() - make_interval(hours => $2::int)"#
    ))
    .bind(link_hash)
    .bind(RESET_VALID_HOURS as i32)
    .fetch_optional(db)
    .await?;
    row.map(|r| Account::from_row(&r).map_err(Into::into)).transpose()
}

/// Spend a reset link: atomically, so two submits cannot both have it. Clears
/// the code too (one reset, two ways in), and — like the code — proves the
/// address. `restore_reset_link` puts it back if the password then could not
/// be set.
pub async fn claim_reset_link(db: &Db, link_hash: &str) -> Result<Option<Account>> {
    if link_hash.is_empty() {
        return Ok(None);
    }
    let row = sqlx::query(&format!(
        r#"UPDATE account SET reset_link_hash='', reset_token_hash='', reset_attempts=0,
                  email_verified_at=COALESCE(email_verified_at, now())
           WHERE reset_link_hash=$1 AND reset_sent_at > now() - make_interval(hours => $2::int)
           RETURNING {ACCOUNT_COLS}"#
    ))
    .bind(link_hash)
    .bind(RESET_VALID_HOURS as i32)
    .fetch_optional(db)
    .await?;
    row.map(|r| Account::from_row(&r).map_err(Into::into)).transpose()
}

/// Un-spend a claimed link after the identity store refused the new password
/// (or was down), so the person can try again from the same email — unless a
/// newer reset has been sent meanwhile.
pub async fn restore_reset_link(db: &Db, account_id: i64, link_hash: &str) -> Result<()> {
    sqlx::query(r#"UPDATE account SET reset_link_hash=$2 WHERE account_id=$1 AND reset_link_hash=''"#)
        .bind(account_id)
        .bind(link_hash)
        .execute(db)
        .await?;
    Ok(())
}

/// Check a reset code for `email`. Same discipline as the sign-up code — five
/// guesses (but good for `RESET_VALID_HOURS`), constant-time on the hash, and a spent code is
/// wiped so nothing is gained by trying on. On success the code is consumed;
/// the caller then sets the password.
pub async fn check_reset_code(db: &Db, email: &str, code_hash: &str) -> Result<CodeCheck> {
    let email = email.trim().to_lowercase();
    let row: Option<(i64, String, Option<DateTime<Utc>>, i32)> = sqlx::query_as(
        r#"SELECT account_id, reset_token_hash, reset_sent_at, reset_attempts FROM account WHERE email=$1"#,
    )
    .bind(&email)
    .fetch_optional(db)
    .await?;
    let Some((account_id, hash, sent_at, attempts)) = row else { return Ok(CodeCheck::NeedNew) };
    let fresh = sent_at.is_some_and(|t| Utc::now() - t < chrono::Duration::hours(RESET_VALID_HOURS));
    if hash.trim().is_empty() || !fresh || attempts >= VERIFY_MAX_ATTEMPTS {
        return Ok(CodeCheck::NeedNew);
    }
    if constant_time_eq(hash.trim().as_bytes(), code_hash.as_bytes()) {
        // Consumed, and the link with it — and the address is proven, which
        // is what verification asks.
        let row = sqlx::query(&format!(
            r#"UPDATE account SET reset_token_hash='', reset_link_hash='', reset_attempts=0,
                      email_verified_at=COALESCE(email_verified_at, now())
               WHERE account_id=$1 RETURNING {ACCOUNT_COLS}"#
        ))
        .bind(account_id)
        .fetch_one(db)
        .await?;
        return Ok(CodeCheck::Verified(Account::from_row(&row)?));
    }
    let attempts: i32 =
        sqlx::query_scalar(r#"UPDATE account SET reset_attempts=reset_attempts+1 WHERE account_id=$1 RETURNING reset_attempts"#)
            .bind(account_id)
            .fetch_one(db)
            .await?;
    let left = VERIFY_MAX_ATTEMPTS - attempts;
    if left <= 0 {
        sqlx::query(r#"UPDATE account SET reset_token_hash='' WHERE account_id=$1"#).bind(account_id).execute(db).await?;
        return Ok(CodeCheck::NeedNew);
    }
    Ok(CodeCheck::Wrong { left })
}

/// End every session of an account — after a password reset, whoever held
/// the old password holds nothing.
pub async fn delete_all_sessions(db: &Db, account_id: i64) -> Result<u64> {
    Ok(sqlx::query(r#"DELETE FROM session WHERE account_id = $1"#).bind(account_id).execute(db).await?.rows_affected())
}

// ── two-factor ──────────────────────────────────────────────────────────────

pub async fn mfa_enabled(db: &Db, account_id: i64) -> Result<bool> {
    let on: Option<Option<DateTime<Utc>>> =
        sqlx::query_scalar(r#"SELECT mfa_enabled_at FROM account WHERE account_id=$1"#).bind(account_id).fetch_optional(db).await?;
    Ok(on.flatten().is_some())
}

/// On: stamp the time. Off: clear it. The secret itself is the pool's.
pub async fn set_mfa_enabled(db: &Db, account_id: i64, on: bool) -> Result<()> {
    if on {
        sqlx::query(r#"UPDATE account SET mfa_enabled_at=now() WHERE account_id=$1"#).bind(account_id).execute(db).await?;
    } else {
        sqlx::query(r#"UPDATE account SET mfa_enabled_at=NULL WHERE account_id=$1"#).bind(account_id).execute(db).await?;
    }
    Ok(())
}

/// Verified without a link — a server that cannot send email (a dev box).
pub async fn mark_email_verified(db: &Db, account_id: i64) -> Result<()> {
    sqlx::query(r#"UPDATE account SET email_verified_at=COALESCE(email_verified_at, now()) WHERE account_id=$1"#)
        .bind(account_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn find_account_by_email(db: &Db, email: &str) -> Result<Option<Account>> {
    let row = sqlx::query(&format!(r#"SELECT {ACCOUNT_COLS} FROM account WHERE email = $1"#))
        .bind(email.trim().to_lowercase())
        .fetch_optional(db)
        .await?;
    row.map(|r| Account::from_row(&r).map_err(Into::into)).transpose()
}

pub async fn get_account(db: &Db, account_id: i64) -> Result<Option<Account>> {
    let row = sqlx::query(&format!(r#"SELECT {ACCOUNT_COLS} FROM account WHERE account_id = $1"#))
        .bind(account_id)
        .fetch_optional(db)
        .await?;
    row.map(|r| Account::from_row(&r).map_err(Into::into)).transpose()
}

// ---------------------------------------------------------------------------
// Teams: membership of a workspace, and the invitations that create it
// ---------------------------------------------------------------------------

/// A person with access to a workspace — the owner, or someone invited in.
#[derive(Debug, Clone, Serialize)]
pub struct Member {
    pub account_id: i64,
    pub email: String,
    pub display_name: String,
    pub role: String,
    pub joined_at: String,
    /// True for the account the workspace belongs to.
    pub owner: bool,
    /// Effective write caps for this person in this workspace. Tokens are
    /// `plans`, `credits`, `keys`; `readonly` means none of those.
    pub permissions: Vec<String>,
}

/// What a teammate may write in a workspace, beyond their role.
///
/// Role still decides who invites and who is the owner. These tokens decide
/// the writes: create and run plans, buy credits, issue API keys. `readonly`
/// clears them all. An empty string is the role's default, so existing
/// memberships keep today's behaviour (members: plans and keys; admins: those
/// plus credits).
pub const CAP_PLANS: &str = "plans";
pub const CAP_CREDITS: &str = "credits";
pub const CAP_KEYS: &str = "keys";
pub const CAP_READONLY: &str = "readonly";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Caps {
    pub plans: bool,
    pub credits: bool,
    pub keys: bool,
}

impl Caps {
    pub fn owner() -> Self {
        Self { plans: true, credits: true, keys: true }
    }

    pub fn none() -> Self {
        Self { plans: false, credits: false, keys: false }
    }

    pub fn defaults_for(role: &str) -> Self {
        match role {
            "owner" | "admin" => Self { plans: true, credits: true, keys: true },
            _ => Self { plans: true, credits: false, keys: true },
        }
    }

    pub fn as_tokens(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.plans {
            v.push(CAP_PLANS.into());
        }
        if self.credits {
            v.push(CAP_CREDITS.into());
        }
        if self.keys {
            v.push(CAP_KEYS.into());
        }
        if v.is_empty() {
            v.push(CAP_READONLY.into());
        }
        v
    }
}

/// Resolve stored tokens (or the empty default) into the writes this person
/// may make. The owner always has every cap, even if a stale string says
/// otherwise — they have no membership row to edit.
pub fn parse_permissions(role: &str, owner: bool, raw: &str) -> Caps {
    if owner || role == "owner" {
        return Caps::owner();
    }
    let parts: Vec<&str> = raw.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    if parts.iter().any(|p| *p == CAP_READONLY) {
        return Caps::none();
    }
    if parts.is_empty() {
        return Caps::defaults_for(role);
    }
    Caps { plans: parts.contains(&CAP_PLANS), credits: parts.contains(&CAP_CREDITS), keys: parts.contains(&CAP_KEYS) }
}

/// Keep only known tokens; `readonly` wins. Unknown words are dropped so a
/// typo cannot invent a cap.
pub fn sanitize_permissions(tokens: &[String]) -> String {
    let parts: Vec<&str> = tokens.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if parts.iter().any(|p| *p == CAP_READONLY) {
        return CAP_READONLY.to_string();
    }
    let mut out = Vec::new();
    for p in [CAP_PLANS, CAP_CREDITS, CAP_KEYS] {
        if parts.iter().any(|x| *x == p) {
            out.push(p);
        }
    }
    out.join(",")
}

/// A workspace someone can work in: their own, plus any they were invited to.
#[derive(Debug, Clone, Serialize)]
pub struct Workspace {
    pub workspace_id: i64,
    pub name: String,
    pub role: String,
    pub own: bool,
}

/// An invitation that has not been accepted yet.
#[derive(Debug, Clone, Serialize)]
pub struct InviteRow {
    pub invite_id: i64,
    pub email: String,
    pub role: String,
    pub token: String,
    pub created_at: String,
    pub expires_at: String,
}

/// What to call a workspace: its own name, else whose it is. One SQL
/// expression so the switcher, the team list and the invite email cannot
/// disagree about what a workspace is called.
const WORKSPACE_NAME: &str =
    r#"COALESCE(NULLIF(a.workspace_name,''), NULLIF(a.display_name,'') || '''s workspace', a.email)"#;

/// Names the workspace an account owns. Empty clears it back to the default.
pub async fn set_workspace_name(db: &Db, workspace_id: i64, name: &str) -> Result<()> {
    sqlx::query(r#"UPDATE account SET workspace_name=$2 WHERE account_id=$1"#)
        .bind(workspace_id)
        .bind(name.trim().chars().take(120).collect::<String>())
        .execute(db)
        .await?;
    Ok(())
}

/// A workspace's name, however it is derived.
pub async fn workspace_name(db: &Db, workspace_id: i64) -> Result<String> {
    let row = sqlx::query(&format!(r#"SELECT {WORKSPACE_NAME} FROM account a WHERE a.account_id=$1"#))
        .bind(workspace_id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| r.get::<String, _>(0)).unwrap_or_default())
}

/// A random, URL-safe secret: an invitation's whole authorisation. Same shape
/// and strength as a session token (192 bits, hex).
pub fn random_token() -> String {
    let mut b = [0u8; 24];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut b);
    hex::encode(b)
}

/// Whether `member` may work in `workspace`, and as what. The workspace's own
/// account is always its owner; everyone else needs a row.
pub async fn workspace_role(db: &Db, workspace_id: i64, member_id: i64) -> Result<Option<String>> {
    if workspace_id == member_id {
        return Ok(Some("owner".into()));
    }
    let row = sqlx::query(r#"SELECT role FROM membership WHERE workspace_id=$1 AND member_id=$2"#)
        .bind(workspace_id)
        .bind(member_id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| r.get::<String, _>(0)))
}

/// Everyone who can open this workspace, owner first.
pub async fn list_members(db: &Db, workspace_id: i64) -> Result<Vec<Member>> {
    let rows = sqlx::query(
        r#"SELECT a.account_id, a.email, a.display_name, 'owner' AS role, a.created_at, true AS owner, '' AS permissions
             FROM account a WHERE a.account_id = $1
           UNION ALL
           SELECT a.account_id, a.email, a.display_name, m.role, m.created_at, false, m.permissions
             FROM membership m JOIN account a ON a.account_id = m.member_id
            WHERE m.workspace_id = $1
           ORDER BY 6 DESC, 5"#,
    )
    .bind(workspace_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let role: String = r.get(3);
            let owner: bool = r.get(5);
            let raw: String = r.get(6);
            Member {
                account_id: r.get(0),
                email: r.get(1),
                display_name: r.get(2),
                role: role.clone(),
                joined_at: r.get::<DateTime<Utc>, _>(4).to_rfc3339(),
                owner,
                permissions: parse_permissions(&role, owner, &raw).as_tokens(),
            }
        })
        .collect())
}

/// The writes this person may make in this workspace. Not a member → none.
pub async fn workspace_caps(db: &Db, workspace_id: i64, member_id: i64) -> Result<Caps> {
    if workspace_id == member_id {
        return Ok(Caps::owner());
    }
    let row = sqlx::query(r#"SELECT role, permissions FROM membership WHERE workspace_id=$1 AND member_id=$2"#)
        .bind(workspace_id)
        .bind(member_id)
        .fetch_optional(db)
        .await?;
    Ok(match row {
        Some(r) => parse_permissions(&r.get::<String, _>(0), false, &r.get::<String, _>(1)),
        None => Caps::none(),
    })
}

/// Member or admin. The owner has no row, so this cannot touch them.
pub async fn set_member_role(db: &Db, workspace_id: i64, member_id: i64, role: &str) -> Result<bool> {
    let n = sqlx::query(r#"UPDATE membership SET role=$3 WHERE workspace_id=$1 AND member_id=$2"#)
        .bind(workspace_id)
        .bind(member_id)
        .bind(role)
        .execute(db)
        .await?
        .rows_affected();
    Ok(n > 0)
}

/// Sets a guest's caps. The owner has no row, so this cannot touch them.
pub async fn set_member_permissions(db: &Db, workspace_id: i64, member_id: i64, raw: &str) -> Result<bool> {
    let n = sqlx::query(r#"UPDATE membership SET permissions=$3 WHERE workspace_id=$1 AND member_id=$2"#)
        .bind(workspace_id)
        .bind(member_id)
        .bind(raw)
        .execute(db)
        .await?
        .rows_affected();
    Ok(n > 0)
}

/// The workspaces this person can switch between.
pub async fn list_workspaces(db: &Db, account_id: i64) -> Result<Vec<Workspace>> {
    let own = sqlx::query(&format!(r#"SELECT {WORKSPACE_NAME} FROM account a WHERE a.account_id=$1"#))
        .bind(account_id)
        .fetch_optional(db)
        .await?;
    let mut out = Vec::new();
    if let Some(r) = own {
        out.push(Workspace { workspace_id: account_id, name: r.get(0), role: "owner".into(), own: true });
    }
    let rows = sqlx::query(&format!(
        r#"SELECT a.account_id, {WORKSPACE_NAME}, m.role
             FROM membership m JOIN account a ON a.account_id = m.workspace_id
            WHERE m.member_id = $1 ORDER BY m.created_at"#
    ))
    .bind(account_id)
    .fetch_all(db)
    .await?;
    for r in rows {
        out.push(Workspace { workspace_id: r.get(0), name: r.get(1), role: r.get(2), own: false });
    }
    Ok(out)
}

/// Switches which workspace a person is working in. `None` — or their own id —
/// puts them back in their own.
pub async fn set_active_workspace(db: &Db, account_id: i64, workspace_id: Option<i64>) -> Result<()> {
    let w = workspace_id.filter(|w| *w != account_id);
    sqlx::query(r#"UPDATE account SET active_workspace_id=$2 WHERE account_id=$1"#)
        .bind(account_id)
        .bind(w)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn add_member(db: &Db, workspace_id: i64, member_id: i64, role: &str, invited_by: i64) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO membership (workspace_id,member_id,role,invited_by_id) VALUES ($1,$2,$3,$4)
           ON CONFLICT (workspace_id,member_id) DO UPDATE SET role=EXCLUDED.role"#,
    )
    .bind(workspace_id)
    .bind(member_id)
    .bind(role)
    .bind(invited_by)
    .execute(db)
    .await?;
    Ok(())
}

/// Removes someone from a workspace, and puts them back in their own if they
/// were working in it — otherwise their next request would be scoped to a
/// workspace they no longer belong to.
pub async fn remove_member(db: &Db, workspace_id: i64, member_id: i64) -> Result<bool> {
    let n = sqlx::query(r#"DELETE FROM membership WHERE workspace_id=$1 AND member_id=$2"#)
        .bind(workspace_id)
        .bind(member_id)
        .execute(db)
        .await?
        .rows_affected();
    sqlx::query(r#"UPDATE account SET active_workspace_id=NULL WHERE account_id=$1 AND active_workspace_id=$2"#)
        .bind(member_id)
        .bind(workspace_id)
        .execute(db)
        .await?;
    // Their keys act for the workspace; they leave with them. (Authentication
    // checks membership too — this makes it visible in the key list.)
    sqlx::query(r#"UPDATE api_key SET revoked=true WHERE account_id=$1 AND created_by=$2"#)
        .bind(workspace_id)
        .bind(member_id)
        .execute(db)
        .await?;
    // Invitations they sent go too, so an admin on the way out cannot leave a
    // door open for a second address of their own.
    sqlx::query(r#"DELETE FROM invite WHERE workspace_id=$1 AND invited_by_id=$2 AND accepted_at IS NULL"#)
        .bind(workspace_id)
        .bind(member_id)
        .execute(db)
        .await?;
    Ok(n > 0)
}

pub async fn create_invite(db: &Db, workspace_id: i64, email: &str, role: &str, invited_by: i64, token: &str) -> Result<InviteRow> {
    let email = email.trim().to_lowercase();
    // One live invite per address per workspace: re-inviting refreshes the
    // token rather than leaving two valid links in the world.
    sqlx::query(r#"DELETE FROM invite WHERE workspace_id=$1 AND email=$2 AND accepted_at IS NULL"#)
        .bind(workspace_id)
        .bind(&email)
        .execute(db)
        .await?;
    let row = sqlx::query(
        r#"INSERT INTO invite (workspace_id,email,role,token,invited_by_id)
           VALUES ($1,$2,$3,$4,$5)
           RETURNING invite_id,email,role,token,created_at,expires_at"#,
    )
    .bind(workspace_id)
    .bind(&email)
    .bind(role)
    .bind(token)
    .bind(invited_by)
    .fetch_one(db)
    .await?;
    Ok(InviteRow {
        invite_id: row.get(0),
        email: row.get(1),
        role: row.get(2),
        token: row.get(3),
        created_at: row.get::<DateTime<Utc>, _>(4).to_rfc3339(),
        expires_at: row.get::<DateTime<Utc>, _>(5).to_rfc3339(),
    })
}

pub async fn list_invites(db: &Db, workspace_id: i64) -> Result<Vec<InviteRow>> {
    let rows = sqlx::query(
        r#"SELECT invite_id,email,role,token,created_at,expires_at FROM invite
           WHERE workspace_id=$1 AND accepted_at IS NULL AND expires_at > now() ORDER BY created_at DESC"#,
    )
    .bind(workspace_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| InviteRow {
            invite_id: r.get(0),
            email: r.get(1),
            role: r.get(2),
            token: r.get(3),
            created_at: r.get::<DateTime<Utc>, _>(4).to_rfc3339(),
            expires_at: r.get::<DateTime<Utc>, _>(5).to_rfc3339(),
        })
        .collect())
}

pub async fn revoke_invite(db: &Db, workspace_id: i64, invite_id: i64) -> Result<bool> {
    let n = sqlx::query(r#"DELETE FROM invite WHERE workspace_id=$1 AND invite_id=$2 AND accepted_at IS NULL"#)
        .bind(workspace_id)
        .bind(invite_id)
        .execute(db)
        .await?
        .rows_affected();
    Ok(n > 0)
}

/// A live invitation, by token: unaccepted, unexpired, with the workspace's
/// name for the "join X" screen.
pub async fn invite_by_token(db: &Db, token: &str) -> Result<Option<(i64, String, String, String)>> {
    let row = sqlx::query(
        &format!(
            r#"SELECT i.workspace_id, i.email, i.role, {WORKSPACE_NAME}
                 FROM invite i JOIN account a ON a.account_id = i.workspace_id
                WHERE i.token=$1 AND i.accepted_at IS NULL AND i.expires_at > now()"#
        ),
    )
    .bind(token)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| (r.get(0), r.get(1), r.get(2), r.get(3))))
}

/// Marks an invitation used. Single-use by construction: the row can only go
/// from unaccepted to accepted once.
pub async fn accept_invite(db: &Db, token: &str, account_id: i64) -> Result<bool> {
    let n = sqlx::query(
        r#"UPDATE invite SET accepted_at=now(), accepted_by_id=$2
           WHERE token=$1 AND accepted_at IS NULL AND expires_at > now()"#,
    )
    .bind(token)
    .bind(account_id)
    .execute(db)
    .await?
    .rows_affected();
    Ok(n > 0)
}

// ---------------------------------------------------------------------------
// The waitlist: who may create an account while sign-up is invite-only
// ---------------------------------------------------------------------------

/// One person on the waitlist, as the admin sees them. The token is never
/// here: only its hash is stored, and only the email ever carried it.
#[derive(Debug, Clone, Serialize)]
pub struct WaitlistRow {
    pub waitlist_id: i64,
    pub email: String,
    pub name: String,
    pub note: String,
    pub status: String,
    pub requested_at: Option<String>,
    pub invited_at: Option<String>,
    pub invited_by: String,
    pub invite_expires_at: Option<String>,
    pub joined_at: Option<String>,
    pub account_id: Option<i64>,
    pub created_at: String,
    /// Free credit to grant once they have a verified account; 0 = none.
    pub signup_credit_usd: f64,
    pub signup_credit_applied_at: Option<String>,
    /// The last reminder that their invitation is waiting, and how many since
    /// it was sent.
    pub reminded_at: Option<String>,
    pub reminders: i32,
}

/// The secret a sign-up invitation link carries. 256 bits, so it cannot be
/// guessed, and prefixed so one found in a log is recognisable for what it is.
pub fn new_invite_token() -> String {
    let mut buf = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut buf);
    format!("hwi_{}", hex::encode(buf))
}

/// How long a sign-up invitation stays good.
pub const SIGNUP_INVITE_DAYS: i64 = 14;

const WAITLIST_COLS: &str = "waitlist_id,email,name,note,status,requested_at,invited_at,invited_by,invite_expires_at,joined_at,account_id,created_at,signup_credit_micros,signup_credit_applied_at,reminded_at,reminders";

fn waitlist_from(r: &sqlx::postgres::PgRow) -> WaitlistRow {
    let at = |i: usize| r.get::<Option<DateTime<Utc>>, _>(i).map(|d| d.to_rfc3339());
    WaitlistRow {
        waitlist_id: r.get(0),
        email: r.get(1),
        name: r.get(2),
        note: r.get(3),
        status: r.get(4),
        requested_at: at(5),
        invited_at: at(6),
        invited_by: r.get(7),
        invite_expires_at: at(8),
        joined_at: at(9),
        account_id: r.get(10),
        created_at: r.get::<DateTime<Utc>, _>(11).to_rfc3339(),
        signup_credit_usd: r.get::<i64, _>(12) as f64 / 1e6,
        signup_credit_applied_at: at(13),
        reminded_at: at(14),
        reminders: r.get(15),
    }
}

/// Put someone on the waitlist from the sign-up page. Returns whether they are
/// new to it — the caller sends the "you're on the list" email only then, so
/// submitting the form twice cannot be used to mail an address twice.
///
/// Someone already invited, joined or declined is left exactly as they are: a
/// form anyone can fill in must not be able to reset a decision an operator
/// made.
pub async fn join_waitlist(db: &Db, email: &str, name: &str, note: &str, ip: &str) -> Result<bool> {
    let email = email.trim().to_lowercase();
    let inserted: Option<i64> = sqlx::query_scalar(
        r#"INSERT INTO waitlist (email,name,note,status,requested_at,requested_ip)
           VALUES ($1,$2,$3,'waiting',now(),$4)
           ON CONFLICT (email) DO NOTHING RETURNING waitlist_id"#,
    )
    .bind(&email)
    .bind(name.trim())
    .bind(note.trim())
    .bind(ip)
    .fetch_optional(db)
    .await?;
    if inserted.is_some() {
        return Ok(true);
    }
    // Asking again while still waiting refreshes what they told us.
    sqlx::query(
        r#"UPDATE waitlist SET name=CASE WHEN $2<>'' THEN $2 ELSE name END,
                                note=CASE WHEN $3<>'' THEN $3 ELSE note END
           WHERE email=$1 AND status='waiting'"#,
    )
    .bind(&email)
    .bind(name.trim())
    .bind(note.trim())
    .execute(db)
    .await?;
    Ok(false)
}

/// Everyone on the list, the people waiting first and then newest first.
pub async fn list_waitlist(db: &Db, limit: i64) -> Result<Vec<WaitlistRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {WAITLIST_COLS} FROM waitlist
           ORDER BY (status='waiting') DESC, created_at DESC LIMIT $1"#
    ))
    .bind(limit.clamp(1, 2000))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(waitlist_from).collect())
}

/// How long after the account is verified its promised credit lands.
pub const SIGNUP_CREDIT_AFTER_SECONDS: i64 = 60;

/// Promise (or with 0, withdraw) free credit for when this address signs up.
/// `false` when it was already granted: that cannot be changed here.
pub async fn set_signup_credit(db: &Db, waitlist_id: i64, usd_micros: i64) -> Result<bool> {
    let n = sqlx::query("UPDATE waitlist SET signup_credit_micros=$2 WHERE waitlist_id=$1 AND signup_credit_applied_at IS NULL")
        .bind(waitlist_id)
        .bind(usd_micros.max(0))
        .execute(db)
        .await?
        .rows_affected();
    Ok(n > 0)
}

/// Promised credit now due: the address has an account that has been verified
/// for a minute. Matched by address, not by the invitation being used, so it
/// holds however they signed up. (waitlist id, account, micros, who promised).
pub async fn due_signup_credit(db: &Db) -> Result<Vec<(i64, i64, i64, String)>> {
    let rows = sqlx::query(
        r#"SELECT w.waitlist_id, a.account_id, w.signup_credit_micros, w.invited_by
           FROM waitlist w JOIN account a ON a.email = w.email
           WHERE w.signup_credit_micros > 0 AND w.signup_credit_applied_at IS NULL
             AND a.email_verified_at <= now() - make_interval(secs => $1::double precision)
           ORDER BY w.waitlist_id LIMIT 50"#,
    )
    .bind(SIGNUP_CREDIT_AFTER_SECONDS as f64)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1), r.get(2), r.get(3))).collect())
}

/// Grant one row's promised credit. Once per row whatever happens: the
/// grant's reference is the row's id (`apply_credit` refuses a repeat), and
/// the row is marked after. `true` = credit was added just now.
pub async fn grant_signup_credit(db: &Db, waitlist_id: i64, account_id: i64, usd_micros: i64, operator: &str) -> Result<bool> {
    let added = apply_credit(db, account_id, usd_micros, &format!("signup_grant_{waitlist_id}"), "grant", SIGNUP_CREDIT_NOTE, operator).await?;
    sqlx::query("UPDATE waitlist SET signup_credit_applied_at=now() WHERE waitlist_id=$1 AND signup_credit_applied_at IS NULL")
        .bind(waitlist_id)
        .execute(db)
        .await?;
    Ok(added)
}

/// The note on a sign-up grant, in the ledger and in the "credit added" email.
pub const SIGNUP_CREDIT_NOTE: &str = "Welcome to Huntwell. Here is some credit to try it out.";

pub async fn get_waitlist(db: &Db, waitlist_id: i64) -> Result<Option<WaitlistRow>> {
    let row = sqlx::query(&format!("SELECT {WAITLIST_COLS} FROM waitlist WHERE waitlist_id=$1"))
        .bind(waitlist_id)
        .fetch_optional(db)
        .await?;
    Ok(row.as_ref().map(waitlist_from))
}

/// Invite an address to sign up: a new row for someone an operator named, or
/// an existing one approved off the list. Either way a fresh token replaces any
/// earlier one, so re-sending an invite leaves exactly one live link.
///
/// Refuses someone who already joined — they have an account, and a second
/// invite would only confuse them.
pub async fn invite_to_signup(
    db: &Db,
    email: &str,
    name: &str,
    operator: &str,
    token_hash: &str,
    valid_days: i64,
) -> Result<WaitlistRow> {
    let email = email.trim().to_lowercase();
    if find_account_by_email(db, &email).await?.is_some_and(|a| a.email_verified_at.is_some()) {
        bail!("{email} already has an account");
    }
    let row = sqlx::query(&format!(
        r#"INSERT INTO waitlist (email,name,status,invited_at,invited_by,invite_token_hash,invite_expires_at)
           VALUES ($1,$2,'invited',now(),$3,$4,now() + make_interval(days => $5::int))
           ON CONFLICT (email) DO UPDATE SET
             status='invited', invited_at=now(), invited_by=excluded.invited_by,
             invite_token_hash=excluded.invite_token_hash, invite_expires_at=excluded.invite_expires_at,
             name=CASE WHEN excluded.name<>'' THEN excluded.name ELSE waitlist.name END,
             declined_at=NULL, reminded_at=NULL, reminders=0
           WHERE waitlist.status<>'joined'
           RETURNING {WAITLIST_COLS}"#
    ))
    .bind(&email)
    .bind(name.trim())
    .bind(operator)
    .bind(token_hash)
    .bind(valid_days.clamp(1, 90) as i32)
    .fetch_optional(db)
    .await?;
    row.as_ref().map(waitlist_from).ok_or_else(|| anyhow!("{email} has already joined"))
}

/// Remind someone that their invitation is waiting. Only an invited row: the
/// link in the reminder is a new one (the token of the old one was never kept,
/// only its hash), good for the full time again, and the earlier link stops
/// working. `None` when the row is not an open invitation.
pub async fn remind_signup(db: &Db, waitlist_id: i64, token_hash: &str, valid_days: i64) -> Result<Option<WaitlistRow>> {
    let row = sqlx::query(&format!(
        r#"UPDATE waitlist SET invite_token_hash=$2, invite_expires_at=now() + make_interval(days => $3::int),
                               reminded_at=now(), reminders=reminders+1
           WHERE waitlist_id=$1 AND status='invited'
           RETURNING {WAITLIST_COLS}"#
    ))
    .bind(waitlist_id)
    .bind(token_hash)
    .bind(valid_days.clamp(1, 90) as i32)
    .fetch_optional(db)
    .await?;
    Ok(row.as_ref().map(waitlist_from))
}

/// Turn someone down. They are not told, and a later sign-up request from the
/// same address does not put them back in the queue — an operator can still
/// invite them by hand if minds change.
pub async fn decline_waitlist(db: &Db, waitlist_id: i64) -> Result<bool> {
    let n = sqlx::query(
        r#"UPDATE waitlist SET status='declined', declined_at=now(), invite_token_hash=NULL
           WHERE waitlist_id=$1 AND status IN ('waiting','invited')"#,
    )
    .bind(waitlist_id)
    .execute(db)
    .await?
    .rows_affected();
    Ok(n > 0)
}

/// The live invitation a sign-up link carries: its address and the name the
/// operator gave, if the token is current and unused.
pub async fn signup_invite(db: &Db, token_hash: &str) -> Result<Option<(String, String)>> {
    let row = sqlx::query(
        r#"SELECT email,name FROM waitlist
           WHERE invite_token_hash=$1 AND status='invited' AND invite_expires_at > now()"#,
    )
    .bind(token_hash)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// What deleting an account came to.
#[derive(Debug)]
pub enum Purge {
    NotFound,
    /// Runs still queued or going; deleting under them would leave a process
    /// writing rows for an account that no longer exists.
    Busy(i64),
    Done {
        email: String,
        plans: i64,
        /// Asset bytes in the object store — the caller removes them once the
        /// rows are gone, since a store call cannot join the transaction.
        object_keys: Vec<String>,
    },
}

/// Delete an account and everything it owns, in one transaction. Unrecoverable.
///
/// Most tables do not cascade from `account` (they key on `plan_id`, or carry
/// `account_id` as provenance), so each is named here. The workspace goes too:
/// teammates lose access to it, and whatever this person made or joined in
/// other workspaces is detached — their memberships and the API keys they made
/// there are removed, drafts they wrote there stay with that workspace.
pub async fn purge_account(db: &Db, account_id: i64) -> Result<Purge> {
    let mut tx = db.begin().await?;
    let Some(email) = sqlx::query_scalar::<_, String>(r#"SELECT email FROM account WHERE account_id=$1 FOR UPDATE"#)
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(Purge::NotFound);
    };
    let busy: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM execution WHERE account_id=$1 AND status IN ('queued','running')"#)
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
    if busy > 0 {
        return Ok(Purge::Busy(busy));
    }
    let object_keys: Vec<String> = sqlx::query_scalar(r#"SELECT DISTINCT object_key FROM asset WHERE account_id=$1 AND object_key <> ''"#)
        .bind(account_id)
        .fetch_all(&mut *tx)
        .await?;
    let plans: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM plan WHERE account_id=$1"#).bind(account_id).fetch_one(&mut *tx).await?;

    // In order: rows that reference executions or plans without a foreign key
    // first, then the plans (which cascade to runs, results, files, logs and
    // the search's memory), then everything else keyed on the account.
    const STEPS: &[&str] = &[
        r#"DELETE FROM route_log WHERE execution_id IN (SELECT execution_id FROM execution WHERE account_id=$1)"#,
        r#"UPDATE account SET active_workspace_id=NULL WHERE active_workspace_id=$1"#,
        r#"DELETE FROM membership WHERE workspace_id=$1 OR member_id=$1"#,
        r#"DELETE FROM invite WHERE workspace_id=$1"#,
        r#"DELETE FROM api_key WHERE account_id=$1 OR created_by=$1"#,
        r#"DELETE FROM api_audit WHERE account_id=$1"#,
        r#"DELETE FROM extension_grant WHERE account_id=$1 OR person_id=$1"#,
        r#"UPDATE outreach_version SET created_by=NULL WHERE created_by=$1 AND account_id<>$1"#,
        r#"DELETE FROM outreach_version WHERE account_id=$1"#,
        r#"DELETE FROM outreach WHERE account_id=$1"#,
        r#"DELETE FROM outreach_profile WHERE account_id=$1"#,
        r#"DELETE FROM chat WHERE account_id=$1 OR created_by=$1"#,
        r#"DELETE FROM email_guess WHERE account_id=$1 OR created_by=$1"#,
        r#"DELETE FROM crm_push WHERE account_id=$1"#,
        r#"DELETE FROM plan_crm WHERE account_id=$1"#,
        r#"DELETE FROM crm_connection WHERE account_id=$1"#,
        r#"DELETE FROM contact_activity WHERE account_id=$1"#,
        r#"DELETE FROM contact WHERE account_id=$1"#,
        r#"DELETE FROM support_conversation WHERE account_id=$1"#,
        r#"UPDATE support_conversation SET workspace_id=NULL WHERE workspace_id=$1"#,
        r#"DELETE FROM plan WHERE account_id=$1"#,
        // Belt and braces: anything still carrying the account's id after its
        // plans went.
        r#"DELETE FROM execution WHERE account_id=$1"#,
        r#"DELETE FROM prospect WHERE account_id=$1"#,
        r#"DELETE FROM artifact WHERE account_id=$1"#,
        r#"DELETE FROM report WHERE account_id=$1"#,
        r#"DELETE FROM asset WHERE account_id=$1"#,
        r#"DELETE FROM watched_page WHERE account_id=$1"#,
        r#"DELETE FROM slack_outbox WHERE account_id=$1"#,
        r#"DELETE FROM account_browser WHERE account_id=$1"#,
        r#"DELETE FROM account_usage WHERE account_id=$1"#,
        r#"DELETE FROM billing_event WHERE account_id=$1"#,
        r#"DELETE FROM credit_purchase WHERE account_id=$1"#,
        r#"DELETE FROM mail_outbox WHERE account_id=$1"#,
        r#"DELETE FROM session WHERE account_id=$1"#,
        r#"DELETE FROM account WHERE account_id=$1"#,
    ];
    for sql in STEPS {
        sqlx::query(sql).bind(account_id).execute(&mut *tx).await.with_context(|| format!("purging account {account_id}: {sql}"))?;
    }
    // Their place on the waitlist, by account and by address, so the address
    // could ask again rather than show as already joined.
    sqlx::query(r#"DELETE FROM waitlist WHERE account_id=$1 OR lower(email)=lower($2)"#)
        .bind(account_id)
        .bind(&email)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Purge::Done { email, plans, object_keys })
}

/// Remove one waitlist request that never became an account.
pub async fn delete_waitlist(db: &Db, waitlist_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"DELETE FROM waitlist WHERE waitlist_id=$1"#).bind(waitlist_id).execute(db).await?.rows_affected() > 0)
}

/// The invitation was used: the account exists. The token goes with it, so the
/// link is dead from here on.
pub async fn mark_waitlist_joined(db: &Db, email: &str, account_id: i64) -> Result<()> {
    sqlx::query(
        r#"UPDATE waitlist SET status='joined', joined_at=now(), account_id=$2, invite_token_hash=NULL
           WHERE email=$1"#,
    )
    .bind(email.trim().to_lowercase())
    .bind(account_id)
    .execute(db)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// The knowledge graph: what led to what, and what each angle cost
// ---------------------------------------------------------------------------

/// One edge of a plan's graph, as the canvas draws it.
#[derive(Debug, Clone, Serialize)]
pub struct GraphEdge {
    pub from_kind: String,
    pub from: String,
    pub to_kind: String,
    pub to: String,
    pub weight: i32,
    /// Where this edge falls in the plan's traversal — what the path is drawn
    /// along, and what colours it.
    pub seq: i64,
}

/// Records that `from` led to `to`. Seeing it again thickens the edge rather
/// than adding another one.
pub async fn record_edge(
    db: &Db,
    plan_id: i64,
    execution_id: Option<i64>,
    from_kind: &str,
    from_key: &str,
    to_kind: &str,
    to_key: &str,
) -> Result<()> {
    if from_key.trim().is_empty() || to_key.trim().is_empty() {
        return Ok(());
    }
    sqlx::query(
        // Seq is the plan's own traversal counter: this is the nth way it went.
        // An edge walked again keeps the place it first had.
        r#"INSERT INTO trail_edge (plan_id,from_kind,from_key,to_kind,to_key,execution_id,seq)
           VALUES ($1,$2,$3,$4,$5,$6,
                   (SELECT COALESCE(MAX(seq),0) + 1 FROM trail_edge WHERE plan_id=$1))
           ON CONFLICT (plan_id,from_kind,from_key,to_kind,to_key)
           DO UPDATE SET weight = trail_edge.weight + 1, last_seen_at = now()"#,
    )
    .bind(plan_id)
    .bind(from_kind)
    .bind(from_key)
    .bind(to_kind)
    .bind(to_key)
    .bind(execution_id)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn list_edges(db: &Db, plan_id: i64, limit: i64) -> Result<Vec<GraphEdge>> {
    let rows = sqlx::query(
        // In traversal order: the graph is a path before it is a picture.
        r#"SELECT from_kind,from_key,to_kind,to_key,weight,seq FROM trail_edge
           WHERE plan_id=$1 ORDER BY seq, created_at LIMIT $2"#,
    )
    .bind(plan_id)
    .bind(limit.clamp(1, 5000))
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| GraphEdge {
            from_kind: r.get(0),
            from: r.get(1),
            to_kind: r.get(2),
            to: r.get(3),
            weight: r.get(4),
            seq: r.get(5),
        })
        .collect())
}

/// The results a plan has stored, as graph nodes: whatever kind it collects.
#[derive(Debug, Clone, Serialize)]
pub struct ResultNode {
    pub key: String,
    pub label: String,
    pub sub: String,
}

pub async fn list_result_nodes(db: &Db, plan_id: i64, limit: i64) -> Result<Vec<ResultNode>> {
    let rows = sqlx::query(
        r#"SELECT source_key, COALESCE(NULLIF(company,''), NULLIF(name,''), source_key), COALESCE(name,'')
             FROM prospect WHERE plan_id=$1 ORDER BY last_seen_utc DESC LIMIT $2"#,
    )
    .bind(plan_id)
    .bind(limit.clamp(1, 2000))
    .fetch_all(db)
    .await?;
    if !rows.is_empty() {
        return Ok(rows
            .iter()
            .map(|r| ResultNode { key: r.get(0), label: r.get(1), sub: r.get(2) })
            .collect());
    }
    // Artifact plans keep their rows elsewhere; a graph of an empty prospects
    // table would otherwise look like a plan that found nothing.
    let rows = sqlx::query(
        r#"SELECT source_key, COALESCE(NULLIF(title,''), source_key), ''
             FROM artifact WHERE plan_id=$1 ORDER BY last_seen_utc DESC LIMIT $2"#,
    )
    .bind(plan_id)
    .bind(limit.clamp(1, 2000))
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| ResultNode { key: r.get(0), label: r.get(1), sub: r.get(2) })
        .collect())
}

/// Credits the queries an iteration used with what it produced and what it
/// cost. Approximate by construction — the spend is split evenly across the
/// angles that were in play — and labelled as such wherever it is shown.
pub async fn attribute_query_yield(db: &Db, plan_id: i64, keys: &[String], new_rows: i64, tokens: i64) -> Result<()> {
    attribute_query_yield_inner(db, plan_id, keys, new_rows).await?;
    if keys.is_empty() || tokens <= 0 {
        return Ok(());
    }
    let each = tokens / keys.len() as i64;
    for k in keys {
        sqlx::query(r#"UPDATE search_query SET tokens=tokens+$3 WHERE plan_id=$1 AND query_key=$2"#)
            .bind(plan_id)
            .bind(k)
            .bind(each)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// Stamps first-run setup as finished. Idempotent: the first stamp wins, so a
/// user who reopens the dialog does not rewrite their own start date.
pub async fn mark_onboarded(db: &Db, account_id: i64) -> Result<()> {
    sqlx::query(r#"UPDATE account SET onboarded_at=now() WHERE account_id=$1 AND onboarded_at IS NULL"#)
        .bind(account_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn update_account_prefs(db: &Db, account_id: i64, display_name: &str, timezone: &str, tz_auto: bool, theme: &str) -> Result<()> {
    sqlx::query(r#"UPDATE account SET display_name=$2, timezone=$3, timezone_auto=$4, theme=$5 WHERE account_id=$1"#)
        .bind(account_id)
        .bind(display_name.trim())
        .bind(timezone.trim())
        .bind(tz_auto)
        .bind(theme.trim())
        .execute(db)
        .await?;
    Ok(())
}

/// Advanced mode on or off for one person (see account.sql).
pub async fn set_advanced(db: &Db, account_id: i64, on: bool) -> Result<()> {
    sqlx::query(r#"UPDATE account SET advanced=$2 WHERE account_id=$1"#)
        .bind(account_id)
        .bind(on)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn create_session(db: &Db, account_id: i64, token_hash: &str, ttl_hours: i64, user_agent: &str) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO session (token_hash,account_id,expires_at,user_agent)
           VALUES ($1,$2, now() + make_interval(hours => $3), $4)"#,
    )
    .bind(token_hash)
    .bind(account_id)
    .bind(ttl_hours as i32)
    .bind(user_agent.chars().take(400).collect::<String>())
    .execute(db)
    .await?;
    sqlx::query(r#"UPDATE account SET last_login_at = now() WHERE account_id = $1"#)
        .bind(account_id)
        .execute(db)
        .await?;
    Ok(())
}

/// The account a live session belongs to, touching LastSeenAt on the way.
pub async fn session_account(db: &Db, token_hash: &str) -> Result<Option<Account>> {
    let row = sqlx::query(&format!(
        r#"UPDATE session s SET last_seen_at = now()
           FROM account a
           WHERE s.token_hash = $1 AND s.expires_at > now() AND a.account_id = s.account_id
           RETURNING a.account_id, a.email, a.display_name, a.cognito_sub, a.timezone, a.timezone_auto, a.theme, a.created_at, a.onboarded_at, a.active_workspace_id, a.email_verified_at, a.mfa_enabled_at, a.workspace_name, a.enabled_kinds, a.platform_ack_at, a.platform_ack_by, a.platform_ack_text, a.connected_logins, a.advanced, a.home_background"#
    ))
    .bind(token_hash)
    .fetch_optional(db)
    .await?;
    row.map(|r| Account::from_row(&r).map_err(Into::into)).transpose()
}

pub async fn delete_session(db: &Db, token_hash: &str) -> Result<()> {
    sqlx::query(r#"DELETE FROM session WHERE token_hash = $1"#).bind(token_hash).execute(db).await?;
    Ok(())
}

/// End every session of an account but the one making the request.
pub async fn delete_other_sessions(db: &Db, account_id: i64, keep_token_hash: &str) -> Result<u64> {
    Ok(sqlx::query(r#"DELETE FROM session WHERE account_id = $1 AND token_hash <> $2"#)
        .bind(account_id)
        .bind(keep_token_hash)
        .execute(db)
        .await?
        .rows_affected())
}

pub async fn delete_expired_sessions(db: &Db) -> Result<u64> {
    Ok(sqlx::query(r#"DELETE FROM session WHERE expires_at <= now()"#).execute(db).await?.rows_affected())
}

// ---------------------------------------------------------------------------
// Plans (the original SourceConfig)
// ---------------------------------------------------------------------------

/// A plan, as the API and the pipeline see it. Serde names are PascalCase so
/// the prompt-authoring code and the UI's field names match the original.
#[derive(Debug, Clone, Default, Serialize, Deserialize, FromRow)]
pub struct SourceConfig {
    #[serde(rename = "PlanId", default)]
    pub plan_id: i64,
    #[serde(skip)]
    pub account_id: i64,
    #[serde(rename = "Source")]
    pub source: String,
    /// The brief in the user's own words. The only prose about a plan the UI
    /// shows — the prompts behind it are never sent to a browser.
    #[serde(rename = "Description", default)]
    pub description: String,
    #[serde(rename = "PlanType", default)]
    pub plan_type: String,
    /// What this plan produces: 'prospects' (default; empty means prospects),
    /// 'artifacts' (custom rows), 'report' (one document) or 'assets' (files).
    #[serde(rename = "Kind", default)]
    pub kind: String,
    /// For 'artifacts' plans: JSON array of {key,label,type,role} column specs.
    #[serde(rename = "FieldsSchemaJson", default)]
    pub fields_schema_json: String,
    /// The columns are the person's own (see `plan.custom_columns`). Set
    /// through `set_custom_columns`, never by `save_plan`, so no edit clears it.
    #[serde(rename = "CustomColumns", default)]
    #[sqlx(default)]
    pub custom_columns: bool,
    /// What a result must have to be kept (see `plan.require_contact`,
    /// `crate::require`). Set through `set_require_contact`, never by
    /// `save_plan`.
    #[serde(rename = "RequireContact", default)]
    #[sqlx(default)]
    pub require_contact: String,
    /// For 'report' and 'assets' plans: what the run is about (one company,
    /// person or topic). Unused by the row kinds.
    #[serde(rename = "Subject", default)]
    pub subject: String,
    #[serde(rename = "ScrapePrompt")]
    pub scrape_prompt: String,
    #[serde(rename = "EnrichPrompt", default)]
    pub enrich_prompt: String,
    #[serde(rename = "PlannerPrompt", default)]
    pub planner_prompt: String,
    #[serde(rename = "SourceKeyTmpl", default)]
    pub source_key_tmpl: String,
    #[serde(rename = "NameTmpl", default)]
    pub name_tmpl: String,
    #[serde(rename = "TitleTmpl", default)]
    pub title_tmpl: String,
    #[serde(rename = "CompanyTmpl", default)]
    pub company_tmpl: String,
    #[serde(rename = "IndustryTmpl", default)]
    pub industry_tmpl: String,
    #[serde(rename = "EmailTmpl", default)]
    pub email_tmpl: String,
    #[serde(rename = "EmailStatusTmpl", default)]
    pub email_status_tmpl: String,
    #[serde(rename = "PhoneTmpl", default)]
    pub phone_tmpl: String,
    #[serde(rename = "WebsiteTmpl", default)]
    pub website_tmpl: String,
    #[serde(rename = "LinkedInTmpl", default)]
    pub linkedin_tmpl: String,
    #[serde(rename = "LocationTmpl", default)]
    pub location_tmpl: String,
    #[serde(rename = "NotesTmpl", default)]
    pub notes_tmpl: String,
    #[serde(rename = "EstimatedValueTmpl", default)]
    pub estimated_value_tmpl: String,
    #[serde(rename = "MinValue", default)]
    pub min_value: i64,
    #[serde(rename = "Learn", default)]
    pub learn: bool,
    #[serde(rename = "Iterations", default = "one")]
    pub iterations: i32,
    #[serde(rename = "MaxNoProgress", default = "two")]
    pub max_no_progress: i32,
    #[serde(rename = "KnownLimit", default = "sixty")]
    pub known_limit: i32,
    /// 'drafting' | 'ready' | 'failed' — see the column comment. Serialized so
    /// the UI can show a plan being built.
    #[serde(rename = "DraftStatus", default)]
    pub draft_status: String,
    /// How hard a run tries: 'quick' | 'normal' | 'thorough' | 'exhaustive'.
    /// The iteration count and the zero-yield limit are derived from it.
    #[serde(rename = "Effort", default)]
    pub effort: String,
    #[serde(rename = "TargetProspects", default)]
    pub target_prospects: i32,
    #[serde(rename = "FreeAgent", default)]
    pub free_agent: bool,
    #[serde(rename = "Favorite", default)]
    pub favorite: bool,
    #[serde(rename = "Model", default)]
    pub model: String,
    /// Per-stage Cursor `--model` ids. Empty falls back to `model`, then the
    /// install default. Search / research / find-files share scrape.
    #[serde(rename = "ModelScrape", default)]
    pub model_scrape: String,
    #[serde(rename = "ModelEnrich", default)]
    pub model_enrich: String,
    #[serde(rename = "ModelPlanner", default)]
    pub model_planner: String,
    #[serde(rename = "SeedVarsJSON", default = "empty_obj")]
    pub seed_vars_json: String,
    #[serde(rename = "AllowHosts", default)]
    pub allow_hosts: String,
    /// Websites to search first, comma-separated. Steering, not containment:
    /// see `allow_hosts` for the fence that ends a run.
    #[serde(rename = "Sites", default)]
    pub sites: String,
    /// Email the owner when a run finds rows this plan had not seen before.
    #[serde(rename = "AlertEmail", default)]
    pub alert_email: bool,
    #[serde(rename = "ScheduleEnabled", default)]
    pub schedule_enabled: bool,
    #[serde(rename = "ScheduleTime", default)]
    pub schedule_time: String,
    #[serde(rename = "ScheduleDays", default)]
    pub schedule_days: String,
    /// Derived; server-owned.
    #[serde(rename = "NextRunAt", default, skip_deserializing)]
    pub next_run_at: Option<DateTime<Utc>>,
    #[serde(rename = "LastScheduledAt", default, skip_deserializing)]
    pub last_scheduled_at: Option<DateTime<Utc>>,
    #[serde(rename = "UpdatedAt", default, skip_deserializing)]
    pub updated_at: Option<DateTime<Utc>>,
    /// When the plan was made: where a plan never run sits in the list.
    #[serde(rename = "CreatedAt", default, skip_deserializing)]
    #[sqlx(default)]
    pub created_at: Option<DateTime<Utc>>,
}

fn one() -> i32 {
    1
}
fn two() -> i32 {
    2
}
/// The exclusion sample replayed into a scrape prompt. Short on purpose: the
/// agent's `prospect_known` tool screens a whole results page against the full
/// record in one call, so a long inlined list is a second copy nobody reads.
fn sixty() -> i32 {
    60
}
fn empty_obj() -> String {
    "{}".into()
}

/// What a plan produces. The stored `Kind` string maps here; anything
/// unrecognised (including empty) is the original default, prospects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    /// People or companies to contact.
    Prospects,
    /// Rows with a user-defined column schema.
    Artifacts,
    /// One synthesized narrative document about a subject.
    Report,
    /// Files found about a subject, kept in the object store.
    Assets,
}

impl PlanKind {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "artifacts" => Self::Artifacts,
            "report" => Self::Report,
            "assets" => Self::Assets,
            _ => Self::Prospects,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Prospects => "prospects",
            Self::Artifacts => "artifacts",
            Self::Report => "report",
            Self::Assets => "assets",
        }
    }
}

impl SourceConfig {
    pub fn audience(&self) -> String {
        normalize_plan_type(&self.plan_type)
    }
    pub fn targets_individuals(&self) -> bool {
        is_individual(&self.plan_type)
    }
    pub fn kind_of(&self) -> PlanKind {
        PlanKind::parse(&self.kind)
    }
    /// The model this plan wants for one pipeline stage, if any.
    ///
    /// The per-stage column wins; the legacy all-stages `model` is the
    /// fallback so an old row still means what it used to. `None` leaves the
    /// choice to the install default, then to Cursor.
    pub fn stage_model(&self, stage: &str) -> Option<String> {
        let raw = match stage {
            "scrape" => self.model_scrape.as_str(),
            "enrich" => self.model_enrich.as_str(),
            "planner" => self.model_planner.as_str(),
            _ => "",
        };
        crate::agent::normalize_model(raw).or_else(|| crate::agent::normalize_model(&self.model))
    }
    /// True for custom-artifact plans (empty kind means the default, prospects).
    pub fn is_artifacts(&self) -> bool {
        self.kind_of() == PlanKind::Artifacts
    }
    pub fn seed_vars(&self) -> BTreeMap<String, Value> {
        serde_json::from_str::<BTreeMap<String, Value>>(&self.seed_vars_json).unwrap_or_default()
    }
}

/// The one definition of "this plan can run", so the API, the runner, the
/// pipeline and the UI cannot drift apart. Returns the reason it cannot.
///
/// Deliberately an exhaustive match: a kind that gains a requirement fails
/// loudly here instead of silently falling through to the prospects rules.
impl SourceConfig {
    /// Whether the plan's columns are the ones the person typed — flagged, or
    /// (for plans made before the flag) carrying the link that only typed
    /// columns ever get.
    pub fn has_custom_columns(&self) -> bool {
        self.custom_columns || crate::artifact::parse_schema(&self.fields_schema_json).iter().any(|f| f.is_internal())
    }
}

/// How many results a plan holds, of whatever its kind produces: the number
/// its page leads with.
pub async fn plan_result_count(db: &Db, account_id: i64, plan_id: i64) -> Result<i64> {
    let n: i64 = sqlx::query_scalar(
        r#"SELECT (CASE p.kind
                WHEN 'artifacts' THEN (SELECT count(*) FROM artifact a WHERE a.plan_id = p.plan_id)
                WHEN 'report'    THEN (SELECT count(*) FROM report rp WHERE rp.plan_id = p.plan_id)
                WHEN 'assets'    THEN (SELECT count(*) FROM asset f WHERE f.plan_id = p.plan_id)
                ELSE (SELECT count(*) FROM prospect pr WHERE pr.plan_id = p.plan_id)
              END)
           FROM plan p WHERE p.account_id = $1 AND p.plan_id = $2"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .fetch_optional(db)
    .await?
    .unwrap_or(0);
    Ok(n)
}

/// The workspace a plan belongs to. For the operator's console only, which
/// works across workspaces; never reached from a customer's request.
pub async fn plan_owner(db: &Db, plan_id: i64) -> Result<Option<i64>> {
    Ok(sqlx::query_scalar(r#"SELECT account_id FROM plan WHERE plan_id=$1"#).bind(plan_id).fetch_optional(db).await?)
}

/// What a result of this plan must have to be kept; `raw` as
/// `require::normalize` (or `require::AUTO`) wrote it.
pub async fn set_require_contact(db: &Db, account_id: i64, plan_id: i64, raw: &str) -> Result<()> {
    sqlx::query(r#"UPDATE plan SET require_contact=$3 WHERE account_id=$1 AND plan_id=$2"#)
        .bind(account_id)
        .bind(plan_id)
        .bind(raw)
        .execute(db)
        .await?;
    Ok(())
}

/// Mark a plan's columns as the person's own.
pub async fn set_custom_columns(db: &Db, account_id: i64, plan_id: i64, on: bool) -> Result<()> {
    sqlx::query(r#"UPDATE plan SET custom_columns=$3 WHERE account_id=$1 AND plan_id=$2"#)
        .bind(account_id)
        .bind(plan_id)
        .bind(on)
        .execute(db)
        .await?;
    Ok(())
}

pub fn plan_ready(sc: &SourceConfig) -> Result<(), String> {
    if sc.scrape_prompt.trim().is_empty() {
        return Err("a scrape prompt is required".into());
    }
    match sc.kind_of() {
        PlanKind::Prospects => {
            if sc.source_key_tmpl.trim().is_empty() {
                return Err("a source key template is required — it is the dedupe key".into());
            }
        }
        PlanKind::Artifacts => {
            if crate::artifact::parse_schema(&sc.fields_schema_json).is_empty() {
                return Err("a custom-artifact plan needs at least one column".into());
            }
        }
        // Report and assets are about one subject; the subject is the dedupe
        // key and the thing the research prompt is pointed at.
        PlanKind::Report | PlanKind::Assets => {
            if sc.subject.trim().is_empty() {
                return Err("a subject is required — what the run is about".into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod plan_model_tests {
    use super::*;

    #[test]
    fn a_stage_column_wins_over_the_legacy_all_stages_model() {
        let sc = SourceConfig {
            model: "composer-2.5".into(),
            model_scrape: "claude-sonnet-5".into(),
            ..Default::default()
        };
        assert_eq!(sc.stage_model("scrape").as_deref(), Some("claude-sonnet-5"));
        assert_eq!(sc.stage_model("enrich").as_deref(), Some("composer-2.5"));
        assert_eq!(sc.stage_model("planner").as_deref(), Some("composer-2.5"));
    }

    #[test]
    fn empty_means_the_install_default_not_a_literal() {
        let sc = SourceConfig::default();
        assert_eq!(sc.stage_model("scrape"), None);
    }
}

const PLAN_COLS: &str = r#"plan_id,account_id,source,description,plan_type,kind,fields_schema_json,subject,scrape_prompt,enrich_prompt,planner_prompt,
source_key_tmpl,name_tmpl,title_tmpl,company_tmpl,industry_tmpl,email_tmpl,email_status_tmpl,phone_tmpl,
website_tmpl,linkedin_tmpl,location_tmpl,notes_tmpl,estimated_value_tmpl,min_value,learn,iterations,max_no_progress,known_limit,
target_prospects,effort,draft_status,free_agent,favorite,model,model_scrape,model_enrich,model_planner,seed_vars_json,allow_hosts,sites,alert_email,schedule_enabled,schedule_time,
schedule_days,next_run_at,last_scheduled_at,updated_at,created_at,custom_columns,require_contact"#;

/// A plan plus the counts the plans grid shows.
#[derive(Debug, Clone, Serialize)]
pub struct PlanSummary {
    #[serde(flatten)]
    pub plan: SourceConfig,
    pub prospects: i64,
    pub executions: i64,
    /// Billable tokens this plan has spent across every run.
    pub tokens: i64,
    pub last_execution_at: String,
    pub last_execution_status: String,
    pub active_execution_id: Option<i64>,
}

pub async fn list_plans(db: &Db, account_id: i64) -> Result<Vec<PlanSummary>> {
    let rows = sqlx::query(&format!(
        // "prospects" is the plan card's result count: whatever this plan's
        // kind actually produces, so report and file plans don't read as empty.
        r#"SELECT {PLAN_COLS},
             (CASE p.kind
                WHEN 'artifacts' THEN (SELECT count(*) FROM artifact a WHERE a.plan_id = p.plan_id)
                WHEN 'report'    THEN (SELECT count(*) FROM report rp WHERE rp.plan_id = p.plan_id)
                WHEN 'assets'    THEN (SELECT count(*) FROM asset f WHERE f.plan_id = p.plan_id)
                ELSE (SELECT count(*) FROM prospect pr WHERE pr.plan_id = p.plan_id)
              END) AS prospects,
             (SELECT count(*) FROM execution r WHERE r.plan_id = p.plan_id) AS executions,
             -- What this plan has cost so far, so "getting expensive" can be
             -- read against its own history rather than in the abstract.
             -- ::bigint because SUM over bigint answers NUMERIC in Postgres,
             -- which does not decode into an i64.
             (SELECT COALESCE(SUM(r.input_tokens + r.output_tokens), 0)::bigint FROM execution r WHERE r.plan_id = p.plan_id) AS tokens,
             (SELECT r.started_at FROM execution r WHERE r.plan_id = p.plan_id ORDER BY r.execution_id DESC LIMIT 1) AS last_execution_at,
             (SELECT r.status FROM execution r WHERE r.plan_id = p.plan_id ORDER BY r.execution_id DESC LIMIT 1) AS last_execution_status,
             (SELECT r.execution_id FROM execution r WHERE r.plan_id = p.plan_id AND r.status IN ('queued','running') ORDER BY r.execution_id DESC LIMIT 1) AS active_execution_id
           FROM plan p WHERE account_id = $1 ORDER BY favorite DESC, lower(source)"#
    ))
    .bind(account_id)
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(PlanSummary {
                plan: SourceConfig::from_row(r)?,
                prospects: r.try_get("prospects")?,
                executions: r.try_get("executions")?,
                tokens: r.try_get("tokens")?,
                last_execution_at: ts(r.try_get("last_execution_at")?),
                last_execution_status: r.try_get::<Option<String>, _>("last_execution_status")?.unwrap_or_default(),
                active_execution_id: r.try_get("active_execution_id")?,
            })
        })
        .collect()
}

pub async fn get_plan(db: &Db, account_id: i64, plan_id: i64) -> Result<Option<SourceConfig>> {
    let row = sqlx::query(&format!(r#"SELECT {PLAN_COLS} FROM plan WHERE account_id = $1 AND plan_id = $2"#))
        .bind(account_id)
        .bind(plan_id)
        .fetch_optional(db)
        .await?;
    row.map(|r| SourceConfig::from_row(&r).map_err(Into::into)).transpose()
}

/// For the runner, which is handed a run id and derives the account from it.
pub async fn get_plan_unscoped(db: &Db, plan_id: i64) -> Result<Option<SourceConfig>> {
    let row = sqlx::query(&format!(r#"SELECT {PLAN_COLS} FROM plan WHERE plan_id = $1"#))
        .bind(plan_id)
        .fetch_optional(db)
        .await?;
    row.map(|r| SourceConfig::from_row(&r).map_err(Into::into)).transpose()
}

/// Where a plan is in being built. Unknown reads as 'ready', so a plan that
/// predates this column behaves as the finished thing it is.
pub fn normalize_draft_status(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        // Waiting for the planning service to pick it up. The UI treats this
        // exactly like "drafting" — from the user's side the plan is being
        // built; the difference is only which process is holding it.
        "queued" => "queued",
        "drafting" => "drafting",
        "failed" => "failed",
        _ => "ready",
    }
    .to_string()
}

/// Is this plan being built — queued for the planning service, or in its hands?
pub fn draft_in_progress(status: &str) -> bool {
    matches!(normalize_draft_status(status).as_str(), "queued" | "drafting")
}

/// The status as the outside world sees it.
///
/// 'queued' collapses to 'drafting': the difference is which process is holding
/// the plan, which is ours to know and no use to a caller. Keeping it internal
/// means the UI's polling and the documented `/v1` contract are unchanged by
/// whether a planning service is deployed.
/// Queue an email. This is what callers use instead of sending inline: it is a
/// single INSERT, it cannot fail because a provider is slow, and the row is the
/// record that the message is owed.
pub async fn queue_mail(
    db: &Db,
    account_id: Option<i64>,
    to: &str,
    kind: &str,
    email: &crate::mail::Email,
) -> Result<i64> {
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO mail_outbox (account_id,to_address,subject,html,text,kind)
           VALUES ($1,$2,$3,$4,$5,$6) RETURNING mail_id"#,
    )
    .bind(account_id)
    .bind(to)
    .bind(&email.subject)
    .bind(&email.html)
    .bind(&email.text)
    .bind(kind)
    .fetch_one(db)
    .await?;
    // The notification service polls, so it does not need this to find the row.
    // It is published for everything else: a listener that wants to count what
    // was sent to whom should not have to poll the same table to learn.
    crate::bus::publish(
        crate::bus::subject::MAIL_QUEUED,
        account_id,
        serde_json::json!({ "mail_id": id, "to": to, "kind": kind, "subject": email.subject }),
    )
    .await;
    Ok(id)
}

/// One message owed, as the notification service sees it.
pub struct OutboundMail {
    pub mail_id: i64,
    pub to: String,
    pub attempts: i32,
    pub email: crate::mail::Email,
}

/// Claim the next message that is owed and due.
///
/// `FOR UPDATE SKIP LOCKED` and the `NextAttemptAt` bump in the same statement:
/// claiming *is* scheduling the retry, so a service that dies mid-send leaves
/// the row due again shortly rather than locked forever. Sending is therefore
/// at-least-once — a crash after the provider accepted but before `SentAt` is
/// written sends twice. For mail that is the right side to err on.
pub async fn claim_due_mail(db: &Db, retry_after_seconds: i64) -> Result<Option<OutboundMail>> {
    let row = sqlx::query(
        r#"UPDATE mail_outbox
           SET attempts = attempts + 1,
               next_attempt_at = now() + make_interval(secs => $1::double precision)
           WHERE mail_id = (
               SELECT mail_id FROM mail_outbox
               WHERE sent_at IS NULL AND next_attempt_at <= now()
               ORDER BY next_attempt_at
               LIMIT 1
               FOR UPDATE SKIP LOCKED
           )
           RETURNING mail_id,to_address,subject,html,text,attempts"#,
    )
    .bind(retry_after_seconds as f64)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| OutboundMail {
        mail_id: r.get::<i64, _>("mail_id"),
        to: r.get::<String, _>("to_address"),
        attempts: r.get::<i32, _>("attempts"),
        email: crate::mail::Email {
            subject: r.get::<String, _>("subject"),
            html: r.get::<String, _>("html"),
            text: r.get::<String, _>("text"),
        },
    }))
}

pub async fn mark_mail_sent(db: &Db, mail_id: i64) -> Result<()> {
    sqlx::query(r#"UPDATE mail_outbox SET sent_at=now(), last_error='' WHERE mail_id=$1"#)
        .bind(mail_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Record why a send failed, and when to try again. `retry_in` of `None` gives
/// up: `SentAt` stays NULL so the row still reads as never sent, but
/// `NextAttemptAt` is pushed far enough out that nothing picks it up again.
pub async fn mark_mail_failed(db: &Db, mail_id: i64, err: &str, retry_in: Option<i64>) -> Result<()> {
    let secs = retry_in.unwrap_or(86_400 * 365) as f64;
    sqlx::query(
        r#"UPDATE mail_outbox
           SET last_error=$2, next_attempt_at = now() + make_interval(secs => $3::double precision)
           WHERE mail_id=$1"#,
    )
    .bind(mail_id)
    .bind(err.chars().take(500).collect::<String>())
    .bind(secs)
    .execute(db)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Slack: a plan's webhook settings and the posts owed for its runs
// ---------------------------------------------------------------------------

/// A plan's Slack settings. `webhook` is sealed; only `slack::open_webhook`
/// reads it, and only the hint derived from it ever reaches a browser.
#[derive(Debug, Clone, Default)]
pub struct PlanSlack {
    pub webhook: String,
    pub enabled: bool,
    pub layout: String,
    pub limit: i32,
    pub last_error: String,
    pub last_at: Option<DateTime<Utc>>,
}

pub async fn get_plan_slack(db: &Db, account_id: i64, plan_id: i64) -> Result<Option<PlanSlack>> {
    let row = sqlx::query(
        r#"SELECT slack_webhook, slack_enabled, slack_layout, slack_limit, slack_last_error, slack_last_at
           FROM plan WHERE account_id=$1 AND plan_id=$2"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| PlanSlack {
        webhook: r.get("slack_webhook"),
        enabled: r.get("slack_enabled"),
        layout: r.get("slack_layout"),
        limit: r.get("slack_limit"),
        last_error: r.get("slack_last_error"),
        last_at: r.get("slack_last_at"),
    }))
}

/// Save a plan's Slack settings. A new webhook clears the last delivery's
/// error: it was about the old one.
pub async fn set_plan_slack(db: &Db, account_id: i64, plan_id: i64, s: &PlanSlack, webhook_changed: bool) -> Result<()> {
    sqlx::query(
        r#"UPDATE plan SET slack_webhook=$3, slack_enabled=$4, slack_layout=$5, slack_limit=$6,
                  slack_last_error = CASE WHEN $7 THEN '' ELSE slack_last_error END,
                  slack_last_at    = CASE WHEN $7 THEN NULL ELSE slack_last_at END,
                  updated_at=now()
           WHERE account_id=$1 AND plan_id=$2"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .bind(&s.webhook)
    .bind(s.enabled)
    .bind(&s.layout)
    .bind(s.limit)
    .bind(webhook_changed)
    .execute(db)
    .await?;
    Ok(())
}

/// How the latest delivery to a plan's channel went ("" = it worked).
pub async fn record_slack_result(db: &Db, account_id: i64, plan_id: i64, err: &str) -> Result<()> {
    sqlx::query(r#"UPDATE plan SET slack_last_error=$3, slack_last_at=now() WHERE account_id=$1 AND plan_id=$2"#)
        .bind(account_id)
        .bind(plan_id)
        .bind(err.chars().take(300).collect::<String>())
        .execute(db)
        .await?;
    Ok(())
}

/// Owe a Slack post for a run's new rows — only when the plan has Slack on and
/// a webhook set, decided in the same statement so a run never needs to know
/// anything about the settings.
pub async fn queue_slack_post(db: &Db, account_id: i64, plan_id: i64, execution_id: i64, since: DateTime<Utc>) -> Result<Option<i64>> {
    Ok(sqlx::query_scalar(
        r#"INSERT INTO slack_outbox (account_id, plan_id, execution_id, since)
           SELECT account_id, plan_id, $3, $4 FROM plan
           WHERE account_id=$1 AND plan_id=$2 AND slack_enabled AND slack_webhook <> ''
           RETURNING slack_id"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .bind(execution_id)
    .bind(since)
    .fetch_optional(db)
    .await?)
}

#[derive(Debug, Clone)]
pub struct SlackPost {
    pub slack_id: i64,
    pub account_id: i64,
    pub plan_id: i64,
    pub since: DateTime<Utc>,
    /// The end of the window: when the run queued it.
    pub until: DateTime<Utc>,
    pub parts_sent: i32,
    pub attempts: i32,
}

/// Claim the next Slack post owed and due — the same lease-as-retry as
/// `claim_due_mail`, and like it, across every tenant.
pub async fn claim_due_slack(db: &Db, retry_after_seconds: i64) -> Result<Option<SlackPost>> {
    let row = sqlx::query(
        r#"UPDATE slack_outbox
           SET attempts = attempts + 1,
               next_attempt_at = now() + make_interval(secs => $1::double precision)
           WHERE slack_id = (
               SELECT slack_id FROM slack_outbox
               WHERE sent_at IS NULL AND next_attempt_at <= now()
               ORDER BY next_attempt_at
               LIMIT 1
               FOR UPDATE SKIP LOCKED
           )
           RETURNING slack_id, account_id, plan_id, since, created_at, parts_sent, attempts"#,
    )
    .bind(retry_after_seconds as f64)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| SlackPost {
        slack_id: r.get("slack_id"),
        account_id: r.get("account_id"),
        plan_id: r.get("plan_id"),
        since: r.get("since"),
        until: r.get("created_at"),
        parts_sent: r.get("parts_sent"),
        attempts: r.get("attempts"),
    }))
}

pub async fn mark_slack_parts(db: &Db, slack_id: i64, parts_sent: i32) -> Result<()> {
    sqlx::query(r#"UPDATE slack_outbox SET parts_sent=$2 WHERE slack_id=$1"#)
        .bind(slack_id)
        .bind(parts_sent)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn mark_slack_sent(db: &Db, slack_id: i64) -> Result<()> {
    sqlx::query(r#"UPDATE slack_outbox SET sent_at=now(), last_error='' WHERE slack_id=$1"#)
        .bind(slack_id)
        .execute(db)
        .await?;
    Ok(())
}

/// As `mark_mail_failed`: `None` gives up.
pub async fn mark_slack_failed(db: &Db, slack_id: i64, err: &str, retry_in: Option<i64>) -> Result<()> {
    let secs = retry_in.unwrap_or(86_400 * 365) as f64;
    sqlx::query(
        r#"UPDATE slack_outbox
           SET last_error=$2, next_attempt_at = now() + make_interval(secs => $3::double precision)
           WHERE slack_id=$1"#,
    )
    .bind(slack_id)
    .bind(err.chars().take(500).collect::<String>())
    .bind(secs)
    .execute(db)
    .await?;
    Ok(())
}

/// A plan's prospects first seen in `[since, until]`, oldest first.
pub async fn prospects_found_between(
    db: &Db,
    account_id: i64,
    plan_id: i64,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<ProspectRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {PROSPECT_COLS} FROM prospect pr JOIN plan p ON p.plan_id = pr.plan_id
           WHERE pr.account_id=$1 AND pr.plan_id=$2 AND pr.first_seen_utc >= $3 AND pr.first_seen_utc <= $4
           ORDER BY pr.prospect_id LIMIT $5"#
    ))
    .bind(account_id)
    .bind(plan_id)
    .bind(since)
    .bind(until)
    .bind(limit.clamp(1, 1000))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(ProspectRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

/// A plan's artifacts first seen in `[since, until]`, oldest first.
pub async fn artifacts_found_between(
    db: &Db,
    account_id: i64,
    plan_id: i64,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<ArtifactRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {ARTIFACT_COLS} FROM artifact a JOIN plan p ON p.plan_id = a.plan_id
           WHERE a.account_id=$1 AND a.plan_id=$2 AND a.first_seen_utc >= $3 AND a.first_seen_utc <= $4
           ORDER BY a.artifact_id LIMIT $5"#
    ))
    .bind(account_id)
    .bind(plan_id)
    .bind(since)
    .bind(until)
    .bind(limit.clamp(1, 1000))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(ArtifactRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

/// Titles of the reports or files a plan first saw in `[since, until]`.
pub async fn titles_found_between(
    db: &Db,
    account_id: i64,
    plan_id: i64,
    kind: &str,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<String>> {
    let sql = match kind {
        "report" => r#"SELECT title FROM report WHERE account_id=$1 AND plan_id=$2 AND first_seen_utc >= $3 AND first_seen_utc <= $4 ORDER BY report_id LIMIT $5"#,
        "assets" => r#"SELECT title FROM asset WHERE account_id=$1 AND plan_id=$2 AND first_seen_utc >= $3 AND first_seen_utc <= $4 ORDER BY asset_id LIMIT $5"#,
        _ => return Ok(Vec::new()),
    };
    Ok(sqlx::query_scalar(sql)
        .bind(account_id)
        .bind(plan_id)
        .bind(since)
        .bind(until)
        .bind(limit.clamp(1, 1000))
        .fetch_all(db)
        .await?)
}

pub fn public_draft_status(status: &str) -> String {
    match normalize_draft_status(status).as_str() {
        "queued" => "drafting".to_string(),
        other => other.to_string(),
    }
}

/// Moves a plan through drafting. Scoped by account like every other write.
pub async fn set_draft_status(db: &Db, account_id: i64, plan_id: i64, status: &str) -> Result<()> {
    sqlx::query(r#"UPDATE plan SET draft_status=$3, updated_at=now() WHERE account_id=$1 AND plan_id=$2"#)
        .bind(account_id)
        .bind(plan_id)
        .bind(normalize_draft_status(status))
        .execute(db)
        .await?;
    Ok(())
}

/// Queue a plan for the planning service, parking the brief on the row.
///
/// `adopt_name` rides inside the envelope rather than in its own column: it is
/// part of "what was asked for", and one column that either holds the whole
/// request or nothing is easier to reason about than two that can disagree.
pub async fn queue_draft(
    db: &Db,
    account_id: i64,
    plan_id: i64,
    req: &crate::plan_chat::PlanDraftRequest,
    adopt_name: bool,
) -> Result<()> {
    let envelope = serde_json::to_string(&serde_json::json!({
        "req": req,
        "adopt_name": adopt_name,
    }))?;
    sqlx::query(
        r#"UPDATE plan SET draft_status='queued', draft_request_json=$3, updated_at=now()
           WHERE account_id=$1 AND plan_id=$2"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .bind(envelope)
    .execute(db)
    .await?;
    Ok(())
}

/// Queue a redraft with no brief: the planning service rebuilds the request
/// from the plan itself. What `POST /drafts` and a rebuild both want.
pub async fn queue_draft_bare(db: &Db, account_id: i64, plan_id: i64) -> Result<()> {
    sqlx::query(
        r#"UPDATE plan SET draft_status='queued', draft_request_json='', updated_at=now()
           WHERE account_id=$1 AND plan_id=$2"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .execute(db)
    .await?;
    Ok(())
}

/// How many plans are waiting to be drafted.
pub async fn queued_draft_count(db: &Db) -> Result<i64> {
    Ok(sqlx::query_scalar(r#"SELECT count(*) FROM plan WHERE draft_status='queued'"#).fetch_one(db).await?)
}

/// One claimed draft: which plan, whose, and the brief that was queued with it.
pub struct ClaimedDraft {
    pub plan_id: i64,
    pub account_id: i64,
    /// `None` when the row carried no request — a redraft, which the planning
    /// service rebuilds from the plan itself.
    pub request: Option<crate::plan_chat::PlanDraftRequest>,
    pub adopt_name: bool,
}

/// Claim one queued plan for drafting, atomically.
///
/// `FOR UPDATE SKIP LOCKED` on the inner select is what makes this safe: two
/// planning replicas racing pick different rows rather than blocking, and the
/// outer UPDATE's own `DraftStatus='queued'` is re-checked under the row lock,
/// so neither can claim a plan the other already took.
///
/// Not account-scoped, deliberately — this is a service claiming work across
/// every tenant, the same way the run pool does. The account comes back with
/// the row and everything downstream filters on it.
pub async fn claim_queued_draft(db: &Db) -> Result<Option<ClaimedDraft>> {
    let row = sqlx::query(
        r#"UPDATE plan SET draft_status='drafting', updated_at=now()
           WHERE plan_id = (
               SELECT plan_id FROM plan
               WHERE draft_status='queued'
               ORDER BY updated_at
               LIMIT 1
               FOR UPDATE SKIP LOCKED
           )
           AND draft_status='queued'
           RETURNING plan_id, account_id, draft_request_json"#,
    )
    .fetch_optional(db)
    .await?;
    let Some(r) = row else { return Ok(None) };
    let raw: String = r.get("draft_request_json");
    // A malformed envelope must not wedge the queue: fall back to rebuilding
    // the request from the plan, which is always possible.
    let parsed: Option<Value> = if raw.trim().is_empty() { None } else { serde_json::from_str(&raw).ok() };
    let adopt_name = parsed.as_ref().and_then(|v| v["adopt_name"].as_bool()).unwrap_or(false);
    let request = parsed
        .as_ref()
        .map(|v| v["req"].clone())
        .and_then(|v| serde_json::from_value::<crate::plan_chat::PlanDraftRequest>(v).ok());
    Ok(Some(ClaimedDraft {
        plan_id: r.get::<i64, _>("plan_id"),
        account_id: r.get::<i64, _>("account_id"),
        request,
        adopt_name,
    }))
}

/// Plans left 'drafting' by a planning service that died mid-draft. Requeued on
/// startup rather than failed: nothing was written, so a retry is free, and a
/// plan stuck in 'drafting' forever is invisible to the user as anything but a
/// spinner that never stops.
pub async fn requeue_abandoned_drafts(db: &Db, older_than_minutes: i64) -> Result<u64> {
    let n = sqlx::query(
        r#"UPDATE plan SET draft_status='queued'
           WHERE draft_status='drafting'
             AND updated_at < now() - make_interval(mins => $1::int)"#,
    )
    .bind(older_than_minutes as i32)
    .execute(db)
    .await?
    .rows_affected();
    Ok(n)
}

/// How hard a run tries, as one word. Anything unrecognised reads as 'normal',
/// so a plan drafted before this existed behaves the way it always did.
pub fn normalize_effort(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "quick" => "quick",
        "thorough" => "thorough",
        "exhaustive" => "exhaustive",
        _ => "normal",
    }
    .to_string()
}

/// The machine settings behind an effort level: (iterations, zero-yield limit,
/// learn mode). Learn is off for a quick look — a single pass has nothing to
/// learn between.
pub fn effort_settings(effort: &str) -> (i32, i32, bool) {
    match normalize_effort(effort).as_str() {
        "quick" => (1, 1, false),
        "thorough" => (6, 3, true),
        "exhaustive" => (12, 4, true),
        _ => (3, 2, true),
    }
}

/// Pages one search call may read, by effort.
///
/// The other half of "how hard to try", and the half that was missing: effort
/// decided how many *rounds* a run did but not how much each round looked, so
/// a thorough plan did six shallow passes over the same first page of results.
/// A round that may read twenty pages finds things a round that may read four
/// never will.
pub fn effort_pages(effort: &str) -> usize {
    match normalize_effort(effort).as_str() {
        "quick" => 5,
        "thorough" => 20,
        "exhaustive" => 35,
        _ => 10,
    }
}

/// Pages one enrich call may read, by effort. A lookup used to have no limit
/// but the loop's turn cap, and the people whose details are published
/// nowhere are exactly the ones it spent longest on.
pub fn effort_enrich_pages(effort: &str) -> usize {
    match normalize_effort(effort).as_str() {
        "quick" => 3,
        "thorough" => 8,
        "exhaustive" => 12,
        _ => 5,
    }
}

/// Web searches one enrich call may make through the search API: as many as
/// its pages (it was twice that, and a lookup for someone who publishes
/// nothing spent every one).
pub fn effort_enrich_searches(effort: &str) -> usize {
    effort_enrich_pages(effort).max(4)
}

/// Inserts (plan_id == 0) or updates a plan. Returns the plan id.
pub async fn save_plan(db: &Db, account_id: i64, sc: &SourceConfig) -> Result<i64> {
    let plan_type = normalize_plan_type(&sc.plan_type);
    let q = if sc.plan_id == 0 {
        r#"INSERT INTO plan (account_id,source,description,plan_type,scrape_prompt,enrich_prompt,planner_prompt,source_key_tmpl,name_tmpl,title_tmpl,company_tmpl,industry_tmpl,email_tmpl,email_status_tmpl,phone_tmpl,website_tmpl,linkedin_tmpl,location_tmpl,notes_tmpl,estimated_value_tmpl,min_value,learn,iterations,max_no_progress,known_limit,target_prospects,free_agent,favorite,model,seed_vars_json,allow_hosts,sites,alert_email,schedule_enabled,schedule_time,schedule_days,kind,fields_schema_json,subject,effort,draft_status)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25,$26,$27,$28,$29,$30,$31,$32,$33,$34,$35,$36,$37,$38,$39,$40,$41)
           RETURNING plan_id"#
    } else {
        r#"UPDATE plan SET source=$2,description=$3,plan_type=$4,scrape_prompt=$5,enrich_prompt=$6,planner_prompt=$7,source_key_tmpl=$8,name_tmpl=$9,title_tmpl=$10,company_tmpl=$11,industry_tmpl=$12,email_tmpl=$13,email_status_tmpl=$14,phone_tmpl=$15,website_tmpl=$16,linkedin_tmpl=$17,location_tmpl=$18,notes_tmpl=$19,estimated_value_tmpl=$20,min_value=$21,learn=$22,iterations=$23,max_no_progress=$24,known_limit=$25,target_prospects=$26,free_agent=$27,favorite=$28,model=$29,seed_vars_json=$30,allow_hosts=$31,sites=$32,alert_email=$33,schedule_enabled=$34,schedule_time=$35,schedule_days=$36,kind=$37,fields_schema_json=$38,subject=$39,effort=$40,draft_status=$41,updated_at=now()
           WHERE account_id=$1 AND plan_id=$42
           RETURNING plan_id"#
    };
    let mut query = sqlx::query_scalar::<_, i64>(q)
        .bind(account_id)
        .bind(sc.source.trim())
        .bind(sc.description.trim())
        .bind(&plan_type)
        .bind(&sc.scrape_prompt)
        .bind(&sc.enrich_prompt)
        .bind(&sc.planner_prompt)
        .bind(&sc.source_key_tmpl)
        .bind(&sc.name_tmpl)
        .bind(&sc.title_tmpl)
        .bind(&sc.company_tmpl)
        .bind(&sc.industry_tmpl)
        .bind(&sc.email_tmpl)
        .bind(&sc.email_status_tmpl)
        .bind(&sc.phone_tmpl)
        .bind(&sc.website_tmpl)
        .bind(&sc.linkedin_tmpl)
        .bind(&sc.location_tmpl)
        .bind(&sc.notes_tmpl)
        .bind(&sc.estimated_value_tmpl)
        .bind(sc.min_value)
        .bind(sc.learn)
        .bind(sc.iterations)
        .bind(sc.max_no_progress)
        .bind(sc.known_limit)
        .bind(sc.target_prospects)
        .bind(sc.free_agent)
        .bind(sc.favorite)
        .bind(&sc.model)
        .bind(&sc.seed_vars_json)
        .bind(&sc.allow_hosts)
        .bind(&sc.sites)
        .bind(sc.alert_email)
        .bind(sc.schedule_enabled)
        .bind(&sc.schedule_time)
        .bind(&sc.schedule_days)
        .bind(sc.kind_of().as_str())
        .bind(&sc.fields_schema_json)
        .bind(sc.subject.trim())
        .bind(normalize_effort(&sc.effort))
        .bind(normalize_draft_status(&sc.draft_status));
    if sc.plan_id != 0 {
        query = query.bind(sc.plan_id);
    }
    let id = query.fetch_optional(db).await.map_err(|e| match e {
        sqlx::Error::Database(ref d) if d.is_unique_violation() => anyhow!("you already have a plan named {:?}", sc.source.trim()),
        e => anyhow!(e),
    })?;
    let id = id.ok_or_else(|| anyhow!("plan not found"))?;
    sqlx::query(
        r#"UPDATE plan SET model_scrape=$3, model_enrich=$4, model_planner=$5
           WHERE account_id=$1 AND plan_id=$2"#,
    )
    .bind(account_id)
    .bind(id)
    .bind(sc.model_scrape.trim())
    .bind(sc.model_enrich.trim())
    .bind(sc.model_planner.trim())
    .execute(db)
    .await?;
    Ok(id)
}

pub async fn delete_plan(db: &Db, account_id: i64, plan_id: i64) -> Result<bool> {
    let n = sqlx::query(r#"DELETE FROM plan WHERE account_id = $1 AND plan_id = $2"#)
        .bind(account_id)
        .bind(plan_id)
        .execute(db)
        .await?
        .rows_affected();
    Ok(n > 0)
}

pub async fn set_favorite(db: &Db, account_id: i64, plan_id: i64, fav: bool) -> Result<()> {
    sqlx::query(r#"UPDATE plan SET favorite = $3 WHERE account_id = $1 AND plan_id = $2"#)
        .bind(account_id)
        .bind(plan_id)
        .bind(fav)
        .execute(db)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Prospects
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct ProspectRow {
    pub prospect_id: i64,
    pub plan_id: i64,
    pub name: String,
    pub title: String,
    pub company: String,
    pub industry: String,
    pub email: String,
    pub email_status: String,
    pub phone: String,
    pub website: String,
    pub linkedin: String,
    pub location: String,
    pub notes: String,
    pub estimated_value: Option<i64>,
    pub source: String,
    pub source_key: String,
    pub first_seen_utc: DateTime<Utc>,
    pub last_seen_utc: DateTime<Utc>,
}

const PROSPECT_COLS: &str = r#"pr.prospect_id, pr.plan_id, pr.name, pr.title, pr.company, pr.industry, pr.email,
pr.email_status, pr.phone, pr.website, pr.linkedin, pr.location, pr.notes,
pr.estimated_value, p.source, pr.source_key, pr.first_seen_utc, pr.last_seen_utc"#;

/// Stores a person, and says whether they are new to the plan: `false` means
/// the key was already held and that row was updated, which is not a result
/// found.
pub async fn upsert_prospect(db: &Db, account_id: i64, plan_id: i64, p: &Prospect) -> Result<bool> {
    if p.name.trim().is_empty() {
        bail!("refusing to store a prospect with no name (key {})", p.source_key);
    }
    let meta: Value = serde_json::from_str(&p.metadata).unwrap_or(Value::Object(Default::default()));
    let inserted: bool = sqlx::query_scalar(
        r#"INSERT INTO prospect (plan_id,account_id,name,title,company,industry,email,email_status,phone,
             website,linkedin,location,notes,estimated_value,meta_data,source_key)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)
           ON CONFLICT (plan_id,source_key) DO UPDATE SET
             name=excluded.name, title=excluded.title, company=excluded.company, industry=excluded.industry,
             email=excluded.email, email_status=excluded.email_status, phone=excluded.phone, website=excluded.website,
             linkedin=excluded.linkedin, location=excluded.location, notes=excluded.notes,
             estimated_value=excluded.estimated_value, meta_data=excluded.meta_data,
             last_seen_utc=now()
           RETURNING (xmax = 0)"#,
    )
    .bind(plan_id)
    .bind(account_id)
    .bind(&p.name)
    .bind(&p.title)
    .bind(&p.company)
    .bind(&p.industry)
    .bind(&p.email)
    .bind(&p.email_status)
    .bind(&p.phone)
    .bind(&p.website)
    .bind(&p.linkedin)
    .bind(&p.location)
    .bind(&p.notes)
    .bind(p.estimated_value)
    .bind(meta)
    .bind(&p.source_key)
    .fetch_one(db)
    .await?;
    Ok(inserted)
}

/// How many rows a plan holds now, whatever kind it is.
pub async fn plan_row_count(db: &Db, plan_id: i64, kind: &str) -> i64 {
    let sql = match kind {
        "artifacts" => r#"SELECT count(*) FROM artifact WHERE plan_id=$1"#,
        "assets" => r#"SELECT count(*) FROM asset WHERE plan_id=$1"#,
        "report" => r#"SELECT count(*) FROM report WHERE plan_id=$1"#,
        _ => r#"SELECT count(*) FROM prospect WHERE plan_id=$1"#,
    };
    sqlx::query_scalar::<_, i64>(sql).bind(plan_id).fetch_one(db).await.unwrap_or(0)
}

/// A few human labels for the newest rows a plan holds, for the alert email.
///
/// One query per kind because the tables are genuinely different, and a label
/// is whatever a person would recognise the row by. Failure is not worth
/// propagating — an alert with no samples is still a useful alert.
pub async fn recent_labels(db: &Db, plan_id: i64, kind: &str, limit: i64) -> Vec<String> {
    let sql = match kind {
        "artifacts" => r#"SELECT title FROM artifact WHERE plan_id=$1 ORDER BY first_seen_utc DESC LIMIT $2"#,
        "assets" => r#"SELECT title FROM asset WHERE plan_id=$1 ORDER BY first_seen_utc DESC LIMIT $2"#,
        "report" => return Vec::new(),
        _ => r#"SELECT name FROM prospect WHERE plan_id=$1 ORDER BY first_seen_utc DESC LIMIT $2"#,
    };
    sqlx::query_scalar::<_, String>(sql)
        .bind(plan_id)
        .bind(limit)
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect()
}

/// Every stored person's key and name, for telling a person already held from
/// another person at the same company (`require::person_key`).
pub async fn known_people(db: &Db, plan_id: i64) -> Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(r#"SELECT source_key, name FROM prospect WHERE plan_id = $1"#).bind(plan_id).fetch_all(db).await?)
}

pub async fn known_source_keys(db: &Db, plan_id: i64) -> Result<HashSet<String>> {
    let keys: Vec<String> = sqlx::query_scalar(r#"SELECT source_key FROM prospect WHERE plan_id = $1"#)
        .bind(plan_id)
        .fetch_all(db)
        .await?;
    Ok(keys.into_iter().collect())
}

/// Companies (or people, on an individual plan) stored most recently, for the
/// exclusion list replayed into prompts.
pub async fn recent_entities(db: &Db, plan_id: i64, limit: i32, plan_type: &str) -> Result<Vec<String>> {
    // Spliced in as an identifier (a bind parameter cannot name a column), so it
    // has to be the column's real, lowercase name.
    let col = if is_individual(plan_type) { "name" } else { "company" };
    let rows: Vec<String> = sqlx::query_scalar(&format!(
        r#"SELECT DISTINCT ON (lower({col})) {col} FROM prospect
           WHERE plan_id = $1 AND {col} <> ''
           ORDER BY lower({col}), last_seen_utc DESC LIMIT $2"#
    ))
    .bind(plan_id)
    .bind(limit.max(0) as i64)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

pub struct ProspectFilter {
    pub plan_id: Option<i64>,
    pub min_value: i64,
    pub search: String,
    pub limit: i64,
    pub offset: i64,
    /// Newest added first (`first_seen_utc`) instead of last seen in a run.
    pub added_first: bool,
}

pub async fn list_prospects(db: &Db, account_id: i64, f: &ProspectFilter) -> Result<(Vec<ProspectRow>, i64)> {
    let pattern = format!("%{}%", f.search.trim().to_lowercase());
    let where_clause = r#"pr.account_id = $1
          AND ($2::bigint IS NULL OR pr.plan_id = $2)
          AND ($3::bigint <= 0 OR pr.estimated_value >= $3)
          AND ($4 = '%%' OR lower(pr.name || ' ' || pr.company || ' ' || pr.title || ' ' || pr.email || ' ' || pr.location || ' ' || pr.website) LIKE $4)"#;
    let by = if f.added_first { "first_seen_utc" } else { "last_seen_utc" };
    let rows = sqlx::query(&format!(
        r#"SELECT {PROSPECT_COLS} FROM prospect pr JOIN plan p ON p.plan_id = pr.plan_id
           WHERE {where_clause}
           ORDER BY pr.{by} DESC, pr.prospect_id DESC LIMIT $5 OFFSET $6"#
    ))
    .bind(account_id)
    .bind(f.plan_id)
    .bind(f.min_value)
    .bind(&pattern)
    .bind(f.limit.clamp(1, 5000))
    .bind(f.offset.max(0))
    .fetch_all(db)
    .await?;
    let total: i64 = sqlx::query_scalar(&format!(
        r#"SELECT count(*) FROM prospect pr WHERE {where_clause}"#
    ))
    .bind(account_id)
    .bind(f.plan_id)
    .bind(f.min_value)
    .bind(&pattern)
    .fetch_one(db)
    .await?;
    let out = rows.iter().map(ProspectRow::from_row).collect::<Result<Vec<_>, _>>()?;
    Ok((out, total))
}

/// Prospects a syncing client has not seen, oldest first.
///
/// The cursor is the identity, not the clock: `prospect_id` only ever moves
/// forward, so a client that keeps the last id it stored asks one question —
/// "what is new?" — and a row that is merely re-seen (its `last_seen_utc`
/// moves when a later run finds it again) is not handed over a second time.
pub async fn list_prospects_after(
    db: &Db,
    account_id: i64,
    plan_id: Option<i64>,
    after: i64,
    limit: i64,
) -> Result<Vec<ProspectRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {PROSPECT_COLS} FROM prospect pr JOIN plan p ON p.plan_id = pr.plan_id
           WHERE pr.account_id = $1 AND ($2::bigint IS NULL OR pr.plan_id = $2) AND pr.prospect_id > $3
           ORDER BY pr.prospect_id LIMIT $4"#
    ))
    .bind(account_id)
    .bind(plan_id)
    .bind(after.max(0))
    .bind(limit.clamp(1, 500))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(ProspectRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

/// Every matching row, for exports.
/// One prospect, in its workspace only.
pub async fn get_prospect(db: &Db, account_id: i64, prospect_id: i64) -> Result<Option<ProspectRow>> {
    let row = sqlx::query(&format!(
        r#"SELECT {PROSPECT_COLS} FROM prospect pr JOIN plan p ON p.plan_id = pr.plan_id
           WHERE pr.account_id = $1 AND pr.prospect_id = $2"#
    ))
    .bind(account_id)
    .bind(prospect_id)
    .fetch_optional(db)
    .await?;
    Ok(row.as_ref().map(ProspectRow::from_row).transpose()?)
}

pub async fn export_prospects(db: &Db, account_id: i64, plan_id: Option<i64>, min_value: i64) -> Result<Vec<ProspectRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {PROSPECT_COLS} FROM prospect pr JOIN plan p ON p.plan_id = pr.plan_id
           WHERE pr.account_id = $1 AND ($2::bigint IS NULL OR pr.plan_id = $2) AND ($3::bigint <= 0 OR pr.estimated_value >= $3)
           ORDER BY p.source, pr.prospect_id"#
    ))
    .bind(account_id)
    .bind(plan_id)
    .bind(min_value)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(ProspectRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

pub async fn delete_prospects(db: &Db, account_id: i64, plan_id: Option<i64>) -> Result<u64> {
    Ok(sqlx::query(r#"DELETE FROM prospect WHERE account_id = $1 AND ($2::bigint IS NULL OR plan_id = $2)"#)
        .bind(account_id)
        .bind(plan_id)
        .execute(db)
        .await?
        .rows_affected())
}

pub async fn delete_prospect(db: &Db, account_id: i64, prospect_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"DELETE FROM prospect WHERE account_id = $1 AND prospect_id = $2"#)
        .bind(account_id)
        .bind(prospect_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

/// A monotonically increasing version for an account's prospects, for the
/// download API's ETag. Derived from the newest write rather than a counter,
/// so it needs no bump on every insert.
pub async fn prospect_version(db: &Db, account_id: i64, plan_id: Option<i64>) -> Result<(i64, i64)> {
    let row = sqlx::query(
        r#"SELECT count(*) AS n, coalesce(extract(epoch FROM max(last_seen_utc))::bigint, 0) AS v
           FROM prospect WHERE account_id = $1 AND ($2::bigint IS NULL OR plan_id = $2)"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .fetch_one(db)
    .await?;
    Ok((row.try_get("n")?, row.try_get("v")?))
}

// ---------------------------------------------------------------------------
// Artifacts (custom-schema rows) — the parallel of prospects for Kind='artifacts'
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct ArtifactRow {
    pub artifact_id: i64,
    pub plan_id: i64,
    pub source_key: String,
    pub title: String,
    pub url: String,
    #[sqlx(rename = "fields_json")]
    pub fields: Value,
    pub source: String,
    pub first_seen_utc: DateTime<Utc>,
    pub last_seen_utc: DateTime<Utc>,
}

const ARTIFACT_COLS: &str = r#"a.artifact_id, a.plan_id, a.source_key, a.title, a.url, a.fields_json,
p.source, a.first_seen_utc, a.last_seen_utc"#;

pub async fn upsert_artifact(db: &Db, account_id: i64, plan_id: i64, a: &crate::artifact::Artifact) -> Result<()> {
    let fields: Value = serde_json::from_str(&a.fields_json).unwrap_or(Value::Object(Default::default()));
    let meta: Value = serde_json::from_str(&a.metadata).unwrap_or(Value::Object(Default::default()));
    sqlx::query(
        r#"INSERT INTO artifact (plan_id,account_id,source_key,title,url,fields_json,meta_data)
           VALUES ($1,$2,$3,$4,$5,$6,$7)
           ON CONFLICT (plan_id,source_key) DO UPDATE SET
             title=excluded.title, url=excluded.url, fields_json=excluded.fields_json,
             meta_data=excluded.meta_data, last_seen_utc=now()"#,
    )
    .bind(plan_id)
    .bind(account_id)
    .bind(&a.source_key)
    .bind(&a.title)
    .bind(&a.url)
    .bind(fields)
    .bind(meta)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn known_artifact_keys(db: &Db, plan_id: i64) -> Result<HashSet<String>> {
    let keys: Vec<String> = sqlx::query_scalar(r#"SELECT source_key FROM artifact WHERE plan_id = $1"#)
        .bind(plan_id)
        .fetch_all(db)
        .await?;
    Ok(keys.into_iter().collect())
}

pub struct ArtifactFilter {
    pub plan_id: Option<i64>,
    pub search: String,
    pub limit: i64,
    pub offset: i64,
    /// Newest added first (`first_seen_utc`) instead of last seen in a run.
    pub added_first: bool,
}

/// One custom-schema row, in its workspace only.
pub async fn get_artifact(db: &Db, account_id: i64, artifact_id: i64) -> Result<Option<ArtifactRow>> {
    let row = sqlx::query(&format!(
        r#"SELECT {ARTIFACT_COLS} FROM artifact a JOIN plan p ON p.plan_id = a.plan_id
           WHERE a.account_id = $1 AND a.artifact_id = $2"#
    ))
    .bind(account_id)
    .bind(artifact_id)
    .fetch_optional(db)
    .await?;
    Ok(row.as_ref().map(ArtifactRow::from_row).transpose()?)
}

pub async fn list_artifacts(db: &Db, account_id: i64, f: &ArtifactFilter) -> Result<(Vec<ArtifactRow>, i64)> {
    let pattern = format!("%{}%", f.search.trim().to_lowercase());
    let where_clause = r#"a.account_id = $1
          AND ($2::bigint IS NULL OR a.plan_id = $2)
          AND ($3 = '%%' OR lower(a.title || ' ' || a.fields_json::text) LIKE $3)"#;
    let by = if f.added_first { "first_seen_utc" } else { "last_seen_utc" };
    let rows = sqlx::query(&format!(
        r#"SELECT {ARTIFACT_COLS} FROM artifact a JOIN plan p ON p.plan_id = a.plan_id
           WHERE {where_clause}
           ORDER BY a.{by} DESC, a.artifact_id DESC LIMIT $4 OFFSET $5"#
    ))
    .bind(account_id)
    .bind(f.plan_id)
    .bind(&pattern)
    .bind(f.limit.clamp(1, 5000))
    .bind(f.offset.max(0))
    .fetch_all(db)
    .await?;
    let total: i64 = sqlx::query_scalar(&format!(
        r#"SELECT count(*) FROM artifact a WHERE {where_clause}"#
    ))
    .bind(account_id)
    .bind(f.plan_id)
    .bind(&pattern)
    .fetch_one(db)
    .await?;
    let out = rows.iter().map(ArtifactRow::from_row).collect::<Result<Vec<_>, _>>()?;
    Ok((out, total))
}

pub async fn export_artifacts(db: &Db, account_id: i64, plan_id: Option<i64>) -> Result<Vec<ArtifactRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {ARTIFACT_COLS} FROM artifact a JOIN plan p ON p.plan_id = a.plan_id
           WHERE a.account_id = $1 AND ($2::bigint IS NULL OR a.plan_id = $2)
           ORDER BY a.artifact_id"#
    ))
    .bind(account_id)
    .bind(plan_id)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(ArtifactRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

pub async fn delete_artifacts(db: &Db, account_id: i64, plan_id: Option<i64>) -> Result<u64> {
    Ok(sqlx::query(r#"DELETE FROM artifact WHERE account_id = $1 AND ($2::bigint IS NULL OR plan_id = $2)"#)
        .bind(account_id)
        .bind(plan_id)
        .execute(db)
        .await?
        .rows_affected())
}

pub async fn delete_artifact(db: &Db, account_id: i64, artifact_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"DELETE FROM artifact WHERE account_id = $1 AND artifact_id = $2"#)
        .bind(account_id)
        .bind(artifact_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

// ---------------------------------------------------------------------------
// Reports (one document per subject) — Kind='report'
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct ReportRow {
    pub report_id: i64,
    pub plan_id: i64,
    pub execution_id: Option<i64>,
    pub source_key: String,
    pub subject: String,
    pub title: String,
    pub markdown: String,
    #[sqlx(rename = "sources_json")]
    pub sources: Value,
    pub word_count: i32,
    pub source: String,
    pub first_seen_utc: DateTime<Utc>,
    pub last_seen_utc: DateTime<Utc>,
}

const REPORT_COLS: &str = r#"r.report_id, r.plan_id, r.execution_id, r.source_key, r.subject, r.title,
r.markdown, r.sources_json, r.word_count, p.source, r.first_seen_utc, r.last_seen_utc"#;

/// One report per (plan, subject): re-running refreshes the document rather
/// than piling up versions.
pub struct NewReport {
    pub source_key: String,
    pub subject: String,
    pub title: String,
    pub markdown: String,
    pub sources: Value,
}

pub async fn upsert_report(db: &Db, account_id: i64, plan_id: i64, execution_id: Option<i64>, r: &NewReport) -> Result<()> {
    let words = r.markdown.split_whitespace().count() as i32;
    sqlx::query(
        r#"INSERT INTO report (plan_id,account_id,execution_id,source_key,subject,title,markdown,sources_json,word_count)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
           ON CONFLICT (plan_id,source_key) DO UPDATE SET
             execution_id=excluded.execution_id, subject=excluded.subject, title=excluded.title,
             markdown=excluded.markdown, sources_json=excluded.sources_json,
             word_count=excluded.word_count, last_seen_utc=now()"#,
    )
    .bind(plan_id)
    .bind(account_id)
    .bind(execution_id)
    .bind(&r.source_key)
    .bind(&r.subject)
    .bind(&r.title)
    .bind(&r.markdown)
    .bind(&r.sources)
    .bind(words)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn list_reports(db: &Db, account_id: i64, plan_id: Option<i64>) -> Result<Vec<ReportRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {REPORT_COLS} FROM report r JOIN plan p ON p.plan_id = r.plan_id
           WHERE r.account_id = $1 AND ($2::bigint IS NULL OR r.plan_id = $2)
           ORDER BY r.last_seen_utc DESC, r.report_id DESC"#
    ))
    .bind(account_id)
    .bind(plan_id)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(ReportRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

pub async fn get_report(db: &Db, account_id: i64, report_id: i64) -> Result<Option<ReportRow>> {
    let row = sqlx::query(&format!(
        r#"SELECT {REPORT_COLS} FROM report r JOIN plan p ON p.plan_id = r.plan_id
           WHERE r.account_id = $1 AND r.report_id = $2"#
    ))
    .bind(account_id)
    .bind(report_id)
    .fetch_optional(db)
    .await?;
    row.map(|r| ReportRow::from_row(&r).map_err(Into::into)).transpose()
}

pub async fn delete_report(db: &Db, account_id: i64, report_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"DELETE FROM report WHERE account_id = $1 AND report_id = $2"#)
        .bind(account_id)
        .bind(report_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

// ---------------------------------------------------------------------------
// Assets (collected files) — Kind='assets'. Bytes live in objstore.rs.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct AssetRow {
    pub asset_id: i64,
    pub plan_id: i64,
    pub execution_id: Option<i64>,
    pub source_key: String,
    pub title: String,
    pub source_url: String,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    #[serde(skip_serializing)]
    pub object_key: String,
    pub source: String,
    pub first_seen_utc: DateTime<Utc>,
    pub last_seen_utc: DateTime<Utc>,
}

const ASSET_COLS: &str = r#"a.asset_id, a.plan_id, a.execution_id, a.source_key, a.title, a.source_url,
a.filename, a.content_type, a.size_bytes, a.object_key, p.source, a.first_seen_utc, a.last_seen_utc"#;

pub struct NewAsset {
    /// sha256 of the bytes — the dedupe identity.
    pub source_key: String,
    pub title: String,
    pub source_url: String,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub object_key: String,
    pub metadata: Value,
}

pub async fn upsert_asset(db: &Db, account_id: i64, plan_id: i64, execution_id: Option<i64>, a: &NewAsset) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO asset (plan_id,account_id,execution_id,source_key,sha256,source_url,title,
             filename,content_type,size_bytes,object_key,meta_data)
           VALUES ($1,$2,$3,$4,$4,$5,$6,$7,$8,$9,$10,$11)
           ON CONFLICT (plan_id,source_key) DO UPDATE SET
             execution_id=excluded.execution_id, title=excluded.title, source_url=excluded.source_url,
             filename=excluded.filename, content_type=excluded.content_type,
             size_bytes=excluded.size_bytes, object_key=excluded.object_key,
             meta_data=excluded.meta_data, last_seen_utc=now()"#,
    )
    .bind(plan_id)
    .bind(account_id)
    .bind(execution_id)
    .bind(&a.source_key)
    .bind(&a.source_url)
    .bind(&a.title)
    .bind(&a.filename)
    .bind(&a.content_type)
    .bind(a.size_bytes)
    .bind(&a.object_key)
    .bind(&a.metadata)
    .execute(db)
    .await?;
    Ok(())
}

/// Both the content hashes and the URLs already collected, so a run can skip a
/// download before spending the bandwidth as well as after.
pub async fn known_asset_keys(db: &Db, plan_id: i64) -> Result<(HashSet<String>, HashSet<String>)> {
    let rows: Vec<(String, String)> =
        sqlx::query_as(r#"SELECT source_key, source_url FROM asset WHERE plan_id = $1"#)
            .bind(plan_id)
            .fetch_all(db)
            .await?;
    let mut keys = HashSet::new();
    let mut urls = HashSet::new();
    for (k, u) in rows {
        keys.insert(k);
        if !u.is_empty() {
            urls.insert(u);
        }
    }
    Ok((keys, urls))
}

pub async fn list_assets(db: &Db, account_id: i64, plan_id: Option<i64>) -> Result<Vec<AssetRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {ASSET_COLS} FROM asset a JOIN plan p ON p.plan_id = a.plan_id
           WHERE a.account_id = $1 AND ($2::bigint IS NULL OR a.plan_id = $2)
           ORDER BY a.last_seen_utc DESC, a.asset_id DESC"#
    ))
    .bind(account_id)
    .bind(plan_id)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(AssetRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

pub async fn get_asset(db: &Db, account_id: i64, asset_id: i64) -> Result<Option<AssetRow>> {
    let row = sqlx::query(&format!(
        r#"SELECT {ASSET_COLS} FROM asset a JOIN plan p ON p.plan_id = a.plan_id
           WHERE a.account_id = $1 AND a.asset_id = $2"#
    ))
    .bind(account_id)
    .bind(asset_id)
    .fetch_optional(db)
    .await?;
    row.map(|r| AssetRow::from_row(&r).map_err(Into::into)).transpose()
}

/// Returns the object key so the caller can drop the bytes too.
pub async fn delete_asset(db: &Db, account_id: i64, asset_id: i64) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(
        r#"DELETE FROM asset WHERE account_id = $1 AND asset_id = $2 RETURNING object_key"#,
    )
    .bind(account_id)
    .bind(asset_id)
    .fetch_optional(db)
    .await?)
}

pub struct ResultsFilter {
    pub plan_id: Option<i64>,
    pub search: String,
    pub limit: i64,
    pub offset: i64,
}

/// A unified, searchable view across every plan's results — prospects, custom
/// artifacts, reports and collected files together — projected onto common
/// columns (label, plan, kind, url, seen). Lets the Results page search
/// anything from any plan even though the per-kind tables differ completely.
pub async fn list_results(db: &Db, account_id: i64, f: &ResultsFilter) -> Result<(Vec<Value>, i64)> {
    let pattern = format!("%{}%", f.search.trim().to_lowercase());
    let cte = r#"WITH r AS (
        SELECT 'prospect' AS kind, pr.prospect_id AS id, pr.plan_id AS plan_id, p.source AS plan,
               coalesce(nullif(pr.name,''), nullif(pr.company,''), pr.source_key) AS label,
               nullif(pr.company,'') AS sublabel, pr.website AS url, pr.last_seen_utc AS seen,
               lower(pr.name||' '||pr.company||' '||pr.title||' '||pr.email||' '||pr.location||' '||pr.website) AS hay,
               jsonb_strip_nulls(jsonb_build_object(
                   'Title', nullif(pr.title,''),
                   'Company', nullif(pr.company,''),
                   'Industry', nullif(pr.industry,''),
                   'Email', CASE WHEN pr.email = '' THEN NULL
                     ELSE pr.email || CASE WHEN pr.email_status <> '' THEN ' (' || pr.email_status || ')' ELSE '' END
                   END,
                   'Phone', nullif(pr.phone,''),
                   'Website', nullif(pr.website,''),
                   'LinkedIn', nullif(pr.linkedin,''),
                   'Location', nullif(pr.location,''),
                   'Notes', nullif(pr.notes,''),
                   'Value', pr.estimated_value,
                   'Key', nullif(pr.source_key,''),
                   'First seen', pr.first_seen_utc
               )) AS detail
        FROM prospect pr JOIN plan p ON p.plan_id=pr.plan_id WHERE pr.account_id=$1
        UNION ALL
        SELECT 'artifact', a.artifact_id, a.plan_id, p.source,
               coalesce(nullif(a.title,''), a.source_key), NULL, a.url, a.last_seen_utc,
               lower(a.title||' '||a.fields_json::text),
               jsonb_strip_nulls(jsonb_build_object(
                   'Title', nullif(a.title,''),
                   'URL', nullif(a.url,''),
                   'Key', a.source_key,
                   'First seen', a.first_seen_utc
               )) || coalesce(a.fields_json, '{}'::jsonb)
        FROM artifact a JOIN plan p ON p.plan_id=a.plan_id WHERE a.account_id=$1
        UNION ALL
        -- Reports search their whole body, so the Results page finds a plan by
        -- something mentioned inside the document.
        SELECT 'report', rp.report_id, rp.plan_id, p.source,
               coalesce(nullif(rp.title,''), rp.subject), nullif(rp.subject,''), '', rp.last_seen_utc,
               lower(rp.title||' '||rp.subject||' '||rp.markdown),
               jsonb_strip_nulls(jsonb_build_object(
                   'Subject', nullif(rp.subject,''),
                   'Words', rp.word_count,
                   'First seen', rp.first_seen_utc
               ))
        FROM report rp JOIN plan p ON p.plan_id=rp.plan_id WHERE rp.account_id=$1
        UNION ALL
        SELECT 'file', f.asset_id, f.plan_id, p.source,
               coalesce(nullif(f.title,''), f.filename), nullif(f.filename,''), f.source_url, f.last_seen_utc,
               lower(f.title||' '||f.filename||' '||f.source_url),
               jsonb_strip_nulls(jsonb_build_object(
                   'File', nullif(f.filename,''),
                   'Type', nullif(f.content_type,''),
                   'Size', f.size_bytes,
                   'Source', nullif(f.source_url,''),
                   'First seen', f.first_seen_utc
               ))
        FROM asset f JOIN plan p ON p.plan_id=f.plan_id WHERE f.account_id=$1
    )"#;
    let filter = r#"WHERE ($2::bigint IS NULL OR plan_id = $2) AND ($3 = '%%' OR hay LIKE $3)"#;
    let rows = sqlx::query(&format!(
        "{cte} SELECT kind, id, plan_id, plan, label, sublabel, url, seen, detail FROM r {filter} ORDER BY seen DESC LIMIT $4 OFFSET $5"
    ))
    .bind(account_id)
    .bind(f.plan_id)
    .bind(&pattern)
    .bind(f.limit.clamp(1, 500))
    .bind(f.offset.max(0))
    .fetch_all(db)
    .await?;
    let out: Vec<Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "kind": r.get::<String, _>("kind"),
                "id": r.get::<i64, _>("id"),
                "plan_id": r.get::<i64, _>("plan_id"),
                "plan": r.get::<String, _>("plan"),
                "label": r.get::<Option<String>, _>("label").unwrap_or_default(),
                "sublabel": r.get::<Option<String>, _>("sublabel").unwrap_or_default(),
                "url": r.get::<String, _>("url"),
                "last_seen_utc": r.get::<DateTime<Utc>, _>("seen").to_rfc3339(),
                "detail": r.try_get::<sqlx::types::Json<Value>, _>("detail").ok().map(|j| j.0).unwrap_or(serde_json::json!({})),
            })
        })
        .collect();
    // A table row's detail is its fields — less the internal ones (the link a
    // plan with typed columns carries for identity), which are not output
    // columns. The row's link is already `url`.
    let mut out = out;
    let plan_ids: Vec<i64> = out.iter().filter(|r| r["kind"] == "artifact").filter_map(|r| r["plan_id"].as_i64()).collect();
    if !plan_ids.is_empty() {
        let schemas: Vec<(i64, String, bool)> = sqlx::query_as(
            r#"SELECT plan_id, fields_schema_json, custom_columns FROM plan WHERE account_id=$1 AND plan_id = ANY($2)"#,
        )
        .bind(account_id)
        .bind(&plan_ids)
        .fetch_all(db)
        .await?;
        // Per plan: the internal keys to drop, and — for a plan whose columns
        // the person typed — the only keys to keep (theirs, and when it was seen).
        let rules: HashMap<i64, (Vec<String>, Option<Vec<String>>)> = schemas
            .into_iter()
            .map(|(id, json, custom)| {
                let schema = crate::artifact::parse_schema(&json);
                let custom = custom || schema.iter().any(|f| f.is_internal());
                let internal = schema.iter().filter(|f| f.is_internal()).map(|f| f.key.clone()).collect();
                let keep = custom.then(|| crate::artifact::output_columns(&schema).into_iter().map(|f| f.key).collect());
                (id, (internal, keep))
            })
            .collect();
        for r in out.iter_mut().filter(|r| r["kind"] == "artifact") {
            let Some((internal, keep)) = r["plan_id"].as_i64().and_then(|id| rules.get(&id)).cloned() else { continue };
            if let Some(d) = r.get_mut("detail").and_then(Value::as_object_mut) {
                for k in internal {
                    d.remove(&k);
                }
                if let Some(keep) = keep {
                    d.retain(|k, _| keep.contains(k) || k == "First seen");
                }
            }
        }
    }
    let total: i64 = sqlx::query_scalar(&format!("{cte} SELECT count(*) FROM r {filter}"))
        .bind(account_id)
        .bind(f.plan_id)
        .bind(&pattern)
        .fetch_one(db)
        .await?;
    Ok((out, total))
}

/// Dashboard numbers.
#[derive(Debug, Serialize)]
pub struct Overview {
    pub plans: i64,
    pub prospects: i64,
    pub prospects_7d: i64,
    pub executions: i64,
    pub active_executions: i64,
    pub last_execution_at: String,
}

pub async fn overview(db: &Db, account_id: i64) -> Result<Overview> {
    let row = sqlx::query(
        r#"SELECT
            (SELECT count(*) FROM plan WHERE account_id = $1) AS plans,
            (SELECT count(*) FROM prospect WHERE account_id = $1) AS prospects,
            (SELECT count(*) FROM prospect WHERE account_id = $1 AND first_seen_utc > now() - interval '7 days') AS prospects_7d,
            (SELECT count(*) FROM execution WHERE account_id = $1) AS executions,
            (SELECT count(*) FROM execution WHERE account_id = $1 AND status IN ('queued','running')) AS active_executions,
            (SELECT max(started_at) FROM execution WHERE account_id = $1) AS last_execution_at"#,
    )
    .bind(account_id)
    .fetch_one(db)
    .await?;
    Ok(Overview {
        plans: row.try_get("plans")?,
        prospects: row.try_get("prospects")?,
        prospects_7d: row.try_get("prospects_7d")?,
        executions: row.try_get("executions")?,
        active_executions: row.try_get("active_executions")?,
        last_execution_at: ts(row.try_get("last_execution_at")?),
    })
}

// ---------------------------------------------------------------------------
// Search frontier
// ---------------------------------------------------------------------------

pub async fn was_explored(db: &Db, plan_id: i64, seed_key: &str, ttl_hours: i64) -> Result<bool> {
    let n: i64 = if ttl_hours <= 0 {
        sqlx::query_scalar(r#"SELECT count(*) FROM search_frontier WHERE plan_id=$1 AND seed_key=$2 AND status='explored'"#)
            .bind(plan_id)
            .bind(seed_key)
            .fetch_one(db)
            .await?
    } else {
        sqlx::query_scalar(
            r#"SELECT count(*) FROM search_frontier WHERE plan_id=$1 AND seed_key=$2 AND status='explored'
               AND explored_at > now() - make_interval(hours => $3)"#,
        )
        .bind(plan_id)
        .bind(seed_key)
        .bind(ttl_hours as i32)
        .fetch_one(db)
        .await?
    };
    Ok(n > 0)
}

pub async fn mark_explored(db: &Db, plan_id: i64, seed_key: &str, seed_json: &str, iteration: i64, new_rows: i64) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO search_frontier (plan_id,seed_key,seed_json,iteration,new_prospects,status,explored_at)
           VALUES ($1,$2,$3,$4,$5,'explored',now())
           ON CONFLICT (plan_id,seed_key) DO UPDATE SET seed_json=excluded.seed_json, iteration=excluded.iteration,
             new_prospects=excluded.new_prospects, status='explored', explored_at=now()"#,
    )
    .bind(plan_id)
    .bind(seed_key)
    .bind(seed_json)
    .bind(iteration as i32)
    .bind(new_rows as i32)
    .execute(db)
    .await?;
    Ok(())
}

/// Queues a planner proposal. An explored seed is never demoted; a pending one
/// keeps its place. Returns whether a new row was written.
pub async fn queue_seed(db: &Db, plan_id: i64, seed_key: &str, seed_json: &str) -> Result<bool> {
    let n = sqlx::query(
        r#"INSERT INTO search_frontier (plan_id,seed_key,seed_json,status,queued_at,explored_at)
           VALUES ($1,$2,$3,'pending',now(),NULL) ON CONFLICT DO NOTHING"#,
    )
    .bind(plan_id)
    .bind(seed_key)
    .bind(seed_json)
    .execute(db)
    .await?
    .rows_affected();
    Ok(n > 0)
}

pub async fn pending_seeds(db: &Db, plan_id: i64, limit: i64) -> Result<Vec<(String, String)>> {
    let rows = sqlx::query(
        r#"SELECT seed_key,seed_json FROM search_frontier WHERE plan_id=$1 AND status='pending'
           ORDER BY queued_at ASC NULLS LAST LIMIT $2"#,
    )
    .bind(plan_id)
    .bind(limit.max(1))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

pub async fn pending_seed_count(db: &Db, plan_id: i64) -> Result<i64> {
    Ok(sqlx::query_scalar(r#"SELECT count(*) FROM search_frontier WHERE plan_id=$1 AND status='pending'"#)
        .bind(plan_id)
        .fetch_one(db)
        .await?)
}

pub async fn clear_pending_seeds(db: &Db, plan_id: i64) -> Result<u64> {
    Ok(sqlx::query(r#"DELETE FROM search_frontier WHERE plan_id=$1 AND status='pending'"#)
        .bind(plan_id)
        .execute(db)
        .await?
        .rows_affected())
}

pub async fn explored_seeds(db: &Db, plan_id: i64, limit: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        r#"SELECT seed_json FROM search_frontier WHERE plan_id=$1 AND status='explored'
           ORDER BY explored_at DESC NULLS LAST LIMIT $2"#,
    )
    .bind(plan_id)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

#[derive(Debug, Clone, Serialize)]
pub struct FrontierRow {
    pub seed_key: String,
    pub seed_json: String,
    pub status: String,
    pub iteration: Option<i32>,
    pub new_prospects: Option<i32>,
    pub queued_at: String,
    pub explored_at: String,
}

pub async fn list_frontier(db: &Db, plan_id: i64, limit: i64) -> Result<Vec<FrontierRow>> {
    let rows = sqlx::query(
        r#"SELECT seed_key,seed_json,status,iteration,new_prospects,queued_at,explored_at FROM search_frontier
           WHERE plan_id=$1 ORDER BY status DESC, coalesce(explored_at,queued_at) DESC LIMIT $2"#,
    )
    .bind(plan_id)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| FrontierRow {
            seed_key: r.get(0),
            seed_json: r.get(1),
            status: r.get(2),
            iteration: r.get(3),
            new_prospects: r.get(4),
            queued_at: ts(r.get(5)),
            explored_at: ts(r.get(6)),
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Search trail
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SearchQueryRow {
    pub query_key: String,
    pub query: String,
    pub engine: String,
    pub hits: i64,
    pub max_depth: i64,
    pub new_prospects: i64,
    /// Approximate spend on this angle — see attribute_query_yield.
    #[serde(default)]
    pub tokens: i64,
    pub first_used_at: String,
    pub last_used_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VisitedPageRow {
    /// The page's own key — the same value trail edges use as `to`.
    pub url_key: String,
    pub url: String,
    pub host: String,
    pub visits: i64,
    pub first_seen_at: String,
    pub last_seen_at: String,
}

pub async fn record_search_query(db: &Db, plan_id: i64, key: &str, query: &str, engine: &str, depth: i64) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO search_query (plan_id,query_key,query,engine,hits,max_depth) VALUES ($1,$2,$3,$4,1,$5)
           ON CONFLICT (plan_id,query_key) DO UPDATE SET hits = search_query.hits + 1,
             max_depth = GREATEST(search_query.max_depth, excluded.max_depth),
             engine = CASE WHEN excluded.engine <> '' THEN excluded.engine ELSE search_query.engine END,
             last_used_at = now()"#,
    )
    .bind(plan_id)
    .bind(key)
    .bind(query)
    .bind(engine)
    .bind(depth.max(1) as i32)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn record_visited_page(db: &Db, plan_id: i64, key: &str, url: &str, host: &str) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO visited_page (plan_id,url_key,url,host,visits) VALUES ($1,$2,$3,$4,1)
           ON CONFLICT (plan_id,url_key) DO UPDATE SET visits = visited_page.visits + 1, last_seen_at = now()"#,
    )
    .bind(plan_id)
    .bind(key)
    .bind(url)
    .bind(host)
    .execute(db)
    .await?;
    Ok(())
}

/// Splits an iteration's new prospects across the queries it used.
pub async fn attribute_query_yield_inner(db: &Db, plan_id: i64, keys: &[String], new_prospects: i64) -> Result<()> {
    if keys.is_empty() || new_prospects <= 0 {
        return Ok(());
    }
    let n = keys.len() as i64;
    let each = new_prospects / n;
    let mut remainder = new_prospects % n;
    for key in keys {
        let mut share = each;
        if remainder > 0 {
            share += 1;
            remainder -= 1;
        }
        if share == 0 {
            continue;
        }
        sqlx::query(r#"UPDATE search_query SET new_prospects = new_prospects + $3 WHERE plan_id=$1 AND query_key=$2"#)
            .bind(plan_id)
            .bind(key)
            .bind(share as i32)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// How long a search a plan ran is not run again by its next runs
/// (`websearch::set_earlier`): what it returned was taken then.
pub const SEARCH_AGAIN_DAYS: i32 = 14;

/// The words of every search this plan ran lately.
pub async fn recent_search_words(db: &Db, plan_id: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(r#"SELECT query FROM search_query WHERE plan_id=$1 AND last_used_at > now() - make_interval(days => $2) LIMIT 2000"#)
        .bind(plan_id)
        .bind(SEARCH_AGAIN_DAYS)
        .fetch_all(db)
        .await?)
}

pub async fn list_search_queries(db: &Db, plan_id: i64, limit: i64) -> Result<Vec<SearchQueryRow>> {
    let rows = sqlx::query(
        r#"SELECT query_key,query,engine,hits,max_depth,new_prospects,first_used_at,last_used_at,tokens
           FROM search_query WHERE plan_id=$1 ORDER BY hits DESC, last_used_at DESC LIMIT $2"#,
    )
    .bind(plan_id)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| SearchQueryRow {
            query_key: r.get(0),
            query: r.get(1),
            engine: r.get(2),
            hits: r.get::<i32, _>(3) as i64,
            max_depth: r.get::<i32, _>(4) as i64,
            new_prospects: r.get::<i32, _>(5) as i64,
            first_used_at: ts(r.get(6)),
            last_used_at: ts(r.get(7)),
            tokens: r.get(8),
        })
        .collect())
}

pub async fn list_visited_pages(db: &Db, plan_id: i64, limit: i64) -> Result<Vec<VisitedPageRow>> {
    let rows = sqlx::query(
        r#"SELECT url_key,url,host,visits,first_seen_at,last_seen_at FROM visited_page
           WHERE plan_id=$1 ORDER BY last_seen_at ASC LIMIT $2"#,
    )
    .bind(plan_id)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| VisitedPageRow {
            url_key: r.get(0),
            url: r.get(1),
            host: r.get(2),
            visits: r.get::<i32, _>(3) as i64,
            first_seen_at: ts(r.get(4)),
            last_seen_at: ts(r.get(5)),
        })
        .collect())
}

pub async fn prune_search_trail(db: &Db, plan_id: i64) -> Result<()> {
    sqlx::query(
        r#"DELETE FROM search_query WHERE plan_id=$1 AND query_key NOT IN
           (SELECT query_key FROM search_query WHERE plan_id=$1 ORDER BY last_used_at DESC LIMIT $2)"#,
    )
    .bind(plan_id)
    .bind(MAX_QUERIES_PER_PLAN)
    .execute(db)
    .await?;
    sqlx::query(
        r#"DELETE FROM visited_page WHERE plan_id=$1 AND url_key NOT IN
           (SELECT url_key FROM visited_page WHERE plan_id=$1 ORDER BY last_seen_at DESC LIMIT $2)"#,
    )
    .bind(plan_id)
    .bind(MAX_PAGES_PER_PLAN)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn search_trail_counts(db: &Db, plan_id: i64) -> Result<(i64, i64)> {
    let row = sqlx::query(
        r#"SELECT (SELECT count(*) FROM search_query WHERE plan_id=$1), (SELECT count(*) FROM visited_page WHERE plan_id=$1)"#,
    )
    .bind(plan_id)
    .fetch_one(db)
    .await?;
    Ok((row.get(0), row.get(1)))
}

// ---------------------------------------------------------------------------
// Prompt variants
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptVariant {
    pub prompt_hash: String,
    pub prompt: String,
    pub origin: String,
    pub created_at: String,
    pub executions: i64,
    pub new_prospects: i64,
}

pub async fn save_prompt_variant(db: &Db, plan_id: i64, hash: &str, prompt: &str, origin: &str) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO prompt_variant (plan_id,prompt_hash,prompt,origin) VALUES ($1,$2,$3,$4)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(plan_id)
    .bind(hash)
    .bind(prompt)
    .bind(origin)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn load_prompt_variant(db: &Db, plan_id: i64, hash: &str) -> Result<Option<PromptVariant>> {
    let row = sqlx::query(
        r#"SELECT prompt_hash,prompt,origin,created_at,runs,new_prospects FROM prompt_variant
           WHERE plan_id=$1 AND prompt_hash=$2"#,
    )
    .bind(plan_id)
    .bind(hash)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| variant_from(&r)))
}

fn variant_from(r: &sqlx::postgres::PgRow) -> PromptVariant {
    PromptVariant {
        prompt_hash: r.get::<String, _>(0).trim().to_string(),
        prompt: r.get(1),
        origin: r.get(2),
        created_at: ts(r.get(3)),
        executions: r.get::<i32, _>(4) as i64,
        new_prospects: r.get::<i32, _>(5) as i64,
    }
}

pub async fn record_variant_result(db: &Db, plan_id: i64, hash: &str, new_rows: i64) -> Result<()> {
    sqlx::query(
        r#"UPDATE prompt_variant SET runs = runs + 1, new_prospects = new_prospects + $3
           WHERE plan_id=$1 AND prompt_hash=$2"#,
    )
    .bind(plan_id)
    .bind(hash)
    .bind(new_rows as i32)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn list_prompt_variants(db: &Db, plan_id: i64) -> Result<Vec<PromptVariant>> {
    let rows = sqlx::query(
        r#"SELECT prompt_hash,prompt,origin,created_at,runs,new_prospects FROM prompt_variant
           WHERE plan_id=$1 ORDER BY new_prospects DESC, runs DESC, created_at DESC"#,
    )
    .bind(plan_id)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(variant_from).collect())
}

/// One execution of a plan, joined to the plan's name so a run list needs one
/// query. `AccountId` is loaded (the pipeline meters against it) but never
/// serialized — a run's JSON goes to the browser.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct ExecutionRecord {
    pub execution_id: i64,
    /// The remote browser session, when there is one. Never sent to a browser:
    /// it is the key to a viewing URL, handed out only after an ownership check.
    #[serde(skip)]
    pub browser_session_id: String,
    pub plan_id: i64,
    #[serde(skip)]
    pub account_id: i64,
    /// The plan's name, from the join.
    pub source: String,
    pub status: String,
    pub trigger: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub exit_code: Option<i32>,
    pub args_json: Value,
    pub new_prospects: i32,
    /// Rows looked up and not kept for lacking a must-have.
    #[sqlx(default)]
    pub not_kept: i32,
    /// Searches made through the search API; 0 = searched in the browser.
    #[sqlx(default)]
    pub web_searches: i32,
    /// Why the run ended before its work was done: `low_yield` (its lookups
    /// kept almost nobody) or `token_limit`. "" = it did not.
    #[sqlx(default)]
    pub stopped_reason: String,
    /// What it had found by then, in words for the run's page.
    #[sqlx(default)]
    pub stopped_note: String,
    /// Billable tokens this run spent — input + output, cache reads excluded
    /// (they are the provider's discount, not new work).
    pub input_tokens: i64,
    pub output_tokens: i64,
    #[serde(skip)]
    pub pid: Option<i32>,
    /// The DevTools port this run's Chrome was given, set at creation.
    #[serde(skip)]
    pub cdp_port: Option<i32>,
    /// The workspace's own rate per million tokens, if an operator set one.
    #[serde(skip)]
    #[sqlx(default)]
    pub sell_rate: Option<f64>,
}

impl ExecutionRecord {
    /// What this run is billed at: tokens valued at the account's sell rate.
    /// The customer's number, not our cost.
    pub fn cost_usd(&self) -> f64 {
        (self.input_tokens + self.output_tokens) as f64 * effective_sell_rate(self.sell_rate) / 1e6
    }

    /// What each thing it found cost. `None` when it found nothing — which is
    /// the case worth seeing, so it is a distinct answer rather than infinity.
    pub fn cost_per_result(&self) -> Option<f64> {
        (self.new_prospects > 0).then(|| self.cost_usd() / self.new_prospects as f64)
    }
}

const EXECUTION_COLS: &str = r#"r.execution_id,r.plan_id,r.account_id,p.source,r.status,r.trigger,r.started_at,r.browser_session_id,
r.finished_at,r.exit_code,r.args_json,r.new_prospects,r.not_kept,r.web_searches,r.stopped_reason,r.stopped_note,r.input_tokens,r.output_tokens,r.pid,r.cdp_port,
(SELECT a.sell_usd_per_mtoken FROM account a WHERE a.account_id=r.account_id) AS sell_rate"#;

pub async fn create_execution(db: &Db, account_id: i64, plan_id: i64, trigger: &str, args: &Value, cdp_port: u16) -> Result<i64> {
    Ok(sqlx::query_scalar(
        r#"INSERT INTO execution (plan_id,account_id,trigger,args_json,cdp_port) VALUES ($1,$2,$3,$4,$5) RETURNING execution_id"#,
    )
    .bind(plan_id)
    .bind(account_id)
    .bind(trigger)
    .bind(args)
    .bind(cdp_port as i32)
    .fetch_one(db)
    .await?)
}

pub async fn set_execution_running(db: &Db, execution_id: i64, pid: Option<u32>) -> Result<()> {
    sqlx::query(r#"UPDATE execution SET status='running', pid=$2 WHERE execution_id=$1 AND status='queued'"#)
        .bind(execution_id)
        .bind(pid.map(|p| p as i32))
        .execute(db)
        .await?;
    Ok(())
}

/// A page a plan watches, and the links it carried when last read.
pub struct WatchedPage {
    pub url: String,
    pub links: Vec<String>,
}

pub async fn watched_pages(db: &Db, account_id: i64, plan_id: i64) -> Result<Vec<WatchedPage>> {
    let rows = sqlx::query(r#"SELECT url, links FROM watched_page WHERE plan_id=$1 AND account_id=$2 ORDER BY result_links DESC LIMIT 8"#)
        .bind(plan_id)
        .bind(account_id)
        .fetch_all(db)
        .await?;
    Ok(rows
        .iter()
        .map(|r| WatchedPage { url: r.get(0), links: serde_json::from_str(&r.get::<String, _>(1)).unwrap_or_default() })
        .collect())
}

pub async fn upsert_watched_page(db: &Db, account_id: i64, plan_id: i64, url_key: &str, url: &str, links: &[String], result_links: i32) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO watched_page (plan_id,account_id,url_key,url,links,result_links) VALUES ($1,$2,$3,$4,$5,$6)
           ON CONFLICT (plan_id,url_key) DO UPDATE SET url=excluded.url, links=excluded.links,
             result_links=excluded.result_links, checked_at=now()"#,
    )
    .bind(plan_id)
    .bind(account_id)
    .bind(url_key)
    .bind(url)
    .bind(serde_json::to_string(links).unwrap_or_else(|_| "[]".into()))
    .bind(result_links)
    .execute(db)
    .await?;
    Ok(())
}

/// Pages that stopped qualifying are forgotten, so a plan never waits on a
/// page it no longer reads.
pub async fn forget_watched_pages_except(db: &Db, account_id: i64, plan_id: i64, keep: &[String]) -> Result<()> {
    sqlx::query(r#"DELETE FROM watched_page WHERE plan_id=$1 AND account_id=$2 AND NOT (url_key = ANY($3))"#)
        .bind(plan_id)
        .bind(account_id)
        .bind(keep)
        .execute(db)
        .await?;
    Ok(())
}

/// Where this plan's stored results live on the web — what makes a page that
/// links to them a listing page.
pub async fn result_urls(db: &Db, account_id: i64, plan_id: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(r#"SELECT url FROM artifact WHERE plan_id=$1 AND account_id=$2 AND url <> '' ORDER BY artifact_id DESC LIMIT 2000"#)
        .bind(plan_id)
        .bind(account_id)
        .fetch_all(db)
        .await?)
}

pub async fn mark_execution_skipped(db: &Db, account_id: i64, execution_id: i64, reason: &str) -> Result<()> {
    sqlx::query(r#"UPDATE execution SET skipped_reason=$3 WHERE execution_id=$1 AND account_id=$2"#)
        .bind(execution_id)
        .bind(account_id)
        .bind(reason)
        .execute(db)
        .await?;
    Ok(())
}

/// How many of this plan's most recent finished runs in a row were skipped.
pub async fn skip_streak(db: &Db, account_id: i64, plan_id: i64) -> Result<i64> {
    let recent: Vec<String> = sqlx::query_scalar(
        r#"SELECT skipped_reason FROM execution WHERE plan_id=$1 AND account_id=$2 AND status='succeeded'
           ORDER BY execution_id DESC LIMIT 10"#,
    )
    .bind(plan_id)
    .bind(account_id)
    .fetch_all(db)
    .await?;
    Ok(recent.iter().take_while(|r| !r.is_empty()).count() as i64)
}

/// Record the model the scrape stage runs on, for the admin's cost estimate.
pub async fn set_execution_model(db: &Db, account_id: i64, execution_id: i64, model: &str) -> Result<()> {
    sqlx::query(r#"UPDATE execution SET model_scrape=$3 WHERE execution_id=$1 AND account_id=$2"#)
        .bind(execution_id)
        .bind(account_id)
        .bind(model.chars().take(160).collect::<String>())
        .execute(db)
        .await?;
    Ok(())
}

/// Record why a run is ending early, just before it is finished.
pub async fn set_execution_stopped(db: &Db, execution_id: i64, reason: &str, note: &str) -> Result<()> {
    sqlx::query(r#"UPDATE execution SET stopped_reason=$2, stopped_note=left($3, 300) WHERE execution_id=$1"#)
        .bind(execution_id)
        .bind(reason)
        .bind(note)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn finish_execution(db: &Db, execution_id: i64, status: &str, exit_code: Option<i32>) -> Result<()> {
    let n = sqlx::query(
        r#"UPDATE execution SET status=$2, exit_code=$3, finished_at=now() WHERE execution_id=$1 AND status IN ('queued','running')"#,
    )
    .bind(execution_id)
    .bind(status)
    .bind(exit_code)
    .execute(db)
    .await?
    .rows_affected();
    // Only when this call is the one that finished it. The WHERE clause makes
    // finishing first-writer-wins — a worker and a reaper can both call this for
    // the same run — and an event per caller would announce the run twice.
    if n > 0 {
        let (account_id, plan_id) = execution_owner(db, execution_id).await.unwrap_or((None, None));
        crate::bus::publish(
            crate::bus::subject::RUN_FINISHED,
            account_id,
            serde_json::json!({
                "execution_id": execution_id,
                "plan_id": plan_id,
                "status": status,
                "exit_code": exit_code,
            }),
        )
        .await;
    }
    Ok(())
}

/// Who an execution belongs to, for putting an account on an event published
/// from a function that was only given the execution id.
async fn execution_owner(db: &Db, execution_id: i64) -> Result<(Option<i64>, Option<i64>)> {
    let row = sqlx::query(r#"SELECT account_id,plan_id FROM execution WHERE execution_id=$1"#)
        .bind(execution_id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| (r.get::<Option<i64>, _>("account_id"), r.get::<Option<i64>, _>("plan_id"))).unwrap_or((None, None)))
}

/// Records which remote browser session this execution is driving.
pub async fn set_execution_browser_session(db: &Db, execution_id: i64, session_id: &str) -> Result<()> {
    sqlx::query(r#"UPDATE execution SET browser_session_id=$2 WHERE execution_id=$1"#)
        .bind(execution_id)
        .bind(session_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Bring a run's "found" count up to date while it is still going: everything
/// its plan first saw since the run started. Called after each row is saved,
/// so the plan's page counts along with the run, and a run that is stopped,
/// fails or runs out of credit still says what it kept (those endings never
/// wrote a count of their own).
pub async fn refresh_execution_found(db: &Db, execution_id: i64) -> Result<()> {
    sqlx::query(
        r#"UPDATE execution e SET new_prospects =
             (SELECT count(*) FROM prospect WHERE plan_id=e.plan_id AND first_seen_utc >= e.started_at)::int
           + (SELECT count(*) FROM artifact WHERE plan_id=e.plan_id AND first_seen_utc >= e.started_at)::int
           WHERE e.execution_id=$1"#,
    )
    .bind(execution_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Counts searches a run made through the search API.
pub async fn add_execution_web_searches(db: &Db, execution_id: i64, n: i64) -> Result<()> {
    sqlx::query(r#"UPDATE execution SET web_searches = web_searches + $2 WHERE execution_id=$1"#)
        .bind(execution_id)
        .bind(n as i32)
        .execute(db)
        .await?;
    Ok(())
}

/// How long a row turned away for lacking a must-have stays turned away. Long
/// enough that back-to-back and weekly runs do not pay for it twice; short
/// enough that a page which has since gained an address is found again.
pub const TURNED_AWAY_DAYS: i32 = 14;

/// Remembers a row a plan looked up and did not keep, and counts it on the run.
///
/// `row` is the row as it stands, details and all: what lets a later change
/// to the plan's must-haves be applied to it without looking it up again
/// (`turned_away_under_other`).
#[allow(clippy::too_many_arguments)]
pub async fn turn_away(db: &Db, plan_id: i64, execution_id: Option<i64>, key: &str, label: &str, reason: &str, require: &str, row: Option<&Value>) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO turned_away (plan_id,source_key,label,reason,require_contact,row_json) VALUES ($1,$2,$3,$4,$5,$6)
           ON CONFLICT (plan_id,source_key) DO UPDATE SET label=excluded.label, reason=excluded.reason,
             require_contact=excluded.require_contact, row_json=coalesce(excluded.row_json, turned_away.row_json), turned_away_at=now()"#,
    )
    .bind(plan_id)
    .bind(key)
    .bind(label)
    .bind(reason)
    .bind(require)
    .bind(row)
    .execute(db)
    .await?;
    if let Some(id) = execution_id {
        sqlx::query(r#"UPDATE execution SET not_kept = not_kept + 1 WHERE execution_id=$1"#).bind(id).execute(db).await?;
    }
    Ok(())
}

/// How long a turned-away row's details are good for holding against new
/// must-haves. Longer than `TURNED_AWAY_DAYS`: that is how long we refuse to
/// pay for the same lookup again; this is how long its answer is worth using.
pub const TURNED_AWAY_RECHECK_DAYS: i32 = 60;

/// Rows this plan turned away under must-haves other than the ones it has
/// now, with the details they were turned away with: (key, row).
pub async fn turned_away_under_other(db: &Db, plan_id: i64, require: &str) -> Result<Vec<(String, Value)>> {
    let rows = sqlx::query(
        r#"SELECT source_key, row_json FROM turned_away WHERE plan_id=$1 AND require_contact<>$2 AND row_json IS NOT NULL
           AND turned_away_at > now() - make_interval(days => $3) ORDER BY turned_away_at LIMIT 500"#,
    )
    .bind(plan_id)
    .bind(require)
    .bind(TURNED_AWAY_RECHECK_DAYS)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(|r| (r.get::<String, _>("source_key"), r.get::<Value, _>("row_json"))).collect())
}

/// A turned-away row held against the plan's new must-haves: kept now (it is
/// no longer turned away), or still lacking, which is recorded under the new
/// must-haves so it is neither rechecked nor looked up again. When it was
/// turned away is left as it was.
pub async fn settle_turned_away(db: &Db, plan_id: i64, key: &str, still_missing: Option<(&str, &str)>) -> Result<()> {
    match still_missing {
        None => sqlx::query(r#"DELETE FROM turned_away WHERE plan_id=$1 AND source_key=$2"#).bind(plan_id).bind(key).execute(db).await?,
        Some((reason, require)) => sqlx::query(r#"UPDATE turned_away SET reason=$3, require_contact=$4 WHERE plan_id=$1 AND source_key=$2"#)
            .bind(plan_id)
            .bind(key)
            .bind(reason)
            .bind(require)
            .execute(db)
            .await?,
    };
    Ok(())
}

/// Keys this plan turned away recently, under the must-haves it has now.
pub async fn turned_away_keys(db: &Db, plan_id: i64, require: &str) -> Result<std::collections::HashSet<String>> {
    let keys: Vec<String> = sqlx::query_scalar(
        r#"SELECT source_key FROM turned_away WHERE plan_id=$1 AND require_contact=$2
           AND turned_away_at > now() - make_interval(days => $3)"#,
    )
    .bind(plan_id)
    .bind(require)
    .bind(TURNED_AWAY_DAYS)
    .fetch_all(db)
    .await?;
    Ok(keys.into_iter().collect())
}

/// Who those were, newest first, for the search's "already checked" list.
pub async fn turned_away_labels(db: &Db, plan_id: i64, require: &str, limit: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        r#"SELECT label FROM turned_away WHERE plan_id=$1 AND require_contact=$2 AND label <> ''
           AND turned_away_at > now() - make_interval(days => $3)
           ORDER BY turned_away_at DESC LIMIT $4"#,
    )
    .bind(plan_id)
    .bind(require)
    .bind(TURNED_AWAY_DAYS)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// What another plan in the workspace found for a person.
pub struct KnownPerson {
    pub email: String,
    pub email_status: String,
    pub phone: String,
    pub linkedin: String,
    pub title: String,
    pub website: String,
    pub location: String,
}

/// The same person (name and company, case aside) as another plan of this
/// account has them, if it found an email for them in the last 90 days.
pub async fn known_person(db: &Db, account_id: i64, plan_id: i64, name: &str, company: &str) -> Result<Option<KnownPerson>> {
    let row = sqlx::query(
        r#"SELECT email,email_status,phone,linkedin,title,website,location FROM prospect
           WHERE account_id=$1 AND plan_id<>$2
             AND lower(btrim(name))=lower(btrim($3)) AND lower(btrim(company))=lower(btrim($4))
             AND email<>'' AND email_status<>'undeliverable' AND last_seen_utc > now() - interval '90 days'
           ORDER BY last_seen_utc DESC LIMIT 1"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .bind(name)
    .bind(company)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| KnownPerson {
        email: r.get(0),
        email_status: r.get(1),
        phone: r.get(2),
        linkedin: r.get(3),
        title: r.get(4),
        website: r.get(5),
        location: r.get(6),
    }))
}

/// Sites a search call opened and returned nothing from, for the plan as it
/// is now (`shape`). Ones remembered under another shape, or too long ago, go
/// first; a site already remembered keeps its first date, so a firm is looked
/// at again after `TURNED_AWAY_DAYS` however often a run brushes past it.
pub async fn pass_over(db: &Db, plan_id: i64, shape: &str, hosts: &[String]) -> Result<()> {
    prune_passed_over(db, plan_id, shape).await?;
    for host in hosts.iter().take(200) {
        sqlx::query(r#"INSERT INTO passed_over (plan_id,host,plan_shape) VALUES ($1,$2,$3) ON CONFLICT (plan_id,host) DO NOTHING"#)
            .bind(plan_id)
            .bind(host)
            .bind(shape)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// Forgets what an edited plan's old self passed over, and what has aged out.
pub async fn prune_passed_over(db: &Db, plan_id: i64, shape: &str) -> Result<()> {
    sqlx::query(r#"DELETE FROM passed_over WHERE plan_id=$1 AND (plan_shape<>$2 OR passed_at < now() - make_interval(days => $3))"#)
        .bind(plan_id)
        .bind(shape)
        .bind(TURNED_AWAY_DAYS)
        .execute(db)
        .await?;
    Ok(())
}

/// A site that has now given a result is no longer passed over.
pub async fn unpass(db: &Db, plan_id: i64, hosts: &[String]) -> Result<()> {
    if hosts.is_empty() {
        return Ok(());
    }
    sqlx::query(r#"DELETE FROM passed_over WHERE plan_id=$1 AND host = ANY($2)"#).bind(plan_id).bind(hosts).execute(db).await?;
    Ok(())
}

/// The sites passed over, newest first, for the search's prompt.
pub async fn passed_over(db: &Db, plan_id: i64, shape: &str, limit: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        r#"SELECT host FROM passed_over WHERE plan_id=$1 AND plan_shape=$2
           AND passed_at > now() - make_interval(days => $3) ORDER BY passed_at DESC, host LIMIT $4"#,
    )
    .bind(plan_id)
    .bind(shape)
    .bind(TURNED_AWAY_DAYS)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// How long a row found and not yet looked up is worth going back to.
pub const CANDIDATE_DAYS: i32 = 7;

/// Rows a search found that this run did not get to, for the next one. A row
/// already saved keeps its first date, so it still ages out.
pub async fn save_candidates(db: &Db, plan_id: i64, shape: &str, rows: &[(String, Value)]) -> Result<()> {
    sqlx::query(r#"DELETE FROM candidate WHERE plan_id=$1 AND (plan_shape<>$2 OR found_at < now() - make_interval(days => $3))"#)
        .bind(plan_id)
        .bind(shape)
        .bind(CANDIDATE_DAYS)
        .execute(db)
        .await?;
    for (key, row) in rows.iter().take(500) {
        sqlx::query(r#"INSERT INTO candidate (plan_id,source_key,row_json,plan_shape) VALUES ($1,$2,$3,$4) ON CONFLICT (plan_id,source_key) DO NOTHING"#)
            .bind(plan_id)
            .bind(key)
            .bind(row)
            .bind(shape)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// Saved rows for the plan as it is now, oldest first.
pub async fn load_candidates(db: &Db, plan_id: i64, shape: &str, limit: i64) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar(
        r#"SELECT row_json FROM candidate WHERE plan_id=$1 AND plan_shape=$2
           AND found_at > now() - make_interval(days => $3) ORDER BY found_at, source_key LIMIT $4"#,
    )
    .bind(plan_id)
    .bind(shape)
    .bind(CANDIDATE_DAYS)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

// ---- runs in the person's own browser (web/ext_linkedin.rs) ----

/// `execution.trigger` of a run the Chrome extension carries out. No worker
/// and no local slot ever picks one up.
pub const BROWSER_TRIGGER: &str = "browser";
/// How such a run's log begins a line for an address it opened.
pub const BROWSER_OPENED: &str = "opened ";

pub async fn count_candidates_since(db: &Db, plan_id: i64, since: DateTime<Utc>) -> Result<i64> {
    Ok(sqlx::query_scalar(r#"SELECT count(*) FROM candidate WHERE plan_id=$1 AND found_at >= $2"#).bind(plan_id).bind(since).fetch_one(db).await?)
}

/// Every LinkedIn link a plan already holds someone by, waiting ones included.
pub async fn plan_linkedin_links(db: &Db, account_id: i64, plan_id: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        r#"SELECT linkedin FROM prospect WHERE account_id=$1 AND plan_id=$2 AND linkedin <> ''
           UNION SELECT source_key FROM prospect WHERE account_id=$1 AND plan_id=$2 AND source_key LIKE 'linkedin.com/in/%'
           UNION SELECT c.source_key FROM candidate c JOIN plan p ON p.plan_id=c.plan_id
             WHERE p.account_id=$1 AND c.plan_id=$2 AND c.source_key LIKE 'linkedin.com/in/%'"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .fetch_all(db)
    .await?)
}

/// Fill a LinkedIn-found person's blank email or phone. False when there was
/// nothing to fill.
pub async fn fill_prospect_contact(db: &Db, account_id: i64, plan_id: i64, key: &str, email: &str, phone: &str) -> Result<bool> {
    let n = sqlx::query(
        r#"UPDATE prospect SET
             email = CASE WHEN email='' THEN $4 ELSE email END,
             email_status = CASE WHEN email='' AND $4<>'' THEN '' ELSE email_status END,
             phone = CASE WHEN phone='' THEN $5 ELSE phone END,
             last_seen_utc = now()
           WHERE account_id=$1 AND plan_id=$2 AND source_key=$3 AND ((email='' AND $4<>'') OR (phone='' AND $5<>''))"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .bind(key)
    .bind(email)
    .bind(phone)
    .execute(db)
    .await?
    .rows_affected();
    Ok(n > 0)
}

/// The addresses a plan's earlier browser runs opened, newest first.
pub async fn browser_run_pages(db: &Db, plan_id: i64, except: i64, limit: i64) -> Result<Vec<String>> {
    let lines: Vec<String> = sqlx::query_scalar(
        r#"SELECT l.line FROM execution_log l JOIN execution e ON e.execution_id=l.execution_id
           WHERE e.plan_id=$1 AND e.trigger='browser' AND e.execution_id<>$2 AND l.line LIKE 'opened https://%' AND l.line NOT LIKE '%linkedin.com/in/%'
           ORDER BY l.execution_id DESC, l.seq DESC LIMIT $3"#,
    )
    .bind(plan_id)
    .bind(except)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(lines.into_iter().filter_map(|l| l.strip_prefix(BROWSER_OPENED).map(str::to_string)).collect())
}

/// Browser runs nothing has been heard from for `secs`.
pub async fn silent_browser_runs(db: &Db, secs: i64) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        r#"SELECT execution_id FROM execution WHERE trigger='browser' AND status IN ('queued','running')
           AND coalesce(heartbeat_at, started_at) < now() - make_interval(secs => $1)"#,
    )
    .bind(secs as f64)
    .fetch_all(db)
    .await?)
}

/// Rows a run has now dealt with (kept, turned away or unusable).
pub async fn drop_candidates(db: &Db, plan_id: i64, keys: &[String]) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    sqlx::query(r#"DELETE FROM candidate WHERE plan_id=$1 AND source_key = ANY($2)"#).bind(plan_id).bind(keys).execute(db).await?;
    Ok(())
}

pub async fn set_execution_new_prospects(db: &Db, execution_id: i64, n: i64) -> Result<()> {
    sqlx::query(r#"UPDATE execution SET new_prospects=$2 WHERE execution_id=$1"#)
        .bind(execution_id)
        .bind(n as i32)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn get_execution(db: &Db, account_id: i64, execution_id: i64) -> Result<Option<ExecutionRecord>> {
    let row = sqlx::query(&format!(
        r#"SELECT {EXECUTION_COLS} FROM execution r JOIN plan p ON p.plan_id=r.plan_id WHERE r.account_id=$1 AND r.execution_id=$2"#
    ))
    .bind(account_id)
    .bind(execution_id)
    .fetch_optional(db)
    .await?;
    row.map(|r| ExecutionRecord::from_row(&r).map_err(Into::into)).transpose()
}

pub async fn get_execution_unscoped(db: &Db, execution_id: i64) -> Result<Option<ExecutionRecord>> {
    let row = sqlx::query(&format!(
        r#"SELECT {EXECUTION_COLS} FROM execution r JOIN plan p ON p.plan_id=r.plan_id WHERE r.execution_id=$1"#
    ))
    .bind(execution_id)
    .fetch_optional(db)
    .await?;
    row.map(|r| ExecutionRecord::from_row(&r).map_err(Into::into)).transpose()
}

pub async fn list_executions(db: &Db, account_id: i64, plan_id: Option<i64>, limit: i64) -> Result<Vec<ExecutionRecord>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {EXECUTION_COLS} FROM execution r JOIN plan p ON p.plan_id=r.plan_id
           WHERE r.account_id=$1 AND ($2::bigint IS NULL OR r.plan_id=$2) ORDER BY r.execution_id DESC LIMIT $3"#
    ))
    .bind(account_id)
    .bind(plan_id)
    .bind(limit.clamp(1, 500))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(ExecutionRecord::from_row).collect::<Result<Vec<_>, _>>()?)
}

pub async fn active_execution_for_plan(db: &Db, plan_id: i64) -> Result<Option<ExecutionRecord>> {
    let row = sqlx::query(&format!(
        r#"SELECT {EXECUTION_COLS} FROM execution r JOIN plan p ON p.plan_id=r.plan_id
           WHERE r.plan_id=$1 AND r.status IN ('queued','running') ORDER BY r.execution_id DESC LIMIT 1"#
    ))
    .bind(plan_id)
    .fetch_optional(db)
    .await?;
    row.map(|r| ExecutionRecord::from_row(&r).map_err(Into::into)).transpose()
}

/// Runs left 'running' by a server that died. Called at startup, before the
/// scheduler can be fooled into thinking those plans are busy.
pub async fn abandon_stale_executions(db: &Db) -> Result<u64> {
    Ok(sqlx::query(
        r#"UPDATE execution SET status='failed', finished_at=now(), exit_code=-1 WHERE status IN ('queued','running')"#,
    )
    .execute(db)
    .await?
    .rows_affected())
}

pub async fn append_execution_log(db: &Db, execution_id: i64, stream: &str, line: &str) -> Result<i64> {
    let seq: i64 = sqlx::query_scalar(
        r#"INSERT INTO execution_log (execution_id,seq,stream,line)
           SELECT $1, coalesce(max(seq),0)+1, $2, $3 FROM execution_log WHERE execution_id=$1 RETURNING seq"#,
    )
    .bind(execution_id)
    .bind(stream)
    .bind(line)
    .fetch_one(db)
    .await
    .map(|s: i32| s as i64)?;
    Ok(seq)
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecutionLogLine {
    pub seq: i64,
    pub ts: String,
    pub stream: String,
    pub line: String,
}

pub async fn list_execution_logs(db: &Db, execution_id: i64, after_seq: i64, limit: i64) -> Result<Vec<ExecutionLogLine>> {
    let rows = sqlx::query(
        r#"SELECT seq,ts,stream,line FROM execution_log WHERE execution_id=$1 AND seq > $2 ORDER BY seq LIMIT $3"#,
    )
    .bind(execution_id)
    .bind(after_seq as i32)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| ExecutionLogLine {
            seq: r.get::<i32, _>(0) as i64,
            ts: ts(r.get(1)),
            stream: r.get(2),
            line: r.get(3),
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Schedules
// ---------------------------------------------------------------------------

pub fn normalize_schedule_time(time: &str) -> Result<String> {
    let t = time.trim();
    if t.is_empty() {
        return Ok(String::new());
    }
    let parsed = NaiveTime::parse_from_str(t, "%H:%M").map_err(|_| anyhow!("schedule time must be HH:MM, got {t:?}"))?;
    Ok(parsed.format("%H:%M").to_string())
}

pub fn normalize_schedule_days(days: &str) -> Result<String> {
    let mut out: Vec<u32> = Vec::new();
    for part in days.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let d: u32 = part.parse().map_err(|_| anyhow!("schedule day must be 0-6, got {part:?}"))?;
        if d > 6 {
            bail!("schedule day must be 0-6, got {d}");
        }
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out.sort_unstable();
    if out.len() == 7 {
        return Ok(String::new());
    }
    Ok(out.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(","))
}

/// The next UTC instant a plan's local schedule fires after `now`.
pub fn next_fire(time: &str, days: &str, tz_name: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let t = NaiveTime::parse_from_str(time.trim(), "%H:%M").ok()?;
    let tz: chrono_tz::Tz = tz_name.parse().unwrap_or(chrono_tz::UTC);
    let allowed: Vec<u32> = days.split(',').filter_map(|d| d.trim().parse().ok()).collect();
    let local_now = now.with_timezone(&tz);
    for offset in 0..8 {
        let day = local_now.date_naive() + Duration::days(offset);
        let weekday = day.weekday().num_days_from_sunday();
        if !allowed.is_empty() && !allowed.contains(&weekday) {
            continue;
        }
        let candidate = tz.from_local_datetime(&day.and_time(t)).earliest()?;
        if candidate > local_now {
            return Some(candidate.with_timezone(&Utc));
        }
    }
    None
}

/// A scheduled plan as the operator's schedule view shows it, across every
/// workspace: who it belongs to, when it fires, and how long its runs take.
#[derive(Debug, Clone, Serialize)]
pub struct ScheduledPlan {
    pub plan_id: i64,
    pub account_id: i64,
    pub plan: String,
    pub owner_email: String,
    pub timezone: String,
    pub schedule_time: String,
    pub schedule_days: String,
    pub next_run_at: Option<DateTime<Utc>>,
    pub effort: String,
    /// Mean of its last ten finished runs, in minutes; `None` without history.
    pub avg_minutes: Option<f64>,
    pub runs_measured: i64,
    pub last_status: String,
    pub last_started_at: Option<DateTime<Utc>>,
}

/// Every plan with a schedule switched on, in every workspace. Operator-only:
/// the admin's schedule page, which is the whole installation's.
pub async fn all_scheduled_plans(db: &Db) -> Result<Vec<ScheduledPlan>> {
    let rows = sqlx::query(
        r#"SELECT p.plan_id, p.account_id, p.source, coalesce(a.email,'') AS email, coalesce(nullif(a.timezone,''),'UTC') AS tz,
                  p.schedule_time, p.schedule_days, p.next_run_at, p.effort,
                  d.avg_minutes, coalesce(d.n,0) AS n,
                  coalesce(l.status,'') AS last_status, l.started_at AS last_started_at
           FROM plan p
           LEFT JOIN account a ON a.account_id = p.account_id
           LEFT JOIN LATERAL (
               SELECT avg(extract(epoch FROM (r.finished_at - r.started_at)) / 60.0)::float8 AS avg_minutes, count(*) AS n
               FROM (SELECT started_at, finished_at FROM execution
                     WHERE plan_id = p.plan_id AND finished_at IS NOT NULL AND status = 'succeeded'
                     ORDER BY execution_id DESC LIMIT 10) r
           ) d ON true
           LEFT JOIN LATERAL (
               SELECT status, started_at FROM execution WHERE plan_id = p.plan_id ORDER BY execution_id DESC LIMIT 1
           ) l ON true
           WHERE p.schedule_enabled AND p.schedule_time <> ''
           ORDER BY p.next_run_at NULLS LAST, p.plan_id"#,
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| ScheduledPlan {
            plan_id: r.get("plan_id"),
            account_id: r.get("account_id"),
            plan: r.get("source"),
            owner_email: r.get("email"),
            timezone: r.get("tz"),
            schedule_time: r.get("schedule_time"),
            schedule_days: r.get("schedule_days"),
            next_run_at: r.get("next_run_at"),
            effort: r.get("effort"),
            avg_minutes: r.get("avg_minutes"),
            runs_measured: r.get("n"),
            last_status: r.get("last_status"),
            last_started_at: r.get("last_started_at"),
        })
        .collect())
}

/// Runs going or waiting right now, across every workspace, for the timeline.
/// (execution_id, plan_id, plan name, status, started_at)
pub async fn active_runs_all(db: &Db) -> Result<Vec<(i64, i64, String, String, DateTime<Utc>)>> {
    Ok(sqlx::query_as(
        r#"SELECT e.execution_id, e.plan_id, p.source, e.status, e.started_at
           FROM execution e JOIN plan p ON p.plan_id = e.plan_id
           WHERE e.status IN ('queued','running') ORDER BY e.started_at"#,
    )
    .fetch_all(db)
    .await?)
}

/// How many runs the installation can execute at once: the local process
/// pool's children plus every running worker VM's slots, on enabled hosts.
pub async fn run_capacity(db: &Db) -> Result<i64> {
    Ok(sqlx::query_scalar(
        r#"SELECT (coalesce((SELECT sum(pool_size) FROM host WHERE enabled AND endpoint = ''), 0)
                 + coalesce((SELECT sum(v.slots) FROM vm v JOIN host h ON h.host_id = v.host_id
                             WHERE h.enabled AND v.role = 'worker' AND v.status = 'Running'), 0))::bigint"#,
    )
    .fetch_one(db)
    .await?)
}

/// Every time a schedule fires in `[from, to)`, by the same rule the scheduler
/// uses (`next_fire`), capped so a mistake cannot produce a flood.
pub fn fires_between(time: &str, days: &str, tz: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<DateTime<Utc>> {
    let mut out = Vec::new();
    let mut cursor = from - Duration::seconds(1);
    while out.len() < 64 {
        match next_fire(time, days, tz, cursor) {
            Some(t) if t < to => {
                out.push(t);
                cursor = t + Duration::seconds(1);
            }
            _ => break,
        }
    }
    out
}

pub async fn refresh_schedule(db: &Db, plan_id: i64) -> Result<Option<DateTime<Utc>>> {
    let row = sqlx::query(
        r#"SELECT schedule_enabled, schedule_time, schedule_days, account_id
           FROM plan WHERE plan_id=$1"#,
    )
    .bind(plan_id)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let enabled: bool = row.get(0);
    let time: String = row.get(1);
    let days: String = row.get(2);
    let account_id: i64 = row.get(3);
    // The schedule is a local wall-clock, so it needs the account's timezone —
    // which lives in the `Account` table (the auth service's own database in the
    // hosted split). A service that cannot see that table falls back to UTC; a
    // scheduled plan is re-based to the real zone when the user next saves it.
    let tz: String = sqlx::query_scalar::<_, String>(r#"SELECT timezone FROM account WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "UTC".into());
    let next = if enabled && !time.is_empty() { next_fire(&time, &days, &tz, Utc::now()) } else { None };
    sqlx::query(r#"UPDATE plan SET next_run_at=$2 WHERE plan_id=$1"#)
        .bind(plan_id)
        .bind(next)
        .execute(db)
        .await?;
    Ok(next)
}

pub async fn refresh_all_schedules(db: &Db) -> Result<usize> {
    let ids: Vec<i64> = sqlx::query_scalar(r#"SELECT plan_id FROM plan WHERE schedule_enabled"#)
        .fetch_all(db)
        .await?;
    let n = ids.len();
    for id in ids {
        refresh_schedule(db, id).await?;
    }
    Ok(n)
}

pub async fn scheduled_plans_due(db: &Db) -> Result<Vec<(i64, i64)>> {
    let rows = sqlx::query(
        r#"SELECT plan_id,account_id FROM plan WHERE schedule_enabled AND next_run_at IS NOT NULL AND next_run_at <= now()
           ORDER BY next_run_at"#,
    )
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

pub async fn mark_schedule_fired(db: &Db, plan_id: i64) -> Result<()> {
    sqlx::query(r#"UPDATE plan SET last_scheduled_at=now() WHERE plan_id=$1"#)
        .bind(plan_id)
        .execute(db)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// API keys
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct ApiKeyRow {
    pub key_id: i64,
    /// Populated only by `create_api_key`, for the one response that shows it.
    pub token: String,
    /// The signing secret, likewise shown once at creation and never again.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub secret: String,
    /// The stored, encrypted secret. Never serialised — it goes to
    /// `web::signing` to check a signature and nowhere else.
    #[serde(skip)]
    pub secret_sealed: Option<String>,
    pub token_hint: String,
    pub label: String,
    pub plan_id: Option<i64>,
    pub source: String,
    pub allow_cidr: String,
    pub expires_at: String,
    pub created_at: String,
    pub last_used_at: String,
    pub last_used_ip: String,
    pub uses: i64,
    pub revoked: bool,
    pub expired: bool,
    /// 'signed' (the /v1 API) or 'mcp' (the /mcp endpoint, for Claude).
    pub kind: String,
    #[serde(skip)]
    pub account_id: i64,
    /// The teammate who made it; `None` for older keys and operator-issued ones.
    pub created_by: Option<i64>,
}

pub fn new_api_token() -> String {
    let mut buf = [0u8; 24];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut buf);
    format!("psk_{}", hex::encode(buf))
}

const KEY_COLS: &str = r#"k.key_id, k.secret_sealed, k.token_hint, k.label, k.plan_id, coalesce(p.source,'') AS source, k.allow_cidr,
k.expires_at, k.created_at, k.last_used_at, k.last_used_ip, k.uses, k.revoked, k.account_id, k.created_by, k.kind,
(k.expires_at IS NOT NULL AND k.expires_at <= now()) AS expired"#;

fn key_from(r: &sqlx::postgres::PgRow) -> ApiKeyRow {
    ApiKeyRow {
        key_id: r.get("key_id"),
        token: String::new(),
        secret: String::new(),
        secret_sealed: r.get("secret_sealed"),
        token_hint: r.get("token_hint"),
        label: r.get("label"),
        plan_id: r.get("plan_id"),
        source: r.get("source"),
        allow_cidr: r.get("allow_cidr"),
        expires_at: ts(r.get("expires_at")),
        created_at: ts(r.get("created_at")),
        last_used_at: ts(r.get("last_used_at")),
        last_used_ip: r.get("last_used_ip"),
        uses: r.get::<i32, _>("uses") as i64,
        revoked: r.get("revoked"),
        expired: r.get("expired"),
        kind: r.get("kind"),
        account_id: r.get("account_id"),
        created_by: r.get("created_by"),
    }
}

pub async fn create_api_key(
    db: &Db,
    account_id: i64,
    created_by: Option<i64>,
    label: &str,
    plan_id: Option<i64>,
    expires_in_days: i64,
    allow_cidr: &str,
    mcp: bool,
) -> Result<ApiKeyRow> {
    if let Some(pid) = plan_id {
        if get_plan(db, account_id, pid).await?.is_none() {
            bail!("plan not found");
        }
    }
    crate::cidr::parse_list(allow_cidr).map_err(|e| anyhow!("allowed addresses: {e}"))?;
    // An MCP key is the bearer credential itself (Claude cannot sign), so it
    // has no secret, a prefix that says what it is, and works only at /mcp.
    let token = if mcp { new_api_token().replacen("psk_", "hwm_", 1) } else { new_api_token() };
    let hash = sha256_hex(&token);
    let hint: String = token.chars().take(12).collect();
    // A signing secret, sealed for storage. `None` when the deployment has no
    // signing key configured — the key then works as a bearer token, which is
    // how every key worked before signing existed.
    let secret = crate::web::signing::new_secret();
    let sealed = if mcp { None } else { crate::web::signing::seal_secret(&secret) };
    let expires = (expires_in_days > 0).then(|| Utc::now() + Duration::days(expires_in_days));
    let key_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO api_key (account_id,plan_id,token_hash,token_hint,label,allow_cidr,expires_at,secret_sealed,created_by,kind)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING key_id"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .bind(&hash)
    .bind(&hint)
    .bind(label.trim())
    .bind(allow_cidr.trim())
    .bind(expires)
    .bind(&sealed)
    .bind(created_by)
    .bind(if mcp { "mcp" } else { "signed" })
    .fetch_one(db)
    .await?;
    let mut row = get_api_key(db, account_id, key_id).await?.ok_or_else(|| anyhow!("key vanished"))?;
    row.token = token;
    if sealed.is_some() {
        row.secret = secret;
    }
    Ok(row)
}

pub async fn get_api_key(db: &Db, account_id: i64, key_id: i64) -> Result<Option<ApiKeyRow>> {
    let row = sqlx::query(&format!(
        r#"SELECT {KEY_COLS} FROM api_key k LEFT JOIN plan p ON p.plan_id=k.plan_id WHERE k.account_id=$1 AND k.key_id=$2"#
    ))
    .bind(account_id)
    .bind(key_id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| key_from(&r)))
}

pub async fn list_api_keys(db: &Db, account_id: i64) -> Result<Vec<ApiKeyRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {KEY_COLS} FROM api_key k LEFT JOIN plan p ON p.plan_id=k.plan_id WHERE k.account_id=$1 ORDER BY k.key_id DESC"#
    ))
    .bind(account_id)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(key_from).collect())
}

pub async fn revoke_api_key(db: &Db, account_id: i64, key_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"UPDATE api_key SET revoked=true WHERE account_id=$1 AND key_id=$2"#)
        .bind(account_id)
        .bind(key_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

pub async fn delete_api_key(db: &Db, account_id: i64, key_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"DELETE FROM api_key WHERE account_id=$1 AND key_id=$2"#)
        .bind(account_id)
        .bind(key_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

pub async fn set_api_key_cidr(db: &Db, account_id: i64, key_id: i64, allow_cidr: &str) -> Result<bool> {
    crate::cidr::parse_list(allow_cidr).map_err(|e| anyhow!("allowed addresses: {e}"))?;
    Ok(sqlx::query(r#"UPDATE api_key SET allow_cidr=$3 WHERE account_id=$1 AND key_id=$2"#)
        .bind(account_id)
        .bind(key_id)
        .bind(allow_cidr.trim())
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthFailure {
    UnknownToken,
    AddressNotAllowed,
}

/// Looks a presented token up by its hash. The hash lookup is an index probe
/// so timing reveals nothing about *which* key was close; every failure mode
/// maps to the same outward 401 by the caller.
/// Whether a key would still authenticate: not revoked, not expired, and its
/// maker (if recorded) still on the team. For a long-lived connection that was
/// authenticated once, at the start.
pub async fn api_key_live(db: &Db, key_id: i64) -> Result<bool> {
    let live: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM api_key k
             WHERE k.key_id=$1 AND NOT k.revoked AND (k.expires_at IS NULL OR k.expires_at > now())
               AND (k.created_by IS NULL OR k.created_by = k.account_id
                    OR EXISTS (SELECT 1 FROM membership m WHERE m.workspace_id=k.account_id AND m.member_id=k.created_by)))"#,
    )
    .bind(key_id)
    .fetch_one(db)
    .await?;
    Ok(live)
}

pub async fn authenticate_api_key(db: &Db, token: &str, from: Option<IpAddr>) -> Result<Result<ApiKeyRow, AuthFailure>> {
    let hash = sha256_hex(token.trim());
    let row = sqlx::query(&format!(
        r#"SELECT {KEY_COLS} FROM api_key k LEFT JOIN plan p ON p.plan_id=k.plan_id
           WHERE k.token_hash=$1 AND NOT k.revoked AND (k.expires_at IS NULL OR k.expires_at > now())
             -- A teammate's key lasts only as long as they are on the team.
             AND (k.created_by IS NULL OR k.created_by = k.account_id
                  OR EXISTS (SELECT 1 FROM membership m WHERE m.workspace_id=k.account_id AND m.member_id=k.created_by))"#
    ))
    .bind(&hash)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else { return Ok(Err(AuthFailure::UnknownToken)) };
    let key = key_from(&row);
    if !key.allow_cidr.trim().is_empty() {
        let list = crate::cidr::parse_list(&key.allow_cidr).unwrap_or_default();
        match from {
            Some(ip) if crate::cidr::allows(&list, ip) => {}
            _ => return Ok(Err(AuthFailure::AddressNotAllowed)),
        }
    }
    sqlx::query(r#"UPDATE api_key SET uses=uses+1, last_used_at=now(), last_used_ip=$2 WHERE key_id=$1"#)
        .bind(key.key_id)
        .bind(from.map(|ip| ip.to_string()).unwrap_or_default())
        .execute(db)
        .await?;
    Ok(Ok(key))
}

pub async fn record_api_audit(db: &Db, account_id: Option<i64>, key_id: Option<i64>, ip: &str, outcome: &str, path: &str) -> Result<()> {
    sqlx::query(r#"INSERT INTO api_audit (account_id,key_id,ip,outcome,path) VALUES ($1,$2,$3,$4,$5)"#)
        .bind(account_id)
        .bind(key_id)
        .bind(ip)
        .bind(outcome)
        .bind(path.chars().take(200).collect::<String>())
        .execute(db)
        .await?;
    if let Some(acc) = account_id {
        sqlx::query(
            r#"DELETE FROM api_audit WHERE account_id=$1 AND audit_id NOT IN
               (SELECT audit_id FROM api_audit WHERE account_id=$1 ORDER BY audit_id DESC LIMIT $2)"#,
        )
        .bind(acc)
        .bind(AUDIT_KEEP_ROWS)
        .execute(db)
        .await?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiAuditRow {
    pub audit_id: i64,
    pub at: String,
    pub key_id: Option<i64>,
    pub ip: String,
    pub outcome: String,
    pub path: String,
}

pub async fn list_api_audit(db: &Db, account_id: i64, limit: i64) -> Result<Vec<ApiAuditRow>> {
    let rows = sqlx::query(
        r#"SELECT audit_id,at,key_id,ip,outcome,path FROM api_audit WHERE account_id=$1 ORDER BY audit_id DESC LIMIT $2"#,
    )
    .bind(account_id)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| ApiAuditRow {
            audit_id: r.get(0),
            at: ts(r.get(1)),
            key_id: r.get(2),
            ip: r.get(3),
            outcome: r.get(4),
            path: r.get(5),
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Usage metering and the prepaid credit wallet
// ---------------------------------------------------------------------------

/// A snapshot of an account's prepaid credits and this period's consumption.
/// Amounts are US dollars; `tokens_used` is the raw meter and `cogs_usd` is our
/// Cursor cost (so margin = used − cogs). `credits_usd` / `remaining_usd` is
/// what a run can still spend — purchased in advance, never allowed negative.
#[derive(Debug, Clone, Serialize)]
pub struct Usage {
    pub budget_usd: f64,
    pub topups_usd: f64,
    pub available_usd: f64,
    pub used_usd: f64,
    pub remaining_usd: f64,
    pub credits_usd: f64,
    pub tokens_used: i64,
    pub cogs_usd: f64,
    pub period_start: String,
}

/// What [`charge_account_usage`] did to the wallet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charge {
    /// Debited in full; the wallet still has credit (or nothing was owed).
    Applied,
    /// The wallet hit zero on this debit. The run must stop so the next call
    /// cannot spend past what was purchased.
    Exhausted,
}

impl Charge {
    pub fn exhausted(self) -> bool {
        matches!(self, Charge::Exhausted)
    }
}

/// Billable tokens → micro-USD at the installation's sell rate.
pub fn tokens_to_usd_micros(tokens: i64) -> i64 {
    tokens_to_usd_micros_at(tokens, crate::config::sell_usd_per_mtoken())
}

/// Billable tokens → micro-USD at `usd_per_mtoken`. The unit the wallet spends.
pub fn tokens_to_usd_micros_at(tokens: i64, usd_per_mtoken: f64) -> i64 {
    if tokens <= 0 {
        return 0;
    }
    (tokens as f64 * usd_per_mtoken).round() as i64
}

/// An operator's per-account rate, or the installation's when none is set.
pub fn effective_sell_rate(own: Option<f64>) -> f64 {
    own.filter(|r| r.is_finite() && *r > 0.0).unwrap_or_else(crate::config::sell_usd_per_mtoken)
}

/// What `account_id` (a workspace) is charged per million billable tokens.
pub async fn sell_rate(db: &Db, account_id: i64) -> Result<f64> {
    let own: Option<Option<f64>> = sqlx::query_scalar(r#"SELECT sell_usd_per_mtoken FROM account WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await?;
    Ok(effective_sell_rate(own.flatten()))
}

/// Set (or, with `None`, clear) an account's own rate. Applies to tokens
/// billed from now on; what was already charged stays charged.
pub async fn set_sell_rate(db: &Db, account_id: i64, usd_per_mtoken: Option<f64>) -> Result<bool> {
    let n = sqlx::query(r#"UPDATE account SET sell_usd_per_mtoken=$2 WHERE account_id=$1"#)
        .bind(account_id)
        .bind(usd_per_mtoken)
        .execute(db)
        .await?
        .rows_affected();
    Ok(n > 0)
}

/// Tokens reported by one agent call (Cursor's `usage` object).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

impl TokenUsage {
    /// The metered unit for the cap: input + output. Cache tokens are recorded
    /// on the run for transparency but not billed (they are Cursor's own
    /// read-cache discount, not new work).
    pub fn billable(&self) -> i64 {
        self.input + self.output
    }
    pub fn is_zero(&self) -> bool {
        self.input == 0 && self.output == 0 && self.cache_read == 0 && self.cache_write == 0
    }
    pub fn add(&mut self, o: TokenUsage) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
    }
    /// What of `self` has not already been booked. Used when a `result`
    /// event repeats a cumulative total we already counted turn by turn.
    pub fn saturating_sub(self, o: TokenUsage) -> TokenUsage {
        TokenUsage {
            input: (self.input - o.input).max(0),
            output: (self.output - o.output).max(0),
            cache_read: (self.cache_read - o.cache_read).max(0),
            cache_write: (self.cache_write - o.cache_write).max(0),
        }
    }
}

/// Ensures the account has a usage row and that its period is current — rolling
/// it over (zeroing usage and top-ups) when a month has elapsed — then returns
/// the current [`Usage`].
pub async fn ensure_usage(db: &Db, account_id: i64) -> Result<Usage> {
    sqlx::query(r#"INSERT INTO account_usage (account_id) VALUES ($1) ON CONFLICT (account_id) DO NOTHING"#)
        .bind(account_id)
        .execute(db)
        .await?;
    // Roll the period monthly: zero consumption and the old top-up column.
    // Prepaid credits are not a period allowance and must not vanish.
    sqlx::query(
        r#"UPDATE account_usage
           SET tokens_used=0, cost_usd_micros=0, billed_usd_micros=0,
               topup_usd_micros=0, period_start=now(), updated_at=now()
           WHERE account_id=$1 AND period_start <= now() - interval '1 month'"#,
    )
    .bind(account_id)
    .execute(db)
    .await?;
    let row = sqlx::query(
        r#"SELECT budget_usd_micros,topup_usd_micros,tokens_used,cost_usd_micros,
                  period_start,credit_usd_micros,billed_usd_micros
           FROM account_usage WHERE account_id=$1"#,
    )
    .bind(account_id)
    .fetch_one(db)
    .await?;
    let _budget_usd_micros: i64 = row.get(0);
    let _topup_usd_micros: i64 = row.get(1);
    let tokens_used: i64 = row.get(2);
    let cogs_usd = row.get::<i64, _>(3) as f64 / 1e6;
    let period_start: DateTime<Utc> = row.get(4);
    let credit_usd_micros: i64 = row.get(5);
    let billed_usd_micros: i64 = row.get(6);
    let used_usd = billed_usd_micros as f64 / 1e6;
    let credits_usd = credit_usd_micros as f64 / 1e6;
    Ok(Usage {
        budget_usd: 0.0,
        topups_usd: 0.0,
        available_usd: credits_usd,
        used_usd,
        remaining_usd: credits_usd,
        credits_usd,
        tokens_used,
        cogs_usd,
        period_start: period_start.to_rfc3339(),
    })
}

/// True when the prepaid wallet is empty — the check the run dispatcher makes
/// before starting any run (manual, scheduled, or API-key).
pub async fn account_over_budget(db: &Db, account_id: i64) -> Result<bool> {
    Ok(account_credit_micros(db, account_id).await? <= 0)
}

/// Exact wallet value for run gates and the live in-flight estimate. Keep
/// enforcement in integer micro-dollars; floats are display-only.
pub async fn account_credit_micros(db: &Db, account_id: i64) -> Result<i64> {
    ensure_usage(db, account_id).await?;
    Ok(sqlx::query_scalar(
        r#"SELECT credit_usd_micros FROM account_usage WHERE account_id=$1"#,
    )
    .bind(account_id)
    .fetch_one(db)
    .await?)
}

/// Records one agent call's tokens and Cursor cost against a run and the
/// account's prepaid wallet. Called live during a run, so the meter ticks up as
/// work happens and a run can be stopped the moment the wallet empties.
pub async fn add_execution_tokens(db: &Db, execution_id: i64, account_id: i64, u: TokenUsage, cost_micros: i64) -> Result<Charge> {
    if u.is_zero() && cost_micros == 0 {
        return Ok(Charge::Applied);
    }
    sqlx::query(
        r#"UPDATE execution SET
            input_tokens=input_tokens+$2, output_tokens=output_tokens+$3,
            cache_read_tokens=cache_read_tokens+$4, cache_write_tokens=cache_write_tokens+$5,
            cost_usd_micros=cost_usd_micros+$6
           WHERE execution_id=$1"#,
    )
    .bind(execution_id)
    .bind(u.input)
    .bind(u.output)
    .bind(u.cache_read)
    .bind(u.cache_write)
    .bind(cost_micros)
    .execute(db)
    .await?;
    charge_account_usage(db, account_id, u, cost_micros).await
}

/// The number the live page shows. Absolute — a climbing estimate is replaced
/// by the billed figure so the two never stack. Does not touch the account:
/// estimates are not a charge.
/// Add what one agent call cost *us*, in µUSD, to this run's running total.
///
/// Accumulated rather than set, because it arrives a call at a time and a run
/// may use a different model — even a different provider — per stage. This is
/// the number the admin's margin column subtracts from what the customer was
/// charged, so it has to be the real one and not a rate-card guess.
pub async fn add_execution_cost(db: &Db, execution_id: i64, cost_micros: i64) -> Result<()> {
    if cost_micros <= 0 {
        return Ok(());
    }
    sqlx::query(r#"UPDATE execution SET cost_usd_micros = cost_usd_micros + $2 WHERE execution_id=$1"#)
        .bind(execution_id)
        .bind(cost_micros)
        .execute(db)
        .await?;
    Ok(())
}

/// The run's running token total.
///
/// `GREATEST`, not `=`. The caller passes a running total, and those are
/// written from more than one task at once — a live per-turn booking and the
/// end-of-call one. Out of order, a plain assignment lets a stale, smaller
/// total overwrite a newer one, and the row's tokens are what the customer is
/// charged from. A running total never shrinks, so taking the larger is both
/// correct and immune to the ordering.
pub async fn set_execution_token_totals(db: &Db, execution_id: i64, u: TokenUsage) -> Result<()> {
    sqlx::query(
        r#"UPDATE execution SET
            input_tokens=GREATEST(input_tokens,$2), output_tokens=GREATEST(output_tokens,$3),
            cache_read_tokens=GREATEST(cache_read_tokens,$4), cache_write_tokens=GREATEST(cache_write_tokens,$5)
           WHERE execution_id=$1"#,
    )
    .bind(execution_id)
    .bind(u.input)
    .bind(u.output)
    .bind(u.cache_read)
    .bind(u.cache_write)
    .execute(db)
    .await?;
    Ok(())
}

/// Bills the account. Separate from the run row so a live estimate can move
/// the meter without charging for tokens Cursor has not reported yet.
///
/// The debit is atomic: `credit_usd_micros` is reduced only by what the wallet
/// actually holds, and never goes below zero. Two concurrent runs cannot
/// overspend — the second debit either takes the remainder or sees an empty
/// wallet and reports [`Charge::Exhausted`].
pub async fn add_account_usage(db: &Db, account_id: i64, u: TokenUsage, cost_micros: i64) -> Result<Charge> {
    charge_account_usage(db, account_id, u, cost_micros).await
}

/// Debit the prepaid wallet for one slice of billed tokens.
pub async fn charge_account_usage(db: &Db, account_id: i64, u: TokenUsage, cost_micros: i64) -> Result<Charge> {
    if u.is_zero() && cost_micros == 0 {
        return Ok(Charge::Applied);
    }
    ensure_usage(db, account_id).await?;
    let debit = tokens_to_usd_micros_at(u.billable(), sell_rate(db, account_id).await?);
    // One statement both caps the customer charge at the wallet and records
    // every provider token. Postgres evaluates each right-hand expression
    // from the row as locked, so a concurrent credit purchase is neither lost
    // nor charged beyond this slice's debit.
    let row = sqlx::query(
        r#"UPDATE account_usage
           SET tokens_used=tokens_used+$2, cost_usd_micros=cost_usd_micros+$3,
               billed_usd_micros=billed_usd_micros+least(credit_usd_micros,$4),
               credit_usd_micros=greatest(credit_usd_micros-$4,0),
               updated_at=now()
           WHERE account_id=$1
           RETURNING credit_usd_micros"#,
    )
    .bind(account_id)
    .bind(u.billable())
    .bind(cost_micros)
    .bind(debit)
    .fetch_one(db)
    .await?;
    let remaining: i64 = row.get(0);
    Ok(if remaining <= 0 { Charge::Exhausted } else { Charge::Applied })
}

/// The card on file, as much of it as is safe to keep. `None` when the account
/// has never completed the Stripe setup flow.
#[derive(Debug, Clone, Serialize)]
pub struct PaymentMethod {
    /// Stripe customer id (`cus_…`), or a mock handle in local development.
    pub payment_ref: String,
    pub brand: String,
    pub last4: String,
    pub added_at: Option<DateTime<Utc>>,
    /// Stripe payment-method id (`pm_…`). Never sent to the browser.
    #[serde(skip)]
    pub card_pm: String,
}

pub async fn payment_method(db: &Db, account_id: i64) -> Result<Option<PaymentMethod>> {
    let row = sqlx::query(
        r#"SELECT payment_ref,card_brand,card_last4,card_added_at,card_pm FROM account_usage WHERE account_id=$1"#,
    )
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|r| {
        let last4: String = r.get(2);
        // A customer with no card attached is not a payment method: Stripe
        // creates the customer first and the card only lands on return.
        if last4.trim().is_empty() {
            return None;
        }
        Some(PaymentMethod {
            payment_ref: r.get(0),
            brand: r.get(1),
            last4,
            added_at: r.get(3),
            card_pm: r.get(4),
        })
    }))
}

/// The Stripe customer handle, with or without a card attached. Separate from
/// [`payment_method`], which reports only a usable card.
pub async fn payment_ref(db: &Db, account_id: i64) -> Result<String> {
    let row = sqlx::query(r#"SELECT payment_ref FROM account_usage WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| r.get::<String, _>(0)).unwrap_or_default())
}

/// Whether a run may start. Deliberately its own query rather than a field on
/// [`Usage`]: the gate runs on every start and wants one cheap answer.
pub async fn has_payment_method(db: &Db, account_id: i64) -> Result<bool> {
    let row = sqlx::query(r#"SELECT card_last4 FROM account_usage WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| !r.get::<String, _>(0).trim().is_empty()).unwrap_or(false))
}

/// Production's stronger card gate. Display metadata alone is insufficient:
/// an old local mock row must not become a billable card after deployment.
pub async fn has_real_payment_method(db: &Db, account_id: i64) -> Result<bool> {
    let row = sqlx::query(
        r#"SELECT payment_ref,card_pm,card_last4 FROM account_usage WHERE account_id=$1"#,
    )
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    Ok(row.is_some_and(|r| {
        let customer: String = r.get(0);
        let method: String = r.get(1);
        let last4: String = r.get(2);
        customer.starts_with("cus_") && method.starts_with("pm_") && !last4.trim().is_empty()
    }))
}

/// Records the Stripe customer before the card exists, so the handle survives
/// an abandoned checkout and the next attempt reuses it.
pub async fn set_payment_ref(db: &Db, account_id: i64, payment_ref: &str) -> Result<()> {
    ensure_usage(db, account_id).await?;
    sqlx::query(r#"UPDATE account_usage SET payment_ref=$2, updated_at=now() WHERE account_id=$1"#)
        .bind(account_id)
        .bind(payment_ref)
        .execute(db)
        .await?;
    Ok(())
}

/// Records the card Stripe attached. Only the brand, last four, and payment
/// method id ever arrive here — the number itself never touches this process.
pub async fn set_payment_method(
    db: &Db,
    account_id: i64,
    payment_ref: &str,
    brand: &str,
    last4: &str,
    card_pm: &str,
) -> Result<()> {
    ensure_usage(db, account_id).await?;
    sqlx::query(
        r#"UPDATE account_usage
           SET payment_ref=$2, card_brand=$3, card_last4=$4, card_pm=$5, card_added_at=now(), updated_at=now()
           WHERE account_id=$1"#,
    )
    .bind(account_id)
    .bind(payment_ref)
    .bind(brand.chars().take(24).collect::<String>())
    .bind(last4.chars().rev().take(4).collect::<String>().chars().rev().collect::<String>())
    .bind(card_pm.chars().take(120).collect::<String>())
    .execute(db)
    .await?;
    Ok(())
}

/// Local-development grant: seed the wallet once so a box without Stripe can
/// still run. Never called in production.
pub async fn grant_dev_credits_if_empty(db: &Db, account_id: i64, usd_micros: i64) -> Result<Usage> {
    if crate::config::is_production()
        || !crate::config::is_dev()
        || crate::genesis::embedded_variant() != "local"
    {
        bail!("development credit grants are disabled in production");
    }
    ensure_usage(db, account_id).await?;
    sqlx::query(
        r#"UPDATE account_usage SET credit_usd_micros=credit_usd_micros+$2, updated_at=now()
           WHERE account_id=$1 AND credit_usd_micros=0"#,
    )
    .bind(account_id)
    .bind(usd_micros.max(0))
    .execute(db)
    .await?;
    ensure_usage(db, account_id).await
}

/// Records a successful Stripe payment and credits its wallet in one
/// transaction. A retry sees the unique payment_ref and cannot credit twice;
/// a crash cannot leave a recorded purchase whose credits were never added.
pub async fn apply_credit_purchase(db: &Db, account_id: i64, usd_micros: i64, payment_ref: &str) -> Result<bool> {
    apply_credit(db, account_id, usd_micros, payment_ref, "purchase", "", "").await
}

/// Whether this workspace was ever given free credit by an operator.
pub async fn has_granted_credit(db: &Db, account_id: i64) -> Result<bool> {
    Ok(sqlx::query_scalar(r#"SELECT EXISTS (SELECT 1 FROM credit_purchase WHERE account_id=$1 AND kind='grant')"#)
        .bind(account_id)
        .fetch_one(db)
        .await?)
}

/// A workspace with no card may still spend credit an operator gave it: there
/// is nothing to charge, so there is nothing a card is for yet. True while any
/// of that credit is left; once it is spent, the card is asked for as usual.
pub async fn spends_free_credit(db: &Db, account_id: i64) -> Result<bool> {
    Ok(has_granted_credit(db, account_id).await? && account_credit_micros(db, account_id).await? > 0)
}

/// Credit bought by auto-reload: a real card charge (revenue, like a
/// purchase), recorded as `auto` so the history and the daily cap can tell
/// it from one a person made.
pub async fn apply_credit_auto_reload(db: &Db, account_id: i64, usd_micros: i64, payment_ref: &str) -> Result<bool> {
    apply_credit(db, account_id, usd_micros, payment_ref, "auto", "", "").await
}

/// Free credit an operator adds by hand. The same wallet path as a purchase
/// (debt is repaid first), recorded as a grant so it is never read as revenue.
pub async fn apply_credit_grant(db: &Db, account_id: i64, usd_micros: i64, note: &str, operator: &str) -> Result<bool> {
    let mut id = [0u8; 12];
    {
        use rand::RngCore;
        rand::thread_rng().fill_bytes(&mut id);
    }
    let payment_ref = format!("grant_{}", id.iter().map(|b| format!("{b:02x}")).collect::<String>());
    apply_credit(db, account_id, usd_micros, &payment_ref, "grant", note, operator).await
}

/// Add credit once per `payment_ref`: `false` means that reference was
/// already applied (a retried request or a repeated webhook), and nothing
/// changed — the caller must not announce it again.
async fn apply_credit(db: &Db, account_id: i64, usd_micros: i64, payment_ref: &str, kind: &str, note: &str, by: &str) -> Result<bool> {
    if usd_micros <= 0 {
        bail!("credit purchase must be positive");
    }
    ensure_usage(db, account_id).await?;
    let mut tx = db.begin().await?;
    let inserted = sqlx::query(
        r#"INSERT INTO credit_purchase (account_id, usd_micros, payment_ref, status, kind, note, granted_by)
           VALUES ($1,$2,$3,'succeeded',$4,$5,$6)
           ON CONFLICT (payment_ref) DO NOTHING"#,
    )
    .bind(account_id)
    .bind(usd_micros)
    .bind(payment_ref)
    .bind(kind)
    .bind(note)
    .bind(by)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if inserted {
        sqlx::query(
            r#"UPDATE account_usage
               SET credit_usd_micros=credit_usd_micros+greatest($2-credit_debt_usd_micros,0),
                   credit_debt_usd_micros=greatest(credit_debt_usd_micros-$2,0),
                   updated_at=now()
               WHERE account_id=$1"#,
        )
        .bind(account_id)
        .bind(usd_micros)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(inserted)
}

/// A workspace's auto-reload settings and how the last one went.
#[derive(Debug, Clone, Default, Serialize)]
pub struct AutoReload {
    pub enabled: bool,
    pub below_usd: f64,
    pub amount_usd: f64,
    pub agreed_at: Option<DateTime<Utc>>,
    pub terms: String,
    pub last_at: Option<DateTime<Utc>>,
    pub last_error: String,
}

pub async fn get_auto_reload(db: &Db, account_id: i64) -> Result<AutoReload> {
    ensure_usage(db, account_id).await?;
    let r = sqlx::query(
        r#"SELECT auto_reload, auto_reload_below_micros, auto_reload_amount_micros, auto_reload_agreed_at,
                  auto_reload_terms, auto_reload_last_at, auto_reload_last_error
           FROM account_usage WHERE account_id=$1"#,
    )
    .bind(account_id)
    .fetch_one(db)
    .await?;
    Ok(AutoReload {
        enabled: r.get(0),
        below_usd: r.get::<i64, _>(1) as f64 / 1e6,
        amount_usd: r.get::<i64, _>(2) as f64 / 1e6,
        agreed_at: r.get(3),
        terms: r.get(4),
        last_at: r.get(5),
        last_error: r.get(6),
    })
}

/// Turn auto-reload on with these numbers, recording who agreed to which
/// terms and when, or off (the numbers are kept to show next time).
pub async fn set_auto_reload(
    db: &Db,
    account_id: i64,
    enabled: bool,
    below_micros: i64,
    amount_micros: i64,
    agreed: Option<(i64, &str)>,
) -> Result<()> {
    ensure_usage(db, account_id).await?;
    sqlx::query(
        r#"UPDATE account_usage SET auto_reload=$2, auto_reload_below_micros=$3, auto_reload_amount_micros=$4,
                  auto_reload_agreed_at = CASE WHEN $5::bigint IS NOT NULL THEN now() ELSE auto_reload_agreed_at END,
                  auto_reload_agreed_by = coalesce($5, auto_reload_agreed_by),
                  auto_reload_terms = coalesce($6, auto_reload_terms),
                  auto_reload_last_error = CASE WHEN $2 THEN '' ELSE auto_reload_last_error END,
                  updated_at=now()
           WHERE account_id=$1"#,
    )
    .bind(account_id)
    .bind(enabled)
    .bind(below_micros)
    .bind(amount_micros)
    .bind(agreed.map(|(by, _)| by))
    .bind(agreed.map(|(_, t)| t))
    .execute(db)
    .await?;
    Ok(())
}

/// Switch it off and say why — a declined card, a removed card.
pub async fn disable_auto_reload(db: &Db, account_id: i64, why: &str) -> Result<()> {
    sqlx::query(
        r#"UPDATE account_usage SET auto_reload=false, auto_reload_started_at=NULL, auto_reload_last_error=$2, updated_at=now()
           WHERE account_id=$1"#,
    )
    .bind(account_id)
    .bind(why.chars().take(300).collect::<String>())
    .execute(db)
    .await?;
    Ok(())
}

/// Workspaces owed a reload now, claimed so no two passes charge one twice:
/// on, below the threshold, a card on file, not mid-charge (a claim older
/// than `lease_secs` is a crash and is taken again), and not reloaded in the
/// last `gap_secs`. Returns (account_id, amount_micros, below_micros).
pub async fn claim_auto_reloads(db: &Db, lease_secs: i64, gap_secs: i64, limit: i64) -> Result<Vec<(i64, i64, i64)>> {
    Ok(sqlx::query_as(
        r#"UPDATE account_usage SET auto_reload_started_at=now()
           WHERE account_id IN (
               SELECT account_id FROM account_usage
               WHERE auto_reload AND auto_reload_amount_micros > 0
                 AND credit_usd_micros < auto_reload_below_micros
                 AND card_last4 <> ''
                 AND (auto_reload_started_at IS NULL OR auto_reload_started_at < now() - make_interval(secs => $1::double precision))
                 AND (auto_reload_last_at IS NULL OR auto_reload_last_at < now() - make_interval(secs => $2::double precision))
               ORDER BY account_id LIMIT $3
               FOR UPDATE SKIP LOCKED
           )
           RETURNING account_id, auto_reload_amount_micros, auto_reload_below_micros"#,
    )
    .bind(lease_secs as f64)
    .bind(gap_secs as f64)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// A claimed reload is done: release the claim and record the outcome
/// ("" = it worked). `charged` stamps the time the gap is measured from.
pub async fn finish_auto_reload(db: &Db, account_id: i64, err: &str, charged: bool) -> Result<()> {
    sqlx::query(
        r#"UPDATE account_usage SET auto_reload_started_at=NULL, auto_reload_last_error=$2,
                  auto_reload_last_at = CASE WHEN $3 THEN now() ELSE auto_reload_last_at END
           WHERE account_id=$1"#,
    )
    .bind(account_id)
    .bind(err.chars().take(300).collect::<String>())
    .bind(charged)
    .execute(db)
    .await?;
    Ok(())
}

/// Auto-reloads ever charged to this workspace: numbers the next one, so its
/// Stripe idempotency key is the same on a retry and new for the next reload.
pub async fn auto_reload_count(db: &Db, account_id: i64) -> Result<i64> {
    Ok(sqlx::query_scalar(r#"SELECT count(*) FROM credit_purchase WHERE account_id=$1 AND kind='auto'"#)
        .bind(account_id)
        .fetch_one(db)
        .await?)
}

/// How many auto-reloads charged this workspace in the last day — the cap.
pub async fn auto_reloads_today(db: &Db, account_id: i64) -> Result<i64> {
    Ok(sqlx::query_scalar(
        r#"SELECT count(*) FROM credit_purchase WHERE account_id=$1 AND kind='auto' AND created_at > now() - interval '24 hours'"#,
    )
    .bind(account_id)
    .fetch_one(db)
    .await?)
}

/// Applies Stripe's cumulative refunded/disputed amount exactly once. Credits
/// still in the wallet are removed first; an already-spent remainder becomes
/// debt that future purchases repay before adding spendable credit.
pub async fn apply_credit_reversal(
    db: &Db,
    account_id: i64,
    event_id: &str,
    event_type: &str,
    payment_ref: &str,
    reversed_usd_micros: i64,
) -> Result<bool> {
    let mut tx = db.begin().await?;
    let Some(purchase) = sqlx::query(
        r#"SELECT usd_micros,reversed_usd_micros FROM credit_purchase
           WHERE account_id=$1 AND payment_ref=$2 FOR UPDATE"#,
    )
    .bind(account_id)
    .bind(payment_ref)
    .fetch_optional(&mut *tx)
    .await?
    else {
        bail!("credit purchase not found for Stripe reversal");
    };
    let purchased: i64 = purchase.get(0);
    let already_reversed: i64 = purchase.get(1);
    let target = reversed_usd_micros.clamp(0, purchased);
    let inserted = sqlx::query(
        r#"INSERT INTO billing_event (event_id,account_id,event_type)
           VALUES ($1,$2,$3) ON CONFLICT (event_id) DO NOTHING"#,
    )
    .bind(event_id)
    .bind(account_id)
    .bind(event_type)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if !inserted {
        tx.commit().await?;
        return Ok(false);
    }
    let delta = (target - already_reversed).max(0);
    if delta > 0 {
        sqlx::query(
            r#"UPDATE account_usage
               SET credit_debt_usd_micros=credit_debt_usd_micros+greatest($2-credit_usd_micros,0),
                   credit_usd_micros=greatest(credit_usd_micros-$2,0),
                   updated_at=now()
               WHERE account_id=$1"#,
        )
        .bind(account_id)
        .bind(delta)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            r#"UPDATE credit_purchase
               SET reversed_usd_micros=$3,
                   status=CASE WHEN $3 >= usd_micros THEN 'reversed' ELSE 'partially_reversed' END
               WHERE account_id=$1 AND payment_ref=$2"#,
        )
        .bind(account_id)
        .bind(payment_ref)
        .bind(target)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// Sets the monthly budget in micro-USD (a plan-tier change). CLI/admin path.
#[allow(dead_code)]
pub async fn set_budget(db: &Db, account_id: i64, usd_micros: i64) -> Result<()> {
    ensure_usage(db, account_id).await?;
    sqlx::query(r#"UPDATE account_usage SET budget_usd_micros=$2, updated_at=now() WHERE account_id=$1"#)
        .bind(account_id)
        .bind(usd_micros.max(0))
        .execute(db)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Per-account browser identity (Browserbase Context + connected logins)
// ---------------------------------------------------------------------------

pub async fn ensure_account_browser(db: &Db, account_id: i64) -> Result<()> {
    sqlx::query(r#"INSERT INTO account_browser (account_id) VALUES ($1) ON CONFLICT (account_id) DO NOTHING"#)
        .bind(account_id)
        .execute(db)
        .await?;
    Ok(())
}

/// May this workspace connect an authenticated session?
///
/// Read from the row every time rather than cached: turning it off for a
/// workspace has to take effect on the next run, not on the next restart.
pub async fn connected_logins_enabled(db: &Db, account_id: i64) -> bool {
    sqlx::query_scalar::<_, bool>(r#"SELECT connected_logins FROM account WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

/// Turn the feature on or off for one workspace. Operator-only.
pub async fn set_connected_logins(db: &Db, account_id: i64, on: bool) -> Result<()> {
    sqlx::query(r#"UPDATE account SET connected_logins=$2 WHERE account_id=$1"#)
        .bind(account_id)
        .bind(on)
        .execute(db)
        .await?;
    Ok(())
}

/// Optional modules an operator can switch on per workspace: (id, name).
/// `crm` is the built-in CRM (`web::contacts`). A module not listed here is
/// dropped on save, so a typo can never switch on something that is not there.
/// `creeper` is for licensed investigators and government only, by policy: a
/// report on a person may then use people-search sites and public records
/// about relatives, money and politics ([`MODULE_CREEPER`], `pipeline::person_rules`).
/// `jev` is the Jev layer, an experiment in spending less: the workspace's
/// runs ask Jev which lookups, search results and pages are worth the model's
/// time (`crate::jev`, `pipeline::jev_site`). Nothing in the app shows it.
pub const MODULES: &[(&str, &str)] = &[("crm", "CRM"), (MODULE_CREEPER, "Creeper mode"), (MODULE_JEV, "Jev layer"), (MODULE_EMAIL_FINDER, "Email finder")];
/// The email finder (`crate::emailfinder`): a person's likeliest address at a
/// company, worked out from its site and checked with NeverBounce.
pub const MODULE_EMAIL_FINDER: &str = "email_finder";
pub const MODULE_CREEPER: &str = "creeper";
pub const MODULE_JEV: &str = "jev";

/// The modules switched on for a workspace. Read from the row every time, like
/// [`connected_logins_enabled`]: turning one off takes effect on the next request.
pub async fn account_modules(db: &Db, account_id: i64) -> Vec<String> {
    let raw: String = sqlx::query_scalar(r#"SELECT modules FROM account WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    parse_modules(&raw)
}

fn parse_modules(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in raw.split(',').map(|m| m.trim().to_ascii_lowercase()) {
        if MODULES.iter().any(|(id, _)| *id == m) && !out.contains(&m) {
            out.push(m);
        }
    }
    out
}

pub async fn has_module(db: &Db, account_id: i64, module: &str) -> bool {
    account_modules(db, account_id).await.iter().any(|m| m == module)
}

/// Set a workspace's modules. Operator-only. Unknown ids are dropped.
pub async fn set_account_modules(db: &Db, account_id: i64, modules: &[String]) -> Result<Vec<String>> {
    let clean = parse_modules(&modules.join(","));
    let n = sqlx::query(r#"UPDATE account SET modules=$2 WHERE account_id=$1"#)
        .bind(account_id)
        .bind(clean.join(","))
        .execute(db)
        .await?
        .rows_affected();
    if n == 0 {
        bail!("no such account");
    }
    Ok(clean)
}

/// The account's Browserbase Context id, if one has been created and the
/// workspace is allowed to use it.
///
/// The permission check lives here rather than at each call site: this is the
/// only way a stored context reaches a run, so a workspace that has the feature
/// switched off stops scraping logged-in immediately — even though its context
/// still exists and would otherwise still work.
pub async fn account_context(db: &Db, account_id: i64) -> Result<Option<String>> {
    if !connected_logins_enabled(db, account_id).await {
        return Ok(None);
    }
    let ctx: Option<String> = sqlx::query_scalar(r#"SELECT context_id FROM account_browser WHERE account_id = $1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await?;
    Ok(ctx.filter(|c| !c.trim().is_empty()))
}

pub async fn set_account_context(db: &Db, account_id: i64, context_id: &str) -> Result<()> {
    ensure_account_browser(db, account_id).await?;
    sqlx::query(r#"UPDATE account_browser SET context_id=$2, updated_at=now() WHERE account_id=$1"#)
        .bind(account_id)
        .bind(context_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Records that the account connected a login for `site` (dedupes by site).
pub async fn record_browser_connection(db: &Db, account_id: i64, site: &str, url: &str) -> Result<()> {
    ensure_account_browser(db, account_id).await?;
    let current: String = sqlx::query_scalar(r#"SELECT connections_json FROM account_browser WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_one(db)
        .await
        .unwrap_or_else(|_| "[]".into());
    let mut list: Vec<Value> = serde_json::from_str(&current).unwrap_or_default();
    list.retain(|c| c.get("site").and_then(Value::as_str) != Some(site));
    list.push(serde_json::json!({ "site": site, "url": url, "connected_at": Utc::now().to_rfc3339() }));
    sqlx::query(r#"UPDATE account_browser SET connections_json=$2, updated_at=now() WHERE account_id=$1"#)
        .bind(account_id)
        .bind(serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()))
        .execute(db)
        .await?;
    Ok(())
}

pub async fn list_browser_connections(db: &Db, account_id: i64) -> Result<Vec<Value>> {
    let current: Option<String> = sqlx::query_scalar(r#"SELECT connections_json FROM account_browser WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await?;
    Ok(current.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Control plane: hosts, pool dispatch, admin operators
//
// These tables are operator-scoped, not tenant-scoped — no account_id (the
// documented exception to the tenancy rule). Placement columns live on execution
// so assignment and status stay one row.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Host {
    pub host_id: i64,
    /// Also the Incus remote this control plane's certificate is registered
    /// under, so it is a slug: lowercase, digits and hyphens.
    pub name: String,
    pub enabled: bool,
    /// Worker children on the process-backed local host only (./dev.sh). An
    /// Incus host's capacity is its worker VMs' slots.
    pub pool_size: i32,
    pub notes: String,
    pub last_error: Option<String>,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// Incus API, e.g. `https://10.0.0.1:8443`. Empty on the local host.
    pub endpoint: String,
    /// Active | Draining | Offline.
    pub status: String,
    pub base_image: String,
    pub priority: i32,
    pub max_vms: i32,
    pub vm_cpu: i32,
    pub vm_memory: String,
    pub vm_disk: String,
    pub vm_slots: i32,
    pub ingress_domain: String,
    /// https | http | cloudflare.
    pub edge_scheme: String,
    pub edge_port: i32,
    /// x86_64 | aarch64, from the last health check. Decides which build a VM
    /// here is given.
    pub arch: String,
    pub incus_version: String,
    pub cpu_total: i32,
    pub memory_total_mb: i64,
}

impl Host {
    /// The Incus remote. Its own method so the day the name and the remote
    /// diverge there is one place to change.
    pub fn remote(&self) -> &str {
        &self.name
    }

    /// Whether browsers reach this host through a Cloudflare Tunnel.
    pub fn is_cloudflare(&self) -> bool {
        self.edge_scheme == "cloudflare"
    }
}

const HOST_COLS: &str = r#"host_id,name,enabled,pool_size,notes,last_error,last_seen_at,created_at,
endpoint,status,base_image,priority,max_vms,vm_cpu,vm_memory,vm_disk,vm_slots,
ingress_domain,edge_scheme,edge_port,arch,incus_version,cpu_total,memory_total_mb"#;

pub async fn create_host(db: &Db, h: &Host) -> Result<i64> {
    Ok(sqlx::query_scalar(
        r#"INSERT INTO host (name,enabled,pool_size,notes,endpoint,status,base_image,priority,max_vms,
             vm_cpu,vm_memory,vm_disk,vm_slots,ingress_domain,edge_scheme,edge_port)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16) RETURNING host_id"#,
    )
    .bind(&h.name)
    .bind(h.enabled)
    .bind(h.pool_size)
    .bind(&h.notes)
    .bind(&h.endpoint)
    .bind(&h.status)
    .bind(&h.base_image)
    .bind(h.priority)
    .bind(h.max_vms)
    .bind(h.vm_cpu)
    .bind(&h.vm_memory)
    .bind(&h.vm_disk)
    .bind(h.vm_slots)
    .bind(&h.ingress_domain)
    .bind(&h.edge_scheme)
    .bind(h.edge_port)
    .fetch_one(db)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref d) if d.is_unique_violation() => anyhow!("a host named '{}' already exists", h.name),
        e => anyhow!(e),
    })?)
}

/// Everything an operator edits. The name is not among them: it is the Incus
/// remote, and renaming it would detach the certificate from the row.
pub async fn update_host(db: &Db, h: &Host) -> Result<()> {
    sqlx::query(
        r#"UPDATE host SET enabled=$2, pool_size=$3, notes=$4, endpoint=$5, status=$6, base_image=$7,
             priority=$8, max_vms=$9, vm_cpu=$10, vm_memory=$11, vm_disk=$12, vm_slots=$13,
             ingress_domain=$14, edge_scheme=$15, edge_port=$16, updated_at=now()
           WHERE host_id=$1"#,
    )
    .bind(h.host_id)
    .bind(h.enabled)
    .bind(h.pool_size)
    .bind(&h.notes)
    .bind(&h.endpoint)
    .bind(&h.status)
    .bind(&h.base_image)
    .bind(h.priority)
    .bind(h.max_vms)
    .bind(h.vm_cpu)
    .bind(&h.vm_memory)
    .bind(&h.vm_disk)
    .bind(h.vm_slots)
    .bind(&h.ingress_domain)
    .bind(&h.edge_scheme)
    .bind(h.edge_port)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn list_hosts(db: &Db) -> Result<Vec<Host>> {
    let rows = sqlx::query(&format!(r#"SELECT {HOST_COLS} FROM host ORDER BY host_id"#))
        .fetch_all(db)
        .await?;
    Ok(rows.iter().map(Host::from_row).collect::<Result<Vec<_>, _>>()?)
}

pub async fn get_host(db: &Db, host_id: i64) -> Result<Option<Host>> {
    let row = sqlx::query(&format!(r#"SELECT {HOST_COLS} FROM host WHERE host_id=$1"#))
        .bind(host_id)
        .fetch_optional(db)
        .await?;
    row.map(|r| Host::from_row(&r).map_err(Into::into)).transpose()
}

/// Refuses while the host carries VMs or runs still reference it. The VMs are
/// real machines: a deleted row would orphan them with nothing tracking them.
pub async fn delete_host(db: &Db, host_id: i64) -> Result<()> {
    let vms: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM vm WHERE host_id=$1"#)
        .bind(host_id)
        .fetch_one(db)
        .await?;
    if vms > 0 {
        anyhow::bail!("host still carries {vms} VM(s) — delete them first");
    }
    let active: i64 =
        sqlx::query_scalar(r#"SELECT count(*) FROM execution WHERE host_id=$1 AND status IN ('queued','running')"#)
            .bind(host_id)
            .fetch_one(db)
            .await?;
    if active > 0 {
        anyhow::bail!("host has {active} active run(s) — cancel them first");
    }
    sqlx::query(r#"DELETE FROM host WHERE host_id=$1"#).bind(host_id).execute(db).await?;
    Ok(())
}

/// `err=None` marks the host healthy (clears LastError, bumps LastSeenAt).
pub async fn set_host_health(db: &Db, host_id: i64, err: Option<&str>) -> Result<()> {
    sqlx::query(
        r#"UPDATE host SET last_error=$2,
             last_seen_at = CASE WHEN $2 IS NULL THEN now() ELSE last_seen_at END,
             -- Offline and back is the machine's doing; Draining is an operator's
             -- decision and survives any number of failed checks.
             status = CASE WHEN $2 IS NULL AND status='Offline' THEN 'Active'
                           WHEN $2 IS NOT NULL AND status='Active' THEN 'Offline'
                           ELSE status END
           WHERE host_id=$1"#,
    )
    .bind(host_id)
    .bind(err)
    .execute(db)
    .await?;
    Ok(())
}

/// What the Incus API reported about a host at its last health check.
pub async fn set_host_facts(db: &Db, host_id: i64, arch: &str, version: &str, cpus: i32, memory_mb: i64) -> Result<()> {
    sqlx::query(
        r#"UPDATE host SET arch=$2, incus_version=$3, cpu_total=$4, memory_total_mb=$5 WHERE host_id=$1"#,
    )
    .bind(host_id)
    .bind(arch)
    .bind(version)
    .bind(cpus)
    .bind(memory_mb)
    .execute(db)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// VMs — see local-infra/db/public/vm.sql
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Vm {
    pub vm_id: i64,
    pub host_id: i64,
    pub name: String,
    /// app | worker.
    pub role: String,
    pub slots: i32,
    pub cpu: i32,
    pub memory: String,
    pub disk: String,
    /// Provisioning | Running | Stopped | Failed.
    pub status: String,
    pub version: String,
    pub address: String,
    pub last_error: String,
    pub created_at: DateTime<Utc>,
}

impl Vm {
    pub fn is_worker(&self) -> bool {
        self.role == "worker"
    }

    /// The slot names this worker offers, which are what runs are assigned to.
    /// Numbered from 1, the systemd instance a slot runs as
    /// (`huntwell-worker@1`).
    pub fn slot_names(&self) -> Vec<String> {
        if !self.is_worker() {
            return Vec::new();
        }
        (1..=self.slots.max(0)).map(|n| slot_name(&self.name, n)).collect()
    }
}

/// One worker slot's name: the VM and its systemd instance number. This string
/// is what `execution.slot_name` holds and what `worker-pool` claims by.
pub fn slot_name(vm: &str, n: i32) -> String {
    format!("{vm}-{n}")
}

const VM_COLS: &str = r#"vm_id,host_id,name,role,slots,cpu,memory,disk,status,version,address,last_error,created_at"#;

pub async fn create_vm(db: &Db, host_id: i64, name: &str, role: &str, slots: i32, cpu: i32, memory: &str, disk: &str) -> Result<Vm> {
    let row = sqlx::query(&format!(
        r#"INSERT INTO vm (host_id,name,role,slots,cpu,memory,disk) VALUES ($1,$2,$3,$4,$5,$6,$7)
           RETURNING {VM_COLS}"#
    ))
    .bind(host_id)
    .bind(name)
    .bind(role)
    .bind(slots)
    .bind(cpu)
    .bind(memory)
    .bind(disk)
    .fetch_one(db)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref d) if d.is_unique_violation() => {
            if role == "app" {
                anyhow!("there is already an app VM — this installation runs one")
            } else {
                anyhow!("a VM named '{name}' already exists")
            }
        }
        e => anyhow!(e),
    })?;
    Ok(Vm::from_row(&row)?)
}

pub async fn list_vms(db: &Db) -> Result<Vec<Vm>> {
    let rows = sqlx::query(&format!(r#"SELECT {VM_COLS} FROM vm ORDER BY host_id, role, name"#))
        .fetch_all(db)
        .await?;
    Ok(rows.iter().map(Vm::from_row).collect::<Result<Vec<_>, _>>()?)
}

pub async fn list_host_vms(db: &Db, host_id: i64) -> Result<Vec<Vm>> {
    let rows = sqlx::query(&format!(r#"SELECT {VM_COLS} FROM vm WHERE host_id=$1 ORDER BY role, name"#))
        .bind(host_id)
        .fetch_all(db)
        .await?;
    Ok(rows.iter().map(Vm::from_row).collect::<Result<Vec<_>, _>>()?)
}

pub async fn get_vm(db: &Db, vm_id: i64) -> Result<Option<Vm>> {
    let row = sqlx::query(&format!(r#"SELECT {VM_COLS} FROM vm WHERE vm_id=$1"#))
        .bind(vm_id)
        .fetch_optional(db)
        .await?;
    row.map(|r| Vm::from_row(&r).map_err(Into::into)).transpose()
}

/// The next free worker name on a host: `hw-<host>-w1`, `-w2`, … The host is in
/// the name so a slot name read in a run's log says which machine it ran on.
pub async fn next_worker_name(db: &Db, host: &str) -> Result<String> {
    let taken: Vec<String> = sqlx::query_scalar(r#"SELECT name FROM vm WHERE role='worker'"#)
        .fetch_all(db)
        .await?;
    let mut n = 1;
    loop {
        let candidate = format!("hw-{host}-w{n}");
        if !taken.contains(&candidate) {
            return Ok(candidate);
        }
        n += 1;
    }
}

pub async fn set_vm_status(db: &Db, vm_id: i64, status: &str, err: &str) -> Result<()> {
    sqlx::query(r#"UPDATE vm SET status=$2, last_error=$3, updated_at=now() WHERE vm_id=$1"#)
        .bind(vm_id)
        .bind(status)
        .bind(err)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn set_vm_running(db: &Db, vm_id: i64, version: &str, address: &str) -> Result<()> {
    sqlx::query(
        r#"UPDATE vm SET status='Running', version=$2, address=$3, last_error='', updated_at=now() WHERE vm_id=$1"#,
    )
    .bind(vm_id)
    .bind(version)
    .bind(address)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn set_vm_slots(db: &Db, vm_id: i64, slots: i32) -> Result<()> {
    sqlx::query(r#"UPDATE vm SET slots=$2, updated_at=now() WHERE vm_id=$1"#)
        .bind(vm_id)
        .bind(slots)
        .execute(db)
        .await?;
    Ok(())
}

/// Refuses while a run is assigned to one of this VM's slots, so run history
/// keeps meaning and nothing is torn down under a running plan.
pub async fn delete_vm(db: &Db, vm: &Vm) -> Result<()> {
    let slots = vm.slot_names();
    if !slots.is_empty() {
        let active: i64 = sqlx::query_scalar(
            r#"SELECT count(*) FROM execution WHERE host_id=$1 AND slot_name = ANY($2) AND status IN ('queued','running')"#,
        )
        .bind(vm.host_id)
        .bind(&slots)
        .fetch_one(db)
        .await?;
        if active > 0 {
            anyhow::bail!("{} has {active} active run(s) — cancel them first", vm.name);
        }
    }
    sqlx::query(r#"DELETE FROM vm WHERE vm_id=$1"#).bind(vm.vm_id).execute(db).await?;
    Ok(())
}

pub async fn get_setting(db: &Db, key: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(r#"SELECT value FROM control_setting WHERE key=$1"#)
        .bind(key)
        .fetch_optional(db)
        .await?)
}

/// The model chosen for each agent stage, as set in the admin console.
///
/// Missing keys simply do not appear, which is what leaves that stage on the
/// CLI default. Read once per process — see `agent::set_stage_models`.
/// The kinds every new account gets. Tables and people are the product;
/// reports and files are still experimental, so they are off unless somebody
/// turns them on.
pub const DEFAULT_KINDS: [&str; 2] = ["prospects", "artifacts"];

/// The settings key holding the installation-wide default.
pub const KINDS_SETTING: &str = "kinds_default";

/// Parses a stored kind list, keeping only kinds that exist.
pub fn parse_kinds(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for piece in raw.split([',', ' ', '\n', '\t']) {
        let p = piece.trim().to_ascii_lowercase();
        if p.is_empty() {
            continue;
        }
        // parse() maps anything unknown to prospects, so check the round trip
        // rather than trusting the input.
        let k = PlanKind::parse(&p);
        if k.as_str() == p && !out.iter().any(|x| x == &p) {
            out.push(p);
        }
    }
    out
}

/// Which plan kinds an account may create.
///
/// Account setting first, then the installation default, then the built-in.
/// An account row that says nothing is the normal case: it means "whatever the
/// installation currently allows", so enabling a feature for everyone is one
/// settings write rather than an update over every row.
pub async fn allowed_kinds(db: &Db, account_id: i64) -> Vec<String> {
    if let Ok(Some(acc)) = get_account(db, account_id).await {
        let own = parse_kinds(&acc.enabled_kinds);
        if !own.is_empty() {
            return own;
        }
    }
    installation_kinds(db).await
}

/// The installation-wide default, for accounts that have no say of their own.
pub async fn installation_kinds(db: &Db) -> Vec<String> {
    if let Ok(Some(raw)) = get_setting(db, KINDS_SETTING).await {
        let parsed = parse_kinds(&raw);
        if !parsed.is_empty() {
            return parsed;
        }
    }
    DEFAULT_KINDS.iter().map(|s| s.to_string()).collect()
}

/// Sets one account's kinds. Empty puts it back on the installation default.
/// The wording an acknowledgement is against. Change it and every existing
/// acceptance keeps the text it was given, which is the point of storing it.
pub const PLATFORM_ACK_TEXT: &str = "I have the right to collect data from LinkedIn, Facebook, Instagram, X and Threads, \
and I accept responsibility for doing so, including any claim brought by those platforms.";

/// Records (or withdraws) the platform acknowledgement for a **workspace**.
///
/// Stored against the workspace, not the person: it governs the plans and the
/// data, both of which belong to the workspace. `by` is the individual who
/// clicked, kept because a dispute asks who accepted, not just whether someone
/// did. Withdrawing clears all three, so a run started afterwards refuses those
/// hosts again.
pub async fn set_platform_ack(db: &Db, workspace_id: i64, by: i64, on: bool) -> Result<()> {
    sqlx::query(
        r#"UPDATE account SET
             platform_ack_at   = CASE WHEN $3 THEN now() ELSE NULL END,
             platform_ack_by   = CASE WHEN $3 THEN $2 ELSE NULL END,
             platform_ack_text = CASE WHEN $3 THEN $4 ELSE '' END
           WHERE account_id=$1"#,
    )
    .bind(workspace_id)
    .bind(by)
    .bind(on)
    .bind(PLATFORM_ACK_TEXT)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn set_account_kinds(db: &Db, account_id: i64, kinds: &str) -> Result<()> {
    sqlx::query(r#"UPDATE account SET enabled_kinds=$2 WHERE account_id=$1"#)
        .bind(account_id)
        .bind(parse_kinds(kinds).join(","))
        .execute(db)
        .await?;
    Ok(())
}

/// Accounts for the admin console: who exists, and what they may build.
pub async fn list_accounts_brief(db: &Db, limit: i64) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"SELECT a.account_id, a.email, a.display_name, a.enabled_kinds, a.connected_logins, a.modules, a.stage_models, a.created_at,
                  (a.mfa_enabled_at IS NOT NULL) AS mfa_enabled, a.sell_usd_per_mtoken,
                  (SELECT count(*) FROM plan p WHERE p.account_id = a.account_id) AS plans,
                  coalesce((SELECT u.credit_usd_micros FROM account_usage u WHERE u.account_id = a.account_id), 0) AS credit_micros,
                  coalesce((SELECT sum(c.usd_micros) FROM credit_purchase c WHERE c.account_id = a.account_id AND c.kind='grant'), 0)::bigint AS granted_micros
           FROM account a ORDER BY a.account_id DESC LIMIT $1"#,
    )
    .bind(limit.clamp(1, 500))
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "account_id": r.get::<i64, _>("account_id"),
                "email": r.get::<String, _>("email"),
                "display_name": r.get::<String, _>("display_name"),
                "kinds": r.get::<String, _>("enabled_kinds"),
                "connected_logins": r.get::<bool, _>("connected_logins"),
                "modules": parse_modules(&r.get::<String, _>("modules")),
                // How many stages run on a model of this workspace's own.
                "own_models": parse_account_models(&r.get::<String, _>("stage_models")).len(),
                "mfa_enabled": r.get::<bool, _>("mfa_enabled"),
                // Its own rate, or null when it pays the installation's.
                "sell_usd_per_mtoken": r.get::<Option<f64>, _>("sell_usd_per_mtoken"),
                "plans": r.get::<i64, _>("plans"),
                // Spendable credit now, and how much of all credit ever added was free.
                "credits_usd": r.get::<i64, _>("credit_micros") as f64 / 1e6,
                "granted_usd": r.get::<i64, _>("granted_micros") as f64 / 1e6,
                "created_at": r.get::<DateTime<Utc>, _>("created_at").to_rfc3339(),
            })
        })
        .collect())
}

pub async fn stage_models(db: &Db) -> HashMap<String, String> {
    // Keyed as `agent::model_slots`: a stage, or `type.stage` for one kind of plan.
    let mut out = HashMap::new();
    for (slot, key, _) in crate::agent::model_slots() {
        if let Ok(Some(v)) = get_setting(db, &key).await {
            if !v.trim().is_empty() {
                out.insert(slot, v);
            }
        }
    }
    out
}

/// The models an operator set for one workspace alone: stage → model id.
/// Only stages in `agent::STAGES`, only non-empty values.
pub async fn account_stage_models(db: &Db, account_id: i64) -> HashMap<String, String> {
    let raw: String = sqlx::query_scalar(r#"SELECT stage_models FROM account WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    parse_account_models(&raw)
}

fn parse_account_models(raw: &str) -> HashMap<String, String> {
    let all: HashMap<String, String> = serde_json::from_str(raw).unwrap_or_default();
    let slots = crate::agent::model_slots();
    all.into_iter()
        .map(|(k, v)| (k, v.trim().to_string()))
        .filter(|(k, v)| !v.is_empty() && slots.iter().any(|(s, _, _)| s == k))
        .collect()
}

/// Replace a workspace's own models. Operator-only; the ids were checked by
/// the caller. An empty map puts the workspace back on the installation's.
pub async fn set_account_stage_models(db: &Db, account_id: i64, models: &HashMap<String, String>) -> Result<bool> {
    let clean = parse_account_models(&serde_json::to_string(models)?);
    // Sorted, so the stored text does not change when nothing did.
    let ordered: std::collections::BTreeMap<&String, &String> = clean.iter().collect();
    let text = if ordered.is_empty() { String::new() } else { serde_json::to_string(&ordered)? };
    Ok(sqlx::query(r#"UPDATE account SET stage_models=$2 WHERE account_id=$1"#).bind(account_id).bind(text).execute(db).await?.rows_affected() > 0)
}

/// The models in force for one workspace: its own where an operator set one,
/// the installation's for every other stage. What a run, a draft, an outreach
/// email and the Chrome assistant all read.
///
/// Keyed as `agent::model_slots`. Most specific first: the workspace's choice
/// for a kind of plan, the workspace's for every plan, the installation's for
/// that kind, the installation's for every plan. So "this workspace researches
/// on X" holds for all its plans unless the workspace itself says otherwise
/// for one kind.
pub async fn stage_models_for(db: &Db, account_id: i64) -> HashMap<String, String> {
    merge_models(stage_models(db).await, account_stage_models(db, account_id).await)
}

fn merge_models(mut everyone: HashMap<String, String>, own: HashMap<String, String>) -> HashMap<String, String> {
    // The workspace's general choice for a stage outranks the installation's
    // choice for one kind of plan: drop the latter where the workspace has not
    // made that typed choice itself.
    everyone.retain(|key, _| match key.split_once('.') {
        Some((_, stage)) => own.contains_key(key) || !own.contains_key(stage),
        None => true,
    });
    everyone.extend(own);
    everyone
}

// ---- operators' sign-ins to the admin console (`admin_session.sql`) ------------

/// Record an operator's sign-in under the hash of its cookie token, and clear
/// out the ones that have run out.
pub async fn create_admin_session(db: &Db, token_hash: &str, email: &str, hours: i64) -> Result<()> {
    sqlx::query("DELETE FROM admin_session WHERE expires_at < now()").execute(db).await?;
    sqlx::query("INSERT INTO admin_session (token_hash, email, expires_at) VALUES ($1, $2, now() + make_interval(hours => $3::int)) ON CONFLICT DO NOTHING")
        .bind(token_hash)
        .bind(email)
        .bind(hours)
        .execute(db)
        .await?;
    Ok(())
}

/// Whose sign-in this is, while it lasts.
pub async fn admin_session_email(db: &Db, token_hash: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar("SELECT email FROM admin_session WHERE token_hash=$1 AND expires_at > now()").bind(token_hash).fetch_optional(db).await?)
}

pub async fn delete_admin_session(db: &Db, token_hash: &str) -> Result<()> {
    sqlx::query("DELETE FROM admin_session WHERE token_hash=$1").bind(token_hash).execute(db).await?;
    Ok(())
}

// ---- operator alerts (admin → Alerts; `alerts.rs`) -----------------------------

pub async fn queue_operator_alert(db: &Db, event: &str, text: &str) -> Result<()> {
    sqlx::query("INSERT INTO operator_alert (event, text) VALUES ($1, $2)")
        .bind(event)
        .bind(text.chars().take(3000).collect::<String>())
        .execute(db)
        .await?;
    Ok(())
}

/// The next alert due, leased so two senders never post it twice:
/// (id, event, text, attempts).
pub async fn claim_due_operator_alert(db: &Db, retry_after_seconds: i64) -> Result<Option<(i64, String, String, i32)>> {
    let row = sqlx::query(
        r#"UPDATE operator_alert
           SET attempts = attempts + 1,
               next_attempt_at = now() + make_interval(secs => $1::double precision)
           WHERE alert_id = (
               SELECT alert_id FROM operator_alert
               WHERE next_attempt_at <= now()
               ORDER BY next_attempt_at
               LIMIT 1
               FOR UPDATE SKIP LOCKED
           )
           RETURNING alert_id, event, text, attempts"#,
    )
    .bind(retry_after_seconds as f64)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| (r.get("alert_id"), r.get("event"), r.get("text"), r.get("attempts"))))
}

/// Sent, or given up on: either way the row (and the person's details in its
/// text) goes.
pub async fn finish_operator_alert(db: &Db, alert_id: i64) -> Result<()> {
    sqlx::query("DELETE FROM operator_alert WHERE alert_id=$1").bind(alert_id).execute(db).await?;
    Ok(())
}

pub async fn retry_operator_alert(db: &Db, alert_id: i64, err: &str, retry_in: i64) -> Result<()> {
    sqlx::query("UPDATE operator_alert SET last_error=$2, next_attempt_at = now() + make_interval(secs => $3::double precision) WHERE alert_id=$1")
        .bind(alert_id)
        .bind(err.chars().take(500).collect::<String>())
        .bind(retry_in as f64)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn set_setting(db: &Db, key: &str, value: &str) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO control_setting (key,value) VALUES ($1,$2)
           ON CONFLICT (key) DO UPDATE SET value=excluded.value, updated_at=now()"#,
    )
    .bind(key)
    .bind(value)
    .execute(db)
    .await?;
    Ok(())
}

/// How many operators exist. Zero means the install has not been claimed.
pub async fn count_admin_users(db: &Db) -> Result<i64> {
    Ok(sqlx::query_scalar(r#"SELECT count(*) FROM admin_user"#).fetch_one(db).await?)
}

/// What the control plane can see, for the banner it prints at boot.
///
/// An operator's first question on a new install is "is it looking at the right
/// database", and the answer should not require them to go and ask Postgres
/// themselves.
pub struct DatabaseFacts {
    pub server: String,
    pub database: String,
    pub tables: i64,
    pub accounts: i64,
    pub plans: i64,
    pub hosts: i64,
    pub operators: i64,
}

pub async fn database_facts(db: &Db) -> Result<DatabaseFacts> {
    let (server, database): (String, String) =
        sqlx::query_as("SELECT version(), current_database()").fetch_one(db).await?;
    // The major version is the useful part; the rest is build and platform.
    let server = server.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    let tables: i64 =
        sqlx::query_scalar("SELECT count(*) FROM information_schema.tables WHERE table_schema='public'")
            .fetch_one(db)
            .await?;
    // Counted individually rather than in one query so a table that does not
    // exist yet reports zero instead of failing the whole banner.
    //
    // Each count is its own statement, not a `format!` over a table name: a
    // name spliced into SQL is invisible to anything checking the SQL, and a
    // count that fails here is swallowed as zero — so a wrong name would not
    // error, it would just make the banner lie about an empty database.
    async fn count(db: &Db, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(db).await.unwrap_or(0)
    }
    Ok(DatabaseFacts {
        server,
        database,
        tables,
        accounts: count(db, "SELECT count(*) FROM account").await,
        plans: count(db, "SELECT count(*) FROM plan").await,
        hosts: count(db, "SELECT count(*) FROM host").await,
        operators: count(db, "SELECT count(*) FROM admin_user").await,
    })
}

/// Record an operator, keyed to the operators' Cognito pool by subject.
pub async fn upsert_admin_user(db: &Db, email: &str, cognito_sub: &str) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO admin_user (email,cognito_sub) VALUES (lower($1),$2)
           ON CONFLICT (email) DO UPDATE SET cognito_sub=excluded.cognito_sub"#,
    )
    .bind(email)
    .bind(cognito_sub)
    .execute(db)
    .await?;
    Ok(())
}

/// An operator's subject, if the address is an operator at all.
pub async fn admin_user_sub(db: &Db, email: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(r#"SELECT cognito_sub FROM admin_user WHERE email=lower($1)"#)
        .bind(email)
        .fetch_optional(db)
        .await?)
}

// ---- pool dispatch: assignment, claiming, heartbeats -----------------------

/// Admin placement: pins a queued, unplaced run to (host, slot). Guarded so a
/// racing cancel (or double placement) loses cleanly.
pub async fn assign_execution(db: &Db, execution_id: i64, host_id: i64, slot: &str) -> Result<bool> {
    Ok(sqlx::query(
        r#"UPDATE execution SET host_id=$2, slot_name=$3 WHERE execution_id=$1 AND status='queued' AND host_id IS NULL"#,
    )
    .bind(execution_id)
    .bind(host_id)
    .bind(slot)
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

/// The slot supervisor's poll: claim the oldest run assigned to me. Atomic via
/// FOR UPDATE SKIP LOCKED, so a replaced slot with the same name can't double-claim.
pub async fn claim_next_execution(db: &Db, host_id: i64, slot: &str) -> Result<Option<i64>> {
    Ok(sqlx::query_scalar(
        r#"UPDATE execution SET claimed_at=now(), heartbeat_at=now()
           WHERE execution_id = (
               SELECT execution_id FROM execution
               WHERE status='queued' AND host_id=$1 AND slot_name=$2 AND claimed_at IS NULL
               ORDER BY execution_id LIMIT 1 FOR UPDATE SKIP LOCKED)
           RETURNING execution_id"#,
    )
    .bind(host_id)
    .bind(slot)
    .fetch_optional(db)
    .await?)
}

/// One round-trip: refresh the heartbeat and learn whether a cancel is wanted.
pub async fn heartbeat_execution(db: &Db, execution_id: i64) -> Result<bool> {
    Ok(sqlx::query_scalar(
        r#"UPDATE execution SET heartbeat_at=now() WHERE execution_id=$1 RETURNING cancel_requested"#,
    )
    .bind(execution_id)
    .fetch_optional(db)
    .await?
    .unwrap_or(false))
}

/// Ask a run to stop by itself and keep what it found (`pipeline::watch_for_stop`).
/// A queued run has nothing to keep and is ended where it waits. Returns what
/// happened: "stopping", "ended" (was queued) or `None` when it is not going.
pub async fn request_execution_stop(db: &Db, execution_id: i64) -> Result<Option<&'static str>> {
    let status: Option<String> = sqlx::query_scalar(
        r#"UPDATE execution SET stop_requested=true WHERE execution_id=$1 AND status IN ('queued','running') RETURNING status"#,
    )
    .bind(execution_id)
    .fetch_optional(db)
    .await?;
    match status.as_deref() {
        Some("queued") => {
            // Still queued by the time it is finished, or a worker has it and
            // the run will see the flag itself.
            let n = sqlx::query(r#"UPDATE execution SET stopped_reason='operator' WHERE execution_id=$1 AND status='queued' AND claimed_at IS NULL"#)
                .bind(execution_id)
                .execute(db)
                .await?
                .rows_affected();
            if n > 0 {
                finish_execution(db, execution_id, "cancelled", Some(130)).await?;
                return Ok(Some("ended"));
            }
            Ok(Some("stopping"))
        }
        Some(_) => Ok(Some("stopping")),
        None => Ok(None),
    }
}

/// The run's process takes the run: true for the first process to ask while
/// the run is still to be done, false for every other (`process_taken_at`).
pub async fn take_execution(db: &Db, execution_id: i64) -> Result<bool> {
    let n = sqlx::query(
        r#"UPDATE execution SET process_taken_at=now()
           WHERE execution_id=$1 AND process_taken_at IS NULL AND status IN ('queued','running')"#,
    )
    .bind(execution_id)
    .execute(db)
    .await?
    .rows_affected();
    Ok(n > 0)
}

/// The run's row says it is over (cancelled, failed, finished) or is gone.
/// Only a definite answer counts: an error is "no".
pub async fn execution_ended_elsewhere(db: &Db, execution_id: i64) -> bool {
    match sqlx::query_scalar::<_, String>(r#"SELECT status FROM execution WHERE execution_id=$1"#).bind(execution_id).fetch_optional(db).await {
        Ok(Some(status)) => !matches!(status.as_str(), "queued" | "running"),
        Ok(None) => true,
        Err(_) => false,
    }
}

pub async fn execution_stop_requested(db: &Db, execution_id: i64) -> bool {
    sqlx::query_scalar(r#"SELECT stop_requested FROM execution WHERE execution_id=$1"#).bind(execution_id).fetch_optional(db).await.ok().flatten().unwrap_or(false)
}

pub async fn request_execution_cancel(db: &Db, execution_id: i64) -> Result<()> {
    sqlx::query(r#"UPDATE execution SET cancel_requested=true WHERE execution_id=$1"#)
        .bind(execution_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Queued runs the placement loop has not yet routed to a slot.
/// Runs waiting in local dispatch, oldest first: (execution, plan, account).
/// Internal to the runner — never answers a request.
/// Results a plan stored since `since` — what a run found, when it ended
/// before it could count them itself.
pub async fn count_found_since(db: &Db, plan_id: i64, since: DateTime<Utc>) -> Result<i64> {
    Ok(sqlx::query_scalar(
        r#"SELECT (SELECT count(*) FROM prospect WHERE plan_id=$1 AND first_seen_utc >= $2)
                + (SELECT count(*) FROM artifact WHERE plan_id=$1 AND first_seen_utc >= $2)
                + (SELECT count(*) FROM report   WHERE plan_id=$1 AND first_seen_utc >= $2)
                + (SELECT count(*) FROM asset    WHERE plan_id=$1 AND first_seen_utc >= $2)"#,
    )
    .bind(plan_id)
    .bind(since)
    .fetch_one(db)
    .await?)
}

pub async fn queued_local_executions(db: &Db, limit: i64) -> Result<Vec<(i64, i64, i64)>> {
    Ok(sqlx::query_as(
        r#"SELECT execution_id, plan_id, account_id FROM execution
           WHERE status='queued' AND host_id IS NULL AND trigger<>'browser' ORDER BY execution_id LIMIT $1"#,
    )
    .bind(limit.clamp(1, 500))
    .fetch_all(db)
    .await?)
}

pub async fn unplaced_queued_executions(db: &Db, limit: i64) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        r#"SELECT execution_id FROM execution WHERE status='queued' AND host_id IS NULL AND trigger<>'browser' ORDER BY execution_id LIMIT $1"#,
    )
    .bind(limit.clamp(1, 200))
    .fetch_all(db)
    .await?)
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct PoolExecution {
    pub execution_id: i64,
    pub host_id: i64,
    pub slot_name: String,
    pub status: String,
}

/// Every non-terminal placed run — the busy/free map for placement and the UI.
pub async fn pool_execution_snapshot(db: &Db) -> Result<Vec<PoolExecution>> {
    let rows = sqlx::query(
        r#"SELECT execution_id,host_id,slot_name,status FROM execution
           WHERE status IN ('queued','running') AND host_id IS NOT NULL AND slot_name IS NOT NULL"#,
    )
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(PoolExecution::from_row).collect::<Result<Vec<_>, _>>()?)
}

/// Claimed runs whose supervisor stopped heartbeating (slot SIGKILL, node
/// loss): fail them so the plan unblocks. Returns the affected run ids.
pub async fn reap_stale_pool_executions(db: &Db, stale_secs: i64) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        r#"UPDATE execution SET status='failed', exit_code=-1, finished_at=now()
           WHERE status IN ('queued','running') AND claimed_at IS NOT NULL
             AND heartbeat_at < now() - make_interval(secs => $1)
           RETURNING execution_id"#,
    )
    .bind(stale_secs as f64)
    .fetch_all(db)
    .await?)
}

/// Queued-but-unclaimed runs assigned to a slot that no longer exists on the
/// host (scale-down, dead slot): clear the placement so they are re-routed.
/// Returns the affected run ids so the caller can write the routing log.
pub async fn unassign_lost_executions(db: &Db, host_id: i64, live_slots: &[String]) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        r#"UPDATE execution SET host_id=NULL, slot_name=NULL
           WHERE status='queued' AND claimed_at IS NULL AND host_id=$1 AND NOT (slot_name = ANY($2))
           RETURNING execution_id"#,
    )
    .bind(host_id)
    .bind(live_slots)
    .fetch_all(db)
    .await?)
}

/// One routing-audit row (see route_log.sql). Best-effort at every call site —
/// a failed audit write must never fail a placement.
pub async fn append_route_log(db: &Db, execution_id: i64, event: &str, host_id: Option<i64>, slot: Option<&str>, detail: &str) -> Result<()> {
    sqlx::query(r#"INSERT INTO route_log (execution_id,event,host_id,slot_name,detail) VALUES ($1,$2,$3,$4,$5)"#)
        .bind(execution_id)
        .bind(event)
        .bind(host_id)
        .bind(slot)
        .bind(&detail.chars().take(200).collect::<String>())
        .execute(db)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct RouteLogRow {
    pub route_log_id: i64,
    pub execution_id: i64,
    pub event: String,
    pub host_id: Option<i64>,
    pub host_name: Option<String>,
    pub slot_name: Option<String>,
    pub detail: String,
    pub source: Option<String>,
    pub account_id: Option<i64>,
    pub created_at: DateTime<Utc>,
}

/// The routing audit trail, newest first, joined with plan + host names for
/// display. Admin-only (unscoped).
pub async fn list_route_log(db: &Db, limit: i64) -> Result<Vec<RouteLogRow>> {
    let rows = sqlx::query(
        r#"SELECT l.route_log_id, l.execution_id, l.event, l.host_id, h.name AS host_name, l.slot_name,
                  l.detail, p.source, r.account_id, l.created_at
           FROM route_log l
           LEFT JOIN execution r ON r.execution_id=l.execution_id
           LEFT JOIN plan p ON p.plan_id=r.plan_id
           LEFT JOIN host h ON h.host_id=l.host_id
           ORDER BY l.route_log_id DESC LIMIT $1"#,
    )
    .bind(limit.clamp(1, 1000))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(RouteLogRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct AdminExecutionRow {
    pub execution_id: i64,
    pub plan_id: i64,
    pub account_id: i64,
    pub source: String,
    pub status: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub host_id: Option<i64>,
    pub slot_name: Option<String>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    /// What Cursor said the run cost, µUSD. Zero when it reported nothing.
    pub cost_usd_micros: i64,
    pub model_scrape: String,
    /// The account's own rate per million tokens, if an operator set one.
    #[sqlx(default)]
    pub sell_rate: Option<f64>,
}

// ---------------------------------------------------------------------------
// Outreach: cold emails drafted to prospects. Every read and write is scoped to
// the workspace (`account_id`); a draft's versions repeat it so they are too.
// ---------------------------------------------------------------------------

/// What the drafter is told about the workspace's product, and its rules.
#[derive(Debug, Clone, Default, Serialize)]
pub struct OutreachProfile {
    pub product: String,
    pub rules: String,
}

pub async fn get_outreach_profile(db: &Db, account_id: i64) -> Result<OutreachProfile> {
    let row = sqlx::query(r#"SELECT product, rules FROM outreach_profile WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| OutreachProfile { product: r.get(0), rules: r.get(1) }).unwrap_or_default())
}

pub async fn set_outreach_profile(db: &Db, account_id: i64, product: &str, rules: &str, by: i64) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO outreach_profile (account_id, product, rules, updated_by) VALUES ($1,$2,$3,$4)
           ON CONFLICT (account_id) DO UPDATE SET product=excluded.product, rules=excluded.rules,
             updated_by=excluded.updated_by, updated_at=now()"#,
    )
    .bind(account_id)
    .bind(product)
    .bind(rules)
    .bind(by)
    .execute(db)
    .await?;
    Ok(())
}

/// A plan's own outreach design. Used only while `custom` is on; the text is
/// kept when it is switched off, so turning it back on loses nothing.
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct PlanOutreach {
    pub custom: bool,
    /// With `custom` off: the saved profile this plan uses, if any.
    #[serde(default)]
    pub design_id: Option<i64>,
    /// Who this campaign is for and the angle to take.
    pub brief: String,
    /// Replaces the workspace's product description when set.
    pub product: String,
    /// Added to the workspace's rules; these win where they differ.
    pub rules: String,
}

/// A campaign as the drafter sees it: a saved profile, or a plan's own
/// design. Exactly one of `plan_id` / `design_id` is set — the one a draft
/// is pinned to.
#[derive(Debug, Clone, Default)]
pub struct Campaign {
    pub plan_id: Option<i64>,
    pub design_id: Option<i64>,
    pub name: String,
    pub design: PlanOutreach,
}

/// A saved outreach profile, not tied to any plan.
#[derive(Debug, Clone, Serialize)]
pub struct OutreachDesign {
    pub design_id: i64,
    pub name: String,
    pub brief: String,
    pub product: String,
    pub rules: String,
    /// Plans using it as their outreach.
    pub plans: i64,
    pub updated_at: DateTime<Utc>,
}

pub async fn list_outreach_designs(db: &Db, account_id: i64) -> Result<Vec<OutreachDesign>> {
    let rows = sqlx::query(
        r#"SELECT d.design_id, d.name, d.brief, d.product, d.rules, d.updated_at,
                  (SELECT count(*) FROM plan p WHERE p.account_id=d.account_id AND p.outreach_design_id=d.design_id AND NOT p.outreach_custom) AS plans
           FROM outreach_design d WHERE d.account_id=$1 ORDER BY lower(d.name)"#,
    )
    .bind(account_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| OutreachDesign {
            design_id: r.get("design_id"),
            name: r.get("name"),
            brief: r.get("brief"),
            product: r.get("product"),
            rules: r.get("rules"),
            plans: r.get("plans"),
            updated_at: r.get("updated_at"),
        })
        .collect())
}

/// Whether a design is this workspace's.
pub async fn outreach_design_exists(db: &Db, account_id: i64, design_id: i64) -> Result<bool> {
    Ok(sqlx::query_scalar::<_, i64>(r#"SELECT design_id FROM outreach_design WHERE account_id=$1 AND design_id=$2"#)
        .bind(account_id)
        .bind(design_id)
        .fetch_optional(db)
        .await?
        .is_some())
}

/// Create (`design_id` None) or update a saved profile. `Ok(None)` when the
/// one to update is not this workspace's. A name already taken is an error
/// the caller turns into a message.
pub async fn save_outreach_design(
    db: &Db,
    account_id: i64,
    design_id: Option<i64>,
    name: &str,
    d: &PlanOutreach,
    by: i64,
) -> Result<Option<i64>> {
    let q = match design_id {
        None => sqlx::query_scalar::<_, i64>(
            r#"INSERT INTO outreach_design (account_id, name, brief, product, rules, created_by)
               VALUES ($1,$3,$4,$5,$6,$7) RETURNING design_id"#,
        ),
        Some(_) => sqlx::query_scalar::<_, i64>(
            r#"UPDATE outreach_design SET name=$3, brief=$4, product=$5, rules=$6, updated_at=now()
               WHERE account_id=$1 AND design_id=$2 RETURNING design_id"#,
        ),
    };
    Ok(q.bind(account_id)
        .bind(design_id.unwrap_or(0))
        .bind(name)
        .bind(&d.brief)
        .bind(&d.product)
        .bind(&d.rules)
        .bind(by)
        .fetch_optional(db)
        .await?)
}

/// Delete a saved profile. Plans that used it fall back to the workspace's
/// settings; drafts written with it keep their text.
pub async fn delete_outreach_design(db: &Db, account_id: i64, design_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"DELETE FROM outreach_design WHERE account_id=$1 AND design_id=$2"#)
        .bind(account_id)
        .bind(design_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

pub async fn get_plan_outreach(db: &Db, account_id: i64, plan_id: i64) -> Result<Option<PlanOutreach>> {
    let row = sqlx::query(
        r#"SELECT outreach_custom, outreach_brief, outreach_product, outreach_rules, outreach_design_id FROM plan WHERE account_id=$1 AND plan_id=$2"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| PlanOutreach { custom: r.get(0), brief: r.get(1), product: r.get(2), rules: r.get(3), design_id: r.get(4) }))
}

pub async fn set_plan_outreach(db: &Db, account_id: i64, plan_id: i64, o: &PlanOutreach) -> Result<bool> {
    Ok(sqlx::query(
        r#"UPDATE plan SET outreach_custom=$3, outreach_brief=$4, outreach_product=$5, outreach_rules=$6, outreach_design_id=$7, updated_at=now()
           WHERE account_id=$1 AND plan_id=$2"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .bind(o.custom)
    .bind(&o.brief)
    .bind(&o.product)
    .bind(&o.rules)
    .bind(o.design_id)
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

/// The design a draft is written to: a saved profile picked for it, else its
/// plan's own design, else the saved profile that plan uses. `None` means the
/// workspace's settings alone. Everything is looked up within the workspace,
/// so an id from elsewhere resolves to nothing.
pub async fn outreach_campaign(db: &Db, account_id: i64, design_id: Option<i64>, plan_id: Option<i64>) -> Result<Option<Campaign>> {
    let from_design = |r: sqlx::postgres::PgRow| Campaign {
        plan_id: None,
        design_id: Some(r.get(0)),
        name: r.get(1),
        design: PlanOutreach { custom: true, design_id: None, brief: r.get(2), product: r.get(3), rules: r.get(4) },
    };
    const DESIGN: &str = r#"SELECT design_id, name, brief, product, rules FROM outreach_design WHERE account_id=$1 AND design_id=$2"#;
    if let Some(id) = design_id {
        return Ok(sqlx::query(DESIGN).bind(account_id).bind(id).fetch_optional(db).await?.map(from_design));
    }
    let Some(plan_id) = plan_id else { return Ok(None) };
    let Some(r) = sqlx::query(
        r#"SELECT source, outreach_custom, outreach_brief, outreach_product, outreach_rules, outreach_design_id
           FROM plan WHERE account_id=$1 AND plan_id=$2"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .fetch_optional(db)
    .await?
    else {
        return Ok(None);
    };
    if r.get::<bool, _>(1) {
        return Ok(Some(Campaign {
            plan_id: Some(plan_id),
            design_id: None,
            name: r.get(0),
            design: PlanOutreach { custom: true, design_id: None, brief: r.get(2), product: r.get(3), rules: r.get(4) },
        }));
    }
    match r.get::<Option<i64>, _>(5) {
        Some(id) => Ok(sqlx::query(DESIGN).bind(account_id).bind(id).fetch_optional(db).await?.map(from_design)),
        None => Ok(None),
    }
}

/// Plans in a workspace with their own outreach on — what a hand-entered
/// draft can be written for.
pub async fn outreach_campaigns(db: &Db, account_id: i64) -> Result<Vec<(i64, String)>> {
    Ok(sqlx::query_as(r#"SELECT plan_id, source FROM plan WHERE account_id=$1 AND outreach_custom ORDER BY lower(source)"#)
        .bind(account_id)
        .fetch_all(db)
        .await?)
}

/// A person's own sign-off. Theirs, whichever workspace they draft in.
pub async fn get_outreach_footer(db: &Db, person: i64) -> Result<String> {
    let f: Option<String> = sqlx::query_scalar(r#"SELECT outreach_footer FROM account WHERE account_id=$1"#)
        .bind(person)
        .fetch_optional(db)
        .await?;
    Ok(f.unwrap_or_default())
}

pub async fn set_outreach_footer(db: &Db, person: i64, footer: &str) -> Result<()> {
    sqlx::query(r#"UPDATE account SET outreach_footer=$2 WHERE account_id=$1"#)
        .bind(person)
        .bind(footer)
        .execute(db)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct OutreachRow {
    pub outreach_id: i64,
    pub created_by: i64,
    pub prospect_id: Option<i64>,
    pub recipient_name: String,
    pub recipient_email: String,
    pub recipient_title: String,
    pub recipient_company: String,
    pub recipient_notes: String,
    pub subject: String,
    pub body: String,
    pub footer: String,
    pub version: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Who drafted it, for a team's list.
    pub created_by_name: String,
    /// The plan whose own outreach design it was written with, if any.
    pub plan_id: Option<i64>,
    /// The saved profile it was written with, if any.
    pub design_id: Option<i64>,
    /// The custom-schema row it was written to, if not a prospect.
    pub artifact_id: Option<i64>,
    pub recipient_linkedin: String,
    /// What it was written for: the profile's name, or the plan's.
    pub campaign: Option<String>,
    /// Their Reddit username, without "u/".
    pub recipient_reddit: String,
    /// Queued for the Chrome extension: 'linkedin' | 'reddit', '' when not.
    pub send_channel: String,
    pub queued_at: Option<DateTime<Utc>>,
    /// When it went, and how ('linkedin' | 'reddit' | 'email' | 'other').
    pub sent_at: Option<DateTime<Utc>>,
    pub sent_via: String,
}

const OUTREACH_COLS: &str = r#"o.outreach_id, o.created_by, o.prospect_id, o.recipient_name, o.recipient_email,
o.recipient_title, o.recipient_company, o.recipient_notes, o.subject, o.body, o.footer, o.version,
o.created_at, o.updated_at, coalesce(nullif(a.display_name,''), a.email, '') AS created_by_name, o.plan_id,
o.design_id, o.artifact_id, o.recipient_linkedin, o.recipient_reddit, o.send_channel, o.queued_at, o.sent_at, o.sent_via,
coalesce((SELECT d.name FROM outreach_design d WHERE d.design_id=o.design_id AND d.account_id=o.account_id),
         (SELECT p.source FROM plan p WHERE p.plan_id=o.plan_id AND p.account_id=o.account_id AND p.outreach_custom)) AS campaign"#;

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct OutreachVersionRow {
    pub version: i32,
    pub subject: String,
    pub body: String,
    pub source: String,
    pub feedback: String,
    pub model: String,
    pub created_at: DateTime<Utc>,
}

/// Who a draft is to. Everything but the name may be empty.
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct Recipient {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub notes: String,
    /// Their LinkedIn profile URL, when the record had one. Not part of the
    /// prompt; it is where "Open in LinkedIn" goes.
    #[serde(default)]
    pub linkedin: String,
}

// ---------------------------------------------------------------------------
// The built-in CRM (the `crm` module): contacts and their activity log.
// Not the CRM *integrations* below, which push results to someone else's CRM.
// ---------------------------------------------------------------------------

/// One stage a workspace's contacts can be at. `id` is what `contact.stage`
/// holds and never changes once made, so renaming a stage keeps its people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactStage {
    #[serde(default)]
    pub id: String,
    pub label: String,
    /// The badge's colour: one of [`STAGE_TONES`].
    #[serde(default)]
    pub tone: String,
}

/// Badge colours a stage can take: the app's own badge kinds ('' = plain).
pub const STAGE_TONES: &[&str] = &["", "info", "warn", "ok", "bad"];
/// Most stages a workspace can have: past this it is not a pipeline any more.
pub const CONTACT_STAGES_MAX: usize = 12;

/// The stages a workspace starts with, in pipeline order.
pub fn default_contact_stages() -> Vec<ContactStage> {
    [("lead", "Lead", ""), ("contacted", "Contacted", "info"), ("qualified", "Qualified", "warn"), ("customer", "Customer", "ok"), ("lost", "Not a fit", "bad")]
        .iter()
        .map(|(id, label, tone)| ContactStage { id: id.to_string(), label: label.to_string(), tone: tone.to_string() })
        .collect()
}

/// A workspace's stages: its own when it set them, else the standard five.
/// Anything unreadable is the standard five too, never an empty pipeline.
pub async fn contact_stages(db: &Db, account_id: i64) -> Vec<ContactStage> {
    let raw: String = sqlx::query_scalar(r#"SELECT contact_stages FROM account WHERE account_id=$1"#)
        .bind(account_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    match serde_json::from_str::<Vec<ContactStage>>(&raw) {
        Ok(v) if !v.is_empty() => v,
        _ => default_contact_stages(),
    }
}

/// The list a person sent, made safe to keep: names trimmed and bounded, one
/// of each, a known colour, and an id for every stage. A stage keeps its id
/// only when the workspace already has it (`current`); a new one gets an id
/// from its name. Err says what to fix.
pub fn clean_contact_stages(wanted: &[ContactStage], current: &[ContactStage]) -> std::result::Result<Vec<ContactStage>, &'static str> {
    if wanted.len() > CONTACT_STAGES_MAX {
        return Err("that is more stages than a pipeline can hold: keep it to twelve");
    }
    let mut out: Vec<ContactStage> = Vec::new();
    for w in wanted {
        let label: String = w.label.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect();
        if label.is_empty() {
            return Err("give every stage a name");
        }
        if out.iter().any(|s| s.label.to_lowercase() == label.to_lowercase()) {
            return Err("two stages have the same name");
        }
        let tone = if STAGE_TONES.contains(&w.tone.as_str()) { w.tone.clone() } else { String::new() };
        let kept = current.iter().any(|c| c.id == w.id) && !out.iter().any(|s| s.id == w.id);
        out.push(ContactStage { id: if kept { w.id.clone() } else { String::new() }, label, tone });
    }
    if out.is_empty() {
        return Err("keep at least one stage");
    }
    // Ids for the new ones, after every kept id is known, so a new "Lead"
    // never takes the id of a stage that was only renamed.
    for i in 0..out.len() {
        if !out[i].id.is_empty() {
            continue;
        }
        let slug: String = out[i].label.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).take(12).collect();
        let slug = if slug.is_empty() { "stage".to_string() } else { slug };
        let mut id = slug.clone();
        let mut n = 2;
        while out.iter().any(|s| s.id == id) || current.iter().any(|c| c.id == id) {
            id = format!("{slug}{n}");
            n += 1;
        }
        out[i].id = id;
    }
    Ok(out)
}

/// Save a workspace's stages (already through [`clean_contact_stages`]).
/// Contacts at a stage that is no longer there move to the first one, in the
/// same transaction: nobody is ever left at a stage the page cannot show.
/// Returns how many moved.
pub async fn set_contact_stages(db: &Db, account_id: i64, stages: &[ContactStage]) -> Result<u64> {
    let Some(first) = stages.first() else { bail!("keep at least one stage") };
    let ids: Vec<String> = stages.iter().map(|s| s.id.clone()).collect();
    let mut tx = db.begin().await?;
    sqlx::query(r#"UPDATE account SET contact_stages=$2 WHERE account_id=$1"#)
        .bind(account_id)
        .bind(serde_json::to_string(stages)?)
        .execute(&mut *tx)
        .await?;
    let moved = sqlx::query(r#"UPDATE contact SET stage=$2, updated_at=now() WHERE account_id=$1 AND NOT (stage = ANY($3))"#)
        .bind(account_id)
        .bind(&first.id)
        .bind(&ids)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok(moved)
}

/// What can be logged against a contact: (id, label).
pub const ACTIVITY_KINDS: &[(&str, &str)] =
    &[("note", "Note"), ("email", "Email"), ("call", "Call"), ("meeting", "Meeting"), ("linkedin", "LinkedIn"), ("reddit", "Reddit")];

#[derive(Debug, Clone, Serialize)]
pub struct ContactRow {
    pub contact_id: i64,
    pub name: String,
    pub email: String,
    pub phone: String,
    pub title: String,
    pub company: String,
    pub website: String,
    pub linkedin: String,
    pub location: String,
    pub notes: String,
    pub stage: String,
    pub follow_up_on: Option<chrono::NaiveDate>,
    pub last_touch_at: Option<DateTime<Utc>>,
    pub source_kind: String,
    pub source_id: Option<i64>,
    pub plan_id: Option<i64>,
    pub source_plan: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const CONTACT_COLS: &str = "contact_id, name, email, phone, title, company, website, linkedin, location, notes, stage, follow_up_on, \
     last_touch_at, source_kind, source_id, plan_id, source_plan, created_at, updated_at";

fn contact_from(r: &sqlx::postgres::PgRow) -> ContactRow {
    ContactRow {
        contact_id: r.get("contact_id"),
        name: r.get("name"),
        email: r.get("email"),
        phone: r.get("phone"),
        title: r.get("title"),
        company: r.get("company"),
        website: r.get("website"),
        linkedin: r.get("linkedin"),
        location: r.get("location"),
        notes: r.get("notes"),
        stage: r.get("stage"),
        follow_up_on: r.get("follow_up_on"),
        last_touch_at: r.get("last_touch_at"),
        source_kind: r.get("source_kind"),
        source_id: r.get("source_id"),
        plan_id: r.get("plan_id"),
        source_plan: r.get("source_plan"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    }
}

/// The editable part of a contact, as a person types it. Bounded and trimmed
/// by [`ContactFields::clean`] before it is written.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ContactFields {
    pub name: String,
    pub email: String,
    pub phone: String,
    pub title: String,
    pub company: String,
    pub website: String,
    pub linkedin: String,
    pub location: String,
    pub notes: String,
    pub stage: String,
    pub follow_up_on: Option<chrono::NaiveDate>,
}

fn bounded(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

impl ContactFields {
    /// Trimmed, bounded, an unknown stage read as the workspace's first.
    /// Err when there is nothing to call the contact by.
    pub fn clean(&self, stages: &[ContactStage]) -> std::result::Result<ContactFields, &'static str> {
        let c = ContactFields {
            name: bounded(&self.name, 255),
            email: bounded(&self.email, 320).to_lowercase(),
            phone: bounded(&self.phone, 100),
            title: bounded(&self.title, 255),
            company: bounded(&self.company, 255),
            website: bounded(&self.website, 2000),
            linkedin: bounded(&self.linkedin, 2000),
            location: bounded(&self.location, 255),
            notes: bounded(&self.notes, 20_000),
            stage: if stages.iter().any(|s| s.id == self.stage) {
                self.stage.clone()
            } else {
                stages.first().map(|s| s.id.clone()).unwrap_or_else(|| "lead".into())
            },
            follow_up_on: self.follow_up_on,
        };
        if c.name.is_empty() && c.company.is_empty() && c.email.is_empty() {
            return Err("give the contact a name, a company or an email");
        }
        Ok(c)
    }
}

/// A workspace's contacts, newest change first. `q` matches name, company,
/// email or title; `stage` narrows to one stage.
pub async fn list_contacts(db: &Db, account_id: i64, q: &str, stage: &str, limit: i64) -> Result<Vec<ContactRow>> {
    let like = format!("%{}%", q.trim().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let rows = sqlx::query(&format!(
        r#"SELECT {CONTACT_COLS} FROM contact
           WHERE account_id=$1 AND ($2 = '%%' OR name ILIKE $2 OR company ILIKE $2 OR email ILIKE $2 OR title ILIKE $2)
             AND ($3 = '' OR stage = $3)
           ORDER BY updated_at DESC LIMIT $4"#
    ))
    .bind(account_id)
    .bind(&like)
    .bind(stage)
    .bind(limit.clamp(1, 5000))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(contact_from).collect())
}

/// How many contacts each stage holds, for the list's filter.
pub async fn contact_stage_counts(db: &Db, account_id: i64) -> Result<HashMap<String, i64>> {
    let rows = sqlx::query(r#"SELECT stage, count(*) AS n FROM contact WHERE account_id=$1 GROUP BY stage"#).bind(account_id).fetch_all(db).await?;
    Ok(rows.iter().map(|r| (r.get::<String, _>("stage"), r.get::<i64, _>("n"))).collect())
}

pub async fn get_contact(db: &Db, account_id: i64, contact_id: i64) -> Result<Option<ContactRow>> {
    let row = sqlx::query(&format!("SELECT {CONTACT_COLS} FROM contact WHERE account_id=$1 AND contact_id=$2"))
        .bind(account_id)
        .bind(contact_id)
        .fetch_optional(db)
        .await?;
    Ok(row.as_ref().map(contact_from))
}

/// A contact typed in by hand. `f` must already be [`ContactFields::clean`].
pub async fn create_contact(db: &Db, account_id: i64, by: i64, f: &ContactFields) -> Result<i64> {
    Ok(sqlx::query_scalar(
        r#"INSERT INTO contact (account_id, name, email, phone, title, company, website, linkedin, location, notes, stage, follow_up_on, created_by)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) RETURNING contact_id"#,
    )
    .bind(account_id)
    .bind(&f.name)
    .bind(&f.email)
    .bind(&f.phone)
    .bind(&f.title)
    .bind(&f.company)
    .bind(&f.website)
    .bind(&f.linkedin)
    .bind(&f.location)
    .bind(&f.notes)
    .bind(&f.stage)
    .bind(f.follow_up_on)
    .bind(by)
    .fetch_one(db)
    .await?)
}

/// Replace a contact's editable fields. False when it is not this workspace's.
pub async fn update_contact(db: &Db, account_id: i64, contact_id: i64, f: &ContactFields) -> Result<bool> {
    Ok(sqlx::query(
        r#"UPDATE contact SET name=$3, email=$4, phone=$5, title=$6, company=$7, website=$8, linkedin=$9, location=$10,
                  notes=$11, stage=$12, follow_up_on=$13, updated_at=now()
           WHERE account_id=$1 AND contact_id=$2"#,
    )
    .bind(account_id)
    .bind(contact_id)
    .bind(&f.name)
    .bind(&f.email)
    .bind(&f.phone)
    .bind(&f.title)
    .bind(&f.company)
    .bind(&f.website)
    .bind(&f.linkedin)
    .bind(&f.location)
    .bind(&f.notes)
    .bind(&f.stage)
    .bind(f.follow_up_on)
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

/// Move a contact to another stage (the list's quick change). The caller has
/// checked `stage` against the workspace's own.
pub async fn set_contact_stage(db: &Db, account_id: i64, contact_id: i64, stage: &str) -> Result<bool> {
    Ok(sqlx::query(r#"UPDATE contact SET stage=$3, updated_at=now() WHERE account_id=$1 AND contact_id=$2"#)
        .bind(account_id)
        .bind(contact_id)
        .bind(stage)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

pub async fn delete_contact(db: &Db, account_id: i64, contact_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"DELETE FROM contact WHERE account_id=$1 AND contact_id=$2"#)
        .bind(account_id)
        .bind(contact_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

/// What importing one result came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactImport {
    /// A new contact.
    Created(i64),
    /// Someone already here with the same email: their blank fields were
    /// filled from the result, nothing else changed.
    Linked(i64),
    /// This very result was imported before.
    Already(i64),
}

impl ContactImport {
    pub fn contact_id(self) -> i64 {
        match self {
            ContactImport::Created(id) | ContactImport::Linked(id) | ContactImport::Already(id) => id,
        }
    }
}

/// Bring one search result in as a contact: once per result (the source
/// pair), and onto an existing contact when the email matches.
pub async fn import_contact(
    db: &Db,
    account_id: i64,
    by: i64,
    source: (&str, i64),
    plan: (i64, &str),
    f: &ContactFields,
) -> Result<ContactImport> {
    let (kind, source_id) = source;
    let mut tx = db.begin().await?;
    if let Some(id) = sqlx::query_scalar::<_, i64>(r#"SELECT contact_id FROM contact WHERE account_id=$1 AND source_kind=$2 AND source_id=$3"#)
        .bind(account_id)
        .bind(kind)
        .bind(source_id)
        .fetch_optional(&mut *tx)
        .await?
    {
        return Ok(ContactImport::Already(id));
    }
    if !f.email.is_empty() {
        let same: Option<i64> = sqlx::query_scalar(
            r#"SELECT contact_id FROM contact WHERE account_id=$1 AND lower(email)=lower($2) ORDER BY contact_id LIMIT 1 FOR UPDATE"#,
        )
        .bind(account_id)
        .bind(&f.email)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(id) = same {
            sqlx::query(
                r#"UPDATE contact SET
                     name=CASE WHEN name='' THEN $3 ELSE name END, phone=CASE WHEN phone='' THEN $4 ELSE phone END,
                     title=CASE WHEN title='' THEN $5 ELSE title END, company=CASE WHEN company='' THEN $6 ELSE company END,
                     website=CASE WHEN website='' THEN $7 ELSE website END, linkedin=CASE WHEN linkedin='' THEN $8 ELSE linkedin END,
                     location=CASE WHEN location='' THEN $9 ELSE location END, updated_at=now()
                   WHERE account_id=$1 AND contact_id=$2"#,
            )
            .bind(account_id)
            .bind(id)
            .bind(&f.name)
            .bind(&f.phone)
            .bind(&f.title)
            .bind(&f.company)
            .bind(&f.website)
            .bind(&f.linkedin)
            .bind(&f.location)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(ContactImport::Linked(id));
        }
    }
    let id: Option<i64> = sqlx::query_scalar(
        r#"INSERT INTO contact (account_id, name, email, phone, title, company, website, linkedin, location, notes, stage,
                                source_kind, source_id, plan_id, source_plan, created_by)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$16,$11,$12,$13,$14,$15)
           ON CONFLICT DO NOTHING RETURNING contact_id"#,
    )
    .bind(account_id)
    .bind(&f.name)
    .bind(&f.email)
    .bind(&f.phone)
    .bind(&f.title)
    .bind(&f.company)
    .bind(&f.website)
    .bind(&f.linkedin)
    .bind(&f.location)
    .bind(&f.notes)
    .bind(kind)
    .bind(source_id)
    .bind(plan.0)
    .bind(bounded(plan.1, 255))
    .bind(by)
    .bind(&f.stage)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    match id {
        Some(id) => Ok(ContactImport::Created(id)),
        // Imported by someone else a moment ago.
        None => {
            let id = sqlx::query_scalar(r#"SELECT contact_id FROM contact WHERE account_id=$1 AND source_kind=$2 AND source_id=$3"#)
                .bind(account_id)
                .bind(kind)
                .bind(source_id)
                .fetch_one(db)
                .await?;
            Ok(ContactImport::Already(id))
        }
    }
}

/// Which of these results are already contacts: (kind, id) → contact_id, for
/// the results pages' "In CRM" link.
pub async fn contacts_for_sources(db: &Db, account_id: i64, kind: &str, ids: &[i64]) -> Result<HashMap<i64, i64>> {
    let rows = sqlx::query(r#"SELECT source_id, contact_id FROM contact WHERE account_id=$1 AND source_kind=$2 AND source_id = ANY($3)"#)
        .bind(account_id)
        .bind(kind)
        .bind(ids)
        .fetch_all(db)
        .await?;
    Ok(rows.iter().map(|r| (r.get::<i64, _>("source_id"), r.get::<i64, _>("contact_id"))).collect())
}

/// The contact with this email, if any — how a result that was matched
/// rather than imported is still known to be in the CRM.
pub async fn contact_by_email(db: &Db, account_id: i64, email: &str) -> Result<Option<i64>> {
    if email.trim().is_empty() {
        return Ok(None);
    }
    Ok(sqlx::query_scalar(r#"SELECT contact_id FROM contact WHERE account_id=$1 AND lower(email)=lower($2) ORDER BY contact_id LIMIT 1"#)
        .bind(account_id)
        .bind(email.trim())
        .fetch_optional(db)
        .await?)
}

#[derive(Debug, Clone, Serialize)]
pub struct ContactActivity {
    pub activity_id: i64,
    pub kind: String,
    pub body: String,
    pub occurred_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    /// Who logged it, for the timeline ("" when they have since gone).
    pub created_by_name: String,
}

pub async fn list_contact_activity(db: &Db, account_id: i64, contact_id: i64) -> Result<Vec<ContactActivity>> {
    let rows = sqlx::query(
        r#"SELECT a.activity_id, a.kind, a.body, a.occurred_at, a.created_at,
                  coalesce(nullif(u.display_name,''), u.email, '') AS who
           FROM contact_activity a LEFT JOIN account u ON u.account_id=a.created_by
           WHERE a.account_id=$1 AND a.contact_id=$2
           ORDER BY a.occurred_at DESC, a.activity_id DESC LIMIT 500"#,
    )
    .bind(account_id)
    .bind(contact_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| ContactActivity {
            activity_id: r.get("activity_id"),
            kind: r.get("kind"),
            body: r.get("body"),
            occurred_at: r.get("occurred_at"),
            created_at: r.get("created_at"),
            created_by_name: r.get("who"),
        })
        .collect())
}

/// Keep a contact's `last_touch_at` the newest activity's time.
async fn touch_contact(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, account_id: i64, contact_id: i64) -> Result<()> {
    sqlx::query(
        r#"UPDATE contact SET updated_at=now(),
                  last_touch_at=(SELECT max(occurred_at) FROM contact_activity WHERE account_id=$1 AND contact_id=$2)
           WHERE account_id=$1 AND contact_id=$2"#,
    )
    .bind(account_id)
    .bind(contact_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Log something that happened with a contact. None when the contact is not
/// this workspace's.
pub async fn add_contact_activity(
    db: &Db,
    account_id: i64,
    contact_id: i64,
    by: i64,
    kind: &str,
    body: &str,
    occurred_at: DateTime<Utc>,
) -> Result<Option<i64>> {
    if !ACTIVITY_KINDS.iter().any(|(id, _)| *id == kind) {
        bail!("unknown activity kind");
    }
    let mut tx = db.begin().await?;
    let id: Option<i64> = sqlx::query_scalar(
        r#"INSERT INTO contact_activity (account_id, contact_id, kind, body, occurred_at, created_by)
           SELECT $1, contact_id, $3, $4, $5, $6 FROM contact WHERE account_id=$1 AND contact_id=$2
           RETURNING activity_id"#,
    )
    .bind(account_id)
    .bind(contact_id)
    .bind(kind)
    .bind(bounded(body, 20_000))
    .bind(occurred_at)
    .bind(by)
    .fetch_optional(&mut *tx)
    .await?;
    if id.is_some() {
        touch_contact(&mut tx, account_id, contact_id).await?;
    }
    tx.commit().await?;
    Ok(id)
}

pub async fn delete_contact_activity(db: &Db, account_id: i64, contact_id: i64, activity_id: i64) -> Result<bool> {
    let mut tx = db.begin().await?;
    let gone = sqlx::query(r#"DELETE FROM contact_activity WHERE account_id=$1 AND contact_id=$2 AND activity_id=$3"#)
        .bind(account_id)
        .bind(contact_id)
        .bind(activity_id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        > 0;
    if gone {
        touch_contact(&mut tx, account_id, contact_id).await?;
    }
    tx.commit().await?;
    Ok(gone)
}

// ---------------------------------------------------------------------------
// CRM connections, the plans that push to them, and the push ledger
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct CrmConnection {
    pub connection_id: i64,
    #[serde(skip)]
    pub account_id: i64,
    pub provider: String,
    pub label: String,
    /// Sealed. Never serialised.
    #[serde(skip)]
    pub credential: String,
    #[serde(skip)]
    pub settings_json: String,
    pub created_at: DateTime<Utc>,
    pub paused: bool,
    pub last_error: String,
    pub last_ok_at: Option<DateTime<Utc>>,
}

const CRM_COLS: &str = "connection_id, account_id, provider, label, credential, settings_json, created_at, paused, last_error, last_ok_at";

fn crm_from(r: &sqlx::postgres::PgRow) -> CrmConnection {
    CrmConnection {
        connection_id: r.get("connection_id"),
        account_id: r.get("account_id"),
        provider: r.get("provider"),
        label: r.get("label"),
        credential: r.get("credential"),
        settings_json: r.get("settings_json"),
        created_at: r.get("created_at"),
        paused: r.get("paused"),
        last_error: r.get("last_error"),
        last_ok_at: r.get("last_ok_at"),
    }
}

pub async fn list_crm_connections(db: &Db, account_id: i64) -> Result<Vec<CrmConnection>> {
    let rows = sqlx::query(&format!("SELECT {CRM_COLS} FROM crm_connection WHERE account_id=$1 ORDER BY connection_id"))
        .bind(account_id)
        .fetch_all(db)
        .await?;
    Ok(rows.iter().map(crm_from).collect())
}

pub async fn get_crm_connection(db: &Db, account_id: i64, connection_id: i64) -> Result<Option<CrmConnection>> {
    let row = sqlx::query(&format!("SELECT {CRM_COLS} FROM crm_connection WHERE account_id=$1 AND connection_id=$2"))
        .bind(account_id)
        .bind(connection_id)
        .fetch_optional(db)
        .await?;
    Ok(row.as_ref().map(crm_from))
}

pub async fn create_crm_connection(db: &Db, account_id: i64, provider: &str, label: &str, sealed: &str, settings_json: &str, by: i64) -> Result<i64> {
    Ok(sqlx::query_scalar(
        r#"INSERT INTO crm_connection (account_id, provider, label, credential, settings_json, created_by, last_ok_at)
           VALUES ($1,$2,$3,$4,$5,$6,now()) RETURNING connection_id"#,
    )
    .bind(account_id)
    .bind(provider)
    .bind(label)
    .bind(sealed)
    .bind(settings_json)
    .bind(by)
    .fetch_one(db)
    .await?)
}

/// Replace a connection's credential (a reconnect): unpauses it.
pub async fn reconnect_crm(db: &Db, account_id: i64, connection_id: i64, label: &str, sealed: &str, settings_json: &str) -> Result<bool> {
    Ok(sqlx::query(
        r#"UPDATE crm_connection SET label=$3, credential=$4, settings_json=$5, paused=false, last_error='', last_ok_at=now()
           WHERE account_id=$1 AND connection_id=$2"#,
    )
    .bind(account_id)
    .bind(connection_id)
    .bind(label)
    .bind(sealed)
    .bind(settings_json)
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

pub async fn set_crm_settings(db: &Db, account_id: i64, connection_id: i64, settings_json: &str) -> Result<bool> {
    Ok(sqlx::query(r#"UPDATE crm_connection SET settings_json=$3 WHERE account_id=$1 AND connection_id=$2"#)
        .bind(account_id)
        .bind(connection_id)
        .bind(settings_json)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

pub async fn delete_crm_connection(db: &Db, account_id: i64, connection_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"DELETE FROM crm_connection WHERE account_id=$1 AND connection_id=$2"#)
        .bind(account_id)
        .bind(connection_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

/// How the connection is doing: refused credentials pause it.
pub async fn note_crm_connection(db: &Db, account_id: i64, connection_id: i64, paused: bool, err: &str) -> Result<()> {
    sqlx::query(
        r#"UPDATE crm_connection SET paused=$3, last_error=$4, last_ok_at = CASE WHEN $4 = '' THEN now() ELSE last_ok_at END
           WHERE account_id=$1 AND connection_id=$2"#,
    )
    .bind(account_id)
    .bind(connection_id)
    .bind(paused)
    .bind(err.chars().take(300).collect::<String>())
    .execute(db)
    .await?;
    Ok(())
}

/// A plan's link to one connection, with what it has pushed so far.
#[derive(Debug, Clone, Serialize)]
pub struct PlanCrm {
    pub connection_id: i64,
    pub enabled: bool,
    pub since: DateTime<Utc>,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_error: String,
    pub created: i64,
    pub matched: i64,
    pub failed: i64,
}

pub async fn get_plan_crm(db: &Db, account_id: i64, plan_id: i64) -> Result<Vec<PlanCrm>> {
    let rows = sqlx::query(
        r#"SELECT l.connection_id, l.enabled, l.since, l.last_sync_at, l.last_error,
                  (SELECT count(*) FROM crm_push c WHERE c.plan_id=l.plan_id AND c.connection_id=l.connection_id AND c.status='created') AS created,
                  (SELECT count(*) FROM crm_push c WHERE c.plan_id=l.plan_id AND c.connection_id=l.connection_id AND c.status='matched') AS matched,
                  (SELECT count(*) FROM crm_push c WHERE c.plan_id=l.plan_id AND c.connection_id=l.connection_id AND c.status='failed') AS failed
           FROM plan_crm l WHERE l.account_id=$1 AND l.plan_id=$2 ORDER BY l.connection_id"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| PlanCrm {
            connection_id: r.get("connection_id"),
            enabled: r.get("enabled"),
            since: r.get("since"),
            last_sync_at: r.get("last_sync_at"),
            last_error: r.get("last_error"),
            created: r.get("created"),
            matched: r.get("matched"),
            failed: r.get("failed"),
        })
        .collect())
}

/// Turn a plan's push to a connection on or off. Turning it on for the first
/// time starts from now, or from the beginning with `backfill`; turning it on
/// again with `backfill` also reaches back. The connection must be this
/// workspace's.
pub async fn set_plan_crm(db: &Db, account_id: i64, plan_id: i64, connection_id: i64, enabled: bool, backfill: bool) -> Result<bool> {
    if get_crm_connection(db, account_id, connection_id).await?.is_none() || get_plan(db, account_id, plan_id).await?.is_none() {
        return Ok(false);
    }
    sqlx::query(
        r#"INSERT INTO plan_crm (plan_id, connection_id, account_id, enabled, since)
           VALUES ($1,$2,$3,$4, CASE WHEN $5 THEN 'epoch'::timestamptz ELSE now() END)
           ON CONFLICT (plan_id, connection_id) DO UPDATE SET enabled=excluded.enabled,
             since = CASE WHEN $5 THEN 'epoch'::timestamptz ELSE plan_crm.since END, last_error=''"#,
    )
    .bind(plan_id)
    .bind(connection_id)
    .bind(account_id)
    .bind(enabled)
    .bind(backfill)
    .execute(db)
    .await?;
    Ok(true)
}

/// Plan links with work to do, claimed so one pass at a time works each.
/// Returns (account_id, plan_id, connection_id, since).
pub async fn claim_crm_links(db: &Db, lease_secs: i64, gap_secs: i64, limit: i64) -> Result<Vec<(i64, i64, i64, DateTime<Utc>)>> {
    Ok(sqlx::query_as(
        r#"UPDATE plan_crm l SET sync_started_at=now()
           FROM crm_connection c
           WHERE c.connection_id=l.connection_id AND (l.plan_id, l.connection_id) IN (
               SELECT l2.plan_id, l2.connection_id FROM plan_crm l2 JOIN crm_connection c2 ON c2.connection_id=l2.connection_id
               WHERE l2.enabled AND NOT c2.paused
                 AND (l2.sync_started_at IS NULL OR l2.sync_started_at < now() - make_interval(secs => $1::double precision))
                 AND (l2.last_sync_at IS NULL OR l2.last_sync_at < now() - make_interval(secs => $2::double precision))
               ORDER BY l2.last_sync_at NULLS FIRST LIMIT $3
               FOR UPDATE OF l2 SKIP LOCKED)
           RETURNING l.account_id, l.plan_id, l.connection_id, l.since"#,
    )
    .bind(lease_secs as f64)
    .bind(gap_secs as f64)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// A pass over a link is done ("" = no link-level problem).
pub async fn finish_crm_link(db: &Db, account_id: i64, plan_id: i64, connection_id: i64, err: &str) -> Result<()> {
    sqlx::query(
        r#"UPDATE plan_crm SET sync_started_at=NULL, last_sync_at=now(), last_error=$4
           WHERE account_id=$1 AND plan_id=$2 AND connection_id=$3"#,
    )
    .bind(account_id)
    .bind(plan_id)
    .bind(connection_id)
    .bind(err.chars().take(300).collect::<String>())
    .execute(db)
    .await?;
    Ok(())
}

/// Ask for a link to be worked at the next pass, not after the usual gap.
pub async fn hurry_crm_link(db: &Db, account_id: i64, plan_id: i64) -> Result<()> {
    sqlx::query(r#"UPDATE plan_crm SET last_sync_at=NULL WHERE account_id=$1 AND plan_id=$2"#)
        .bind(account_id)
        .bind(plan_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Rows of a plan still owed to a connection: first seen since `since`, and
/// not in the ledger — or in it as failed, fewer than three times, and not in
/// the last ten minutes. Oldest first.
const CRM_PENDING: &str = r#"(cp.push_id IS NULL OR (cp.status='failed' AND cp.attempts < 3 AND cp.updated_at < now() - interval '10 minutes'))"#;

pub async fn crm_pending_prospects(db: &Db, account_id: i64, plan_id: i64, connection_id: i64, since: DateTime<Utc>, limit: i64) -> Result<Vec<ProspectRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {PROSPECT_COLS} FROM prospect pr JOIN plan p ON p.plan_id = pr.plan_id
           LEFT JOIN crm_push cp ON cp.connection_id=$3 AND cp.row_kind='prospect' AND cp.row_id=pr.prospect_id
           WHERE pr.account_id=$1 AND pr.plan_id=$2 AND pr.first_seen_utc >= $4 AND {CRM_PENDING}
           ORDER BY pr.prospect_id LIMIT $5"#
    ))
    .bind(account_id)
    .bind(plan_id)
    .bind(connection_id)
    .bind(since)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(ProspectRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

pub async fn crm_pending_artifacts(db: &Db, account_id: i64, plan_id: i64, connection_id: i64, since: DateTime<Utc>, limit: i64) -> Result<Vec<ArtifactRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {ARTIFACT_COLS} FROM artifact a JOIN plan p ON p.plan_id = a.plan_id
           LEFT JOIN crm_push cp ON cp.connection_id=$3 AND cp.row_kind='artifact' AND cp.row_id=a.artifact_id
           WHERE a.account_id=$1 AND a.plan_id=$2 AND a.first_seen_utc >= $4 AND {CRM_PENDING}
           ORDER BY a.artifact_id LIMIT $5"#
    ))
    .bind(account_id)
    .bind(plan_id)
    .bind(connection_id)
    .bind(since)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(ArtifactRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

/// Write a row's outcome to the ledger: once per row per connection, a
/// failure counted towards its retries.
#[allow(clippy::too_many_arguments)]
pub async fn record_crm_push(
    db: &Db,
    account_id: i64,
    connection_id: i64,
    plan_id: i64,
    row_kind: &str,
    row_id: i64,
    status: &str,
    ids: (&str, &str, &str),
    error: &str,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO crm_push (account_id, connection_id, plan_id, row_kind, row_id, status, external_person_id, external_org_id, external_lead_id, error)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
           ON CONFLICT (connection_id, row_kind, row_id) DO UPDATE SET status=excluded.status,
             external_person_id=excluded.external_person_id, external_org_id=excluded.external_org_id,
             external_lead_id=excluded.external_lead_id, error=excluded.error,
             attempts=crm_push.attempts + 1, updated_at=now()"#,
    )
    .bind(account_id)
    .bind(connection_id)
    .bind(plan_id)
    .bind(row_kind)
    .bind(row_id)
    .bind(status)
    .bind(ids.0)
    .bind(ids.1)
    .bind(ids.2)
    .bind(error.chars().take(300).collect::<String>())
    .execute(db)
    .await?;
    Ok(())
}

/// One version of a draft's text and what produced it.
pub struct OutreachText<'a> {
    pub subject: &'a str,
    pub body: &'a str,
    /// draft | revise | edit | restore
    pub source: &'a str,
    pub feedback: &'a str,
    pub model: &'a str,
    pub usage: TokenUsage,
}

/// A new draft and its first version, together or not at all.
pub async fn create_outreach(
    db: &Db,
    account_id: i64,
    by: i64,
    prospect_id: Option<i64>,
    artifact_id: Option<i64>,
    campaign: Option<&Campaign>,
    to: &Recipient,
    footer: &str,
    text: &OutreachText<'_>,
) -> Result<OutreachRow> {
    let mut tx = db.begin().await?;
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO outreach (account_id, created_by, prospect_id, recipient_name, recipient_email, recipient_title,
                                 recipient_company, recipient_notes, subject, body, footer, plan_id, design_id, artifact_id, recipient_linkedin)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15) RETURNING outreach_id"#,
    )
    .bind(account_id)
    .bind(by)
    .bind(prospect_id)
    .bind(&to.name)
    .bind(&to.email)
    .bind(&to.title)
    .bind(&to.company)
    .bind(&to.notes)
    .bind(text.subject)
    .bind(text.body)
    .bind(footer)
    .bind(campaign.and_then(|c| c.plan_id))
    .bind(campaign.and_then(|c| c.design_id))
    .bind(artifact_id)
    .bind(&to.linkedin)
    .fetch_one(&mut *tx)
    .await?;
    insert_outreach_version(&mut tx, account_id, id, 1, by, text).await?;
    tx.commit().await?;
    get_outreach(db, account_id, id).await?.ok_or_else(|| anyhow!("outreach vanished"))
}

async fn insert_outreach_version(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: i64,
    outreach_id: i64,
    version: i32,
    by: i64,
    text: &OutreachText<'_>,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO outreach_version (outreach_id, account_id, version, subject, body, source, feedback, model,
                                         input_tokens, output_tokens, created_by)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)"#,
    )
    .bind(outreach_id)
    .bind(account_id)
    .bind(version)
    .bind(text.subject)
    .bind(text.body)
    .bind(text.source)
    .bind(text.feedback)
    .bind(text.model)
    .bind(text.usage.input.min(i32::MAX as i64) as i32)
    .bind(text.usage.output.min(i32::MAX as i64) as i32)
    .bind(by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Make `text` the draft's current version, keeping the old one in history.
pub async fn add_outreach_version(db: &Db, account_id: i64, outreach_id: i64, by: i64, text: &OutreachText<'_>) -> Result<Option<OutreachRow>> {
    let mut tx = db.begin().await?;
    let version: Option<i32> = sqlx::query_scalar(
        r#"UPDATE outreach SET subject=$3, body=$4, version=version+1, updated_at=now()
           WHERE account_id=$1 AND outreach_id=$2 RETURNING version"#,
    )
    .bind(account_id)
    .bind(outreach_id)
    .bind(text.subject)
    .bind(text.body)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(version) = version else { return Ok(None) };
    insert_outreach_version(&mut tx, account_id, outreach_id, version, by, text).await?;
    tx.commit().await?;
    get_outreach(db, account_id, outreach_id).await
}

pub async fn get_outreach(db: &Db, account_id: i64, outreach_id: i64) -> Result<Option<OutreachRow>> {
    let row = sqlx::query(&format!(
        r#"SELECT {OUTREACH_COLS} FROM outreach o LEFT JOIN account a ON a.account_id=o.created_by
           WHERE o.account_id=$1 AND o.outreach_id=$2"#
    ))
    .bind(account_id)
    .bind(outreach_id)
    .fetch_optional(db)
    .await?;
    Ok(row.as_ref().map(OutreachRow::from_row).transpose()?)
}

pub async fn list_outreach(db: &Db, account_id: i64, limit: i64) -> Result<Vec<OutreachRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {OUTREACH_COLS} FROM outreach o LEFT JOIN account a ON a.account_id=o.created_by
           WHERE o.account_id=$1 ORDER BY o.updated_at DESC LIMIT $2"#
    ))
    .bind(account_id)
    .bind(limit.clamp(1, 1000))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(OutreachRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

// ---------------------------------------------------------------------------
// Chats with the model (`crate::chat`, `web/chat.rs`)
// ---------------------------------------------------------------------------

/// One person looked up with the email finder (`email_guess`).
#[derive(Debug, Clone, Serialize)]
pub struct EmailGuessRow {
    pub email_guess_id: i64,
    pub name: String,
    pub website: String,
    pub email: String,
    pub confidence: String,
    pub pattern: String,
    pub source: String,
    pub reason: String,
    pub checks: i32,
    /// What was tried and what the site published (`web/emailfinder.rs`).
    pub detail: serde_json::Value,
    pub created_by_name: String,
    pub created_at: DateTime<Utc>,
}

const EMAIL_GUESS_COLS: &str = "g.email_guess_id, g.name, g.website, g.email, g.confidence, g.pattern, g.source, g.reason, g.checks, g.detail_json, COALESCE(NULLIF(a.display_name,''), a.email, ''), g.created_at";

fn email_guess_from(r: &sqlx::postgres::PgRow) -> EmailGuessRow {
    EmailGuessRow {
        email_guess_id: r.get(0),
        name: r.get(1),
        website: r.get(2),
        email: r.get(3),
        confidence: r.get(4),
        pattern: r.get(5),
        source: r.get(6),
        reason: r.get(7),
        checks: r.get(8),
        detail: serde_json::from_str(r.get::<&str, _>(9)).unwrap_or(serde_json::Value::Null),
        created_by_name: r.get(10),
        created_at: r.get(11),
    }
}

/// What a lookup came to, to be recorded.
pub struct NewEmailGuess<'a> {
    pub name: &'a str,
    pub website: &'a str,
    pub email: &'a str,
    pub confidence: &'a str,
    pub pattern: &'a str,
    pub source: &'a str,
    pub reason: &'a str,
    pub checks: i64,
    pub detail: &'a serde_json::Value,
}

pub async fn add_email_guess(db: &Db, account_id: i64, person_id: i64, g: &NewEmailGuess<'_>) -> Result<EmailGuessRow> {
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO email_guess (account_id, created_by, name, website, email, confidence, pattern, source, reason, checks, detail_json)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING email_guess_id"#,
    )
    .bind(account_id)
    .bind(person_id)
    .bind(g.name.chars().take(120).collect::<String>())
    .bind(g.website.chars().take(255).collect::<String>())
    .bind(g.email.chars().take(320).collect::<String>())
    .bind(g.confidence)
    .bind(g.pattern)
    .bind(g.source)
    .bind(g.reason)
    .bind(g.checks.clamp(0, i32::MAX as i64) as i32)
    .bind(g.detail.to_string())
    .fetch_one(db)
    .await?;
    let row = sqlx::query(&format!("SELECT {EMAIL_GUESS_COLS} FROM email_guess g LEFT JOIN account a ON a.account_id=g.created_by WHERE g.account_id=$1 AND g.email_guess_id=$2"))
        .bind(account_id)
        .bind(id)
        .fetch_one(db)
        .await?;
    Ok(email_guess_from(&row))
}

/// A workspace's lookups, newest first.
pub async fn list_email_guesses(db: &Db, account_id: i64, limit: i64) -> Result<Vec<EmailGuessRow>> {
    let rows = sqlx::query(&format!(
        "SELECT {EMAIL_GUESS_COLS} FROM email_guess g LEFT JOIN account a ON a.account_id=g.created_by WHERE g.account_id=$1 ORDER BY g.created_at DESC, g.email_guess_id DESC LIMIT $2"
    ))
    .bind(account_id)
    .bind(limit.clamp(1, 1000))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(email_guess_from).collect())
}

pub async fn delete_email_guess(db: &Db, account_id: i64, email_guess_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"DELETE FROM email_guess WHERE account_id=$1 AND email_guess_id=$2"#).bind(account_id).bind(email_guess_id).execute(db).await?.rows_affected() > 0)
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct ChatRow {
    pub chat_id: i64,
    pub title: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct ChatMessageRow {
    pub chat_message_id: i64,
    /// `user` or `assistant`.
    pub role: String,
    pub body: String,
    pub web_searches: i32,
    pub created_at: DateTime<Utc>,
}

/// A person's chats in a workspace, newest talked in first. A chat is its
/// asker's alone: every function here takes the workspace and the person.
pub async fn list_chats(db: &Db, account_id: i64, person_id: i64, limit: i64) -> Result<Vec<ChatRow>> {
    Ok(sqlx::query_as(
        r#"SELECT chat_id, title, created_at, updated_at FROM chat
           WHERE account_id=$1 AND created_by=$2 ORDER BY updated_at DESC LIMIT $3"#,
    )
    .bind(account_id)
    .bind(person_id)
    .bind(limit.clamp(1, 500))
    .fetch_all(db)
    .await?)
}

pub async fn get_chat(db: &Db, account_id: i64, person_id: i64, chat_id: i64) -> Result<Option<ChatRow>> {
    Ok(sqlx::query_as(r#"SELECT chat_id, title, created_at, updated_at FROM chat WHERE account_id=$1 AND created_by=$2 AND chat_id=$3"#)
        .bind(account_id)
        .bind(person_id)
        .bind(chat_id)
        .fetch_optional(db)
        .await?)
}

pub async fn create_chat(db: &Db, account_id: i64, person_id: i64, title: &str) -> Result<ChatRow> {
    Ok(sqlx::query_as(r#"INSERT INTO chat (account_id, created_by, title) VALUES ($1,$2,$3) RETURNING chat_id, title, created_at, updated_at"#)
        .bind(account_id)
        .bind(person_id)
        .bind(title.chars().take(120).collect::<String>())
        .fetch_one(db)
        .await?)
}

pub async fn delete_chat(db: &Db, account_id: i64, person_id: i64, chat_id: i64) -> Result<bool> {
    Ok(sqlx::query(r#"DELETE FROM chat WHERE account_id=$1 AND created_by=$2 AND chat_id=$3"#)
        .bind(account_id)
        .bind(person_id)
        .bind(chat_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

/// A chat's turns, oldest first. Empty for a chat that is not this person's.
pub async fn chat_messages(db: &Db, account_id: i64, person_id: i64, chat_id: i64) -> Result<Vec<ChatMessageRow>> {
    Ok(sqlx::query_as(
        r#"SELECT m.chat_message_id, m.role, m.body, m.web_searches, m.created_at FROM chat_message m
           JOIN chat c ON c.chat_id=m.chat_id
           WHERE m.account_id=$1 AND c.account_id=$1 AND c.created_by=$2 AND m.chat_id=$3 ORDER BY m.chat_message_id"#,
    )
    .bind(account_id)
    .bind(person_id)
    .bind(chat_id)
    .fetch_all(db)
    .await?)
}

/// What an answer was written by and billed as; default for a question.
#[derive(Debug, Clone, Default)]
pub struct ChatSpend<'a> {
    pub model: &'a str,
    pub usage: TokenUsage,
    pub web_searches: i64,
}

/// Add a turn to a chat of this person's and bump the chat. `None` when the
/// chat is not theirs.
pub async fn add_chat_message(db: &Db, account_id: i64, person_id: i64, chat_id: i64, role: &str, body: &str, spend: &ChatSpend<'_>) -> Result<Option<ChatMessageRow>> {
    let mut tx = db.begin().await?;
    let touched = sqlx::query(r#"UPDATE chat SET updated_at=now() WHERE account_id=$1 AND created_by=$2 AND chat_id=$3"#)
        .bind(account_id)
        .bind(person_id)
        .bind(chat_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if touched == 0 {
        return Ok(None);
    }
    let row: ChatMessageRow = sqlx::query_as(
        r#"INSERT INTO chat_message (chat_id, account_id, role, body, model, input_tokens, output_tokens, web_searches)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING chat_message_id, role, body, web_searches, created_at"#,
    )
    .bind(chat_id)
    .bind(account_id)
    .bind(role)
    .bind(body)
    .bind(spend.model.chars().take(160).collect::<String>())
    .bind(spend.usage.input.clamp(0, i32::MAX as i64) as i32)
    .bind(spend.usage.output.clamp(0, i32::MAX as i64) as i32)
    .bind(spend.web_searches.clamp(0, i32::MAX as i64) as i32)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(row))
}

/// A value that changes whenever any draft of the workspace is written,
/// edited, queued or sent: for telling an open panel to look again.
pub async fn outreach_stamp(db: &Db, account_id: i64) -> Result<String> {
    let (n, at, queued, sent): (i64, Option<DateTime<Utc>>, i64, i64) = sqlx::query_as(
        r#"SELECT count(*), max(updated_at), count(*) FILTER (WHERE send_channel <> '' AND sent_at IS NULL), count(sent_at)
           FROM outreach WHERE account_id=$1"#,
    )
    .bind(account_id)
    .fetch_one(db)
    .await?;
    Ok(format!("{n}/{}/{queued}/{sent}", at.map(|t| t.timestamp_micros()).unwrap_or(0)))
}

/// Record a draft's recipient's LinkedIn profile, learnt after it was written.
pub async fn set_outreach_linkedin(db: &Db, account_id: i64, outreach_id: i64, url: &str) -> Result<()> {
    sqlx::query("UPDATE outreach SET recipient_linkedin=$3 WHERE account_id=$1 AND outreach_id=$2")
        .bind(account_id)
        .bind(outreach_id)
        .bind(url)
        .execute(db)
        .await?;
    Ok(())
}

/// How a draft can be sent from the Chrome extension.
pub const SEND_CHANNELS: &[&str] = &["linkedin", "reddit"];

/// A Reddit username as Reddit allows it (3–20 of letters, digits, `_`, `-`),
/// from "u/name", "/u/name", a profile URL or the bare name. None otherwise.
pub fn reddit_username(raw: &str) -> Option<String> {
    let s = raw.trim();
    let s = s
        .split_once("reddit.com/user/")
        .or_else(|| s.split_once("reddit.com/u/"))
        .map(|(_, rest)| rest)
        .unwrap_or(s);
    let name = s.trim_start_matches('/').trim_start_matches("u/").split(['/', '?', '#']).next().unwrap_or("");
    (name.len() >= 3 && name.len() <= 20 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then(|| name.to_string())
}

/// Queue a draft for the extension on `channel`, or take it off the queue
/// (`None`). `reddit` sets the username when given. Queuing again re-dates it
/// and clears a "sent", so it can be sent again on purpose.
pub async fn set_outreach_queue(db: &Db, account_id: i64, outreach_id: i64, channel: Option<&str>, reddit: Option<&str>) -> Result<bool> {
    if let Some(c) = channel {
        if !SEND_CHANNELS.contains(&c) {
            bail!("invalid channel");
        }
    }
    Ok(sqlx::query(
        r#"UPDATE outreach SET
             send_channel = coalesce($3, ''),
             queued_at = CASE WHEN $3 IS NULL THEN NULL ELSE now() END,
             sent_at = CASE WHEN $3 IS NULL THEN sent_at ELSE NULL END,
             sent_via = CASE WHEN $3 IS NULL THEN sent_via ELSE '' END,
             recipient_reddit = coalesce($4, recipient_reddit)
           WHERE account_id=$1 AND outreach_id=$2"#,
    )
    .bind(account_id)
    .bind(outreach_id)
    .bind(channel)
    .bind(reddit)
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

/// Record that a draft went out (`via`), and take it off the queue. None when
/// it is not this workspace's; a draft already sent keeps its first time.
pub async fn mark_outreach_sent(db: &Db, account_id: i64, outreach_id: i64, via: &str) -> Result<Option<OutreachRow>> {
    let n = sqlx::query(
        r#"UPDATE outreach SET sent_at=coalesce(sent_at, now()), sent_via=CASE WHEN sent_at IS NULL THEN $3 ELSE sent_via END, send_channel=''
           WHERE account_id=$1 AND outreach_id=$2"#,
    )
    .bind(account_id)
    .bind(outreach_id)
    .bind(via)
    .execute(db)
    .await?
    .rows_affected();
    if n == 0 {
        return Ok(None);
    }
    get_outreach(db, account_id, outreach_id).await
}

/// The drafts waiting in the extension's queue, oldest queued first.
pub async fn list_outreach_queue(db: &Db, account_id: i64, limit: i64) -> Result<Vec<OutreachRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {OUTREACH_COLS} FROM outreach o LEFT JOIN account a ON a.account_id=o.created_by
           WHERE o.account_id=$1 AND o.send_channel <> '' AND o.sent_at IS NULL
           ORDER BY o.queued_at, o.outreach_id LIMIT $2"#
    ))
    .bind(account_id)
    .bind(limit.clamp(1, 500))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(OutreachRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

/// Remember an approved extension sign-in; returns the code to hand back.
pub async fn create_extension_grant(db: &Db, account_id: i64, person_id: i64, challenge: &str, redirect_uri: &str) -> Result<String> {
    let mut buf = [0u8; 24];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut buf);
    let code = format!("hwc_{}", hex::encode(buf));
    sqlx::query(
        r#"INSERT INTO extension_grant (code_hash, account_id, person_id, code_challenge, redirect_uri, expires_at)
           VALUES ($1,$2,$3,$4,$5, now() + interval '5 minutes')"#,
    )
    .bind(sha256_hex(&code))
    .bind(account_id)
    .bind(person_id)
    .bind(challenge)
    .bind(redirect_uri)
    .execute(db)
    .await?;
    Ok(code)
}

/// An approved sign-in, claimed: (workspace, person, challenge, redirect_uri).
/// Once only — the claim and the check are one statement — and only within
/// its five minutes.
pub async fn take_extension_grant(db: &Db, code: &str) -> Result<Option<(i64, i64, String, String)>> {
    let row = sqlx::query(
        r#"UPDATE extension_grant SET used_at=now()
           WHERE code_hash=$1 AND used_at IS NULL AND expires_at > now()
           RETURNING account_id, person_id, code_challenge, redirect_uri"#,
    )
    .bind(sha256_hex(code.trim()))
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| (r.get("account_id"), r.get("person_id"), r.get("code_challenge"), r.get("redirect_uri"))))
}

/// The Chrome extension's own key: a bearer token (`hwx_…`, kind 'ext') that
/// works only at /ext/v1, made by the person who approved the sign-in.
pub async fn create_extension_key(db: &Db, account_id: i64, person_id: i64, label: &str) -> Result<ApiKeyRow> {
    let token = new_api_token().replacen("psk_", "hwx_", 1);
    let hint: String = token.chars().take(12).collect();
    let key_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO api_key (account_id, token_hash, token_hint, label, created_by, kind, expires_at)
           VALUES ($1,$2,$3,$4,$5,'ext', now() + interval '180 days') RETURNING key_id"#,
    )
    .bind(account_id)
    .bind(sha256_hex(&token))
    .bind(&hint)
    .bind(label.trim())
    .bind(person_id)
    .fetch_one(db)
    .await?;
    let mut row = get_api_key(db, account_id, key_id).await?.ok_or_else(|| anyhow!("key vanished"))?;
    row.token = token;
    Ok(row)
}

pub async fn list_outreach_versions(db: &Db, account_id: i64, outreach_id: i64) -> Result<Vec<OutreachVersionRow>> {
    let rows = sqlx::query(
        r#"SELECT version, subject, body, source, feedback, model, created_at FROM outreach_version
           WHERE account_id=$1 AND outreach_id=$2 ORDER BY version DESC"#,
    )
    .bind(account_id)
    .bind(outreach_id)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(OutreachVersionRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

pub async fn delete_outreach(db: &Db, account_id: i64, outreach_id: i64) -> Result<bool> {
    let n = sqlx::query(r#"DELETE FROM outreach WHERE account_id=$1 AND outreach_id=$2"#)
        .bind(account_id)
        .bind(outreach_id)
        .execute(db)
        .await?
        .rows_affected();
    Ok(n > 0)
}

/// Unscoped, admin-only view of recent runs with their placement.
pub async fn recent_executions_admin(db: &Db, host_id: Option<i64>, slot: Option<&str>, limit: i64) -> Result<Vec<AdminExecutionRow>> {
    let rows = sqlx::query(
        r#"SELECT r.execution_id, r.plan_id, r.account_id, p.source, r.status, r.started_at, r.finished_at,
                  r.host_id, r.slot_name, r.input_tokens, r.output_tokens, r.cache_read_tokens,
                  r.cache_write_tokens, r.cost_usd_micros, r.model_scrape,
                  (SELECT a.sell_usd_per_mtoken FROM account a WHERE a.account_id=r.account_id) AS sell_rate
           FROM execution r JOIN plan p ON p.plan_id=r.plan_id
           WHERE ($1::bigint IS NULL OR r.host_id=$1) AND ($2::varchar IS NULL OR r.slot_name=$2)
           ORDER BY r.execution_id DESC LIMIT $3"#,
    )
    .bind(host_id)
    .bind(slot)
    .bind(limit.clamp(1, 500))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(AdminExecutionRow::from_row).collect::<Result<Vec<_>, _>>()?)
}

// ---- plan debugger (admin) ---------------------------------------------------
// The operator's view across every workspace, like `recent_executions_admin`:
// these are never reached from a customer's request.

/// Runs for the debugger's list, newest first. `q` narrows it: a number is a
/// run or a plan, anything else is looked for in the plan's name and the
/// workspace's email.
pub async fn debug_runs(db: &Db, q: &str, limit: i64) -> Result<Vec<Value>> {
    let q = q.trim();
    let number: Option<i64> = q.trim_start_matches('#').parse().ok();
    let like = format!("%{}%", q.to_lowercase().replace('%', "").replace('_', " "));
    Ok(sqlx::query_scalar(
        r#"SELECT to_jsonb(x) FROM (
             SELECT r.execution_id, r.plan_id, r.account_id, p.source, p.kind, a.email, r.status, r.trigger, r.started_at,
                    r.finished_at, r.new_prospects, r.not_kept, r.web_searches, r.input_tokens + r.output_tokens AS tokens,
                    r.model_scrape
             FROM execution r JOIN plan p ON p.plan_id=r.plan_id JOIN account a ON a.account_id=r.account_id
             WHERE $1 = ''
                OR ($2::bigint IS NOT NULL AND (r.execution_id=$2 OR r.plan_id=$2))
                OR ($2::bigint IS NULL AND (lower(p.source) LIKE $3 OR lower(a.email) LIKE $3))
             ORDER BY r.execution_id DESC LIMIT $4) x"#,
    )
    .bind(q)
    .bind(number)
    .bind(&like)
    .bind(limit.clamp(1, 500))
    .fetch_all(db)
    .await?)
}

/// Every workspace's plans for the operator's Logs page, newest first, each
/// with its last run. `q` narrows it the way `debug_runs` does: a number is a
/// plan or a workspace, anything else is looked for in the plan's name and
/// the workspace's email.
pub async fn admin_plans(db: &Db, q: &str, limit: i64) -> Result<Vec<Value>> {
    let q = q.trim();
    let number: Option<i64> = q.trim_start_matches('#').parse().ok();
    let like = format!("%{}%", q.to_lowercase().replace('%', "").replace('_', " "));
    Ok(sqlx::query_scalar(
        r#"SELECT to_jsonb(x) FROM (
             SELECT p.plan_id, p.account_id, p.source, p.kind, p.draft_status, p.require_contact, p.target_prospects, p.schedule_enabled,
                    a.email, l.execution_id AS last_run, l.status AS last_status, l.started_at AS last_started,
                    l.new_prospects AS last_found, l.not_kept AS last_not_kept
             FROM plan p JOIN account a ON a.account_id=p.account_id
             LEFT JOIN LATERAL (SELECT r.execution_id, r.status, r.started_at, r.new_prospects, r.not_kept
                                FROM execution r WHERE r.plan_id=p.plan_id ORDER BY r.execution_id DESC LIMIT 1) l ON true
             WHERE $1 = ''
                OR ($2::bigint IS NOT NULL AND (p.plan_id=$2 OR p.account_id=$2))
                OR ($2::bigint IS NULL AND (lower(p.source) LIKE $3 OR lower(a.email) LIKE $3))
             ORDER BY coalesce(l.execution_id, 0) DESC, p.plan_id DESC LIMIT $4) x"#,
    )
    .bind(q)
    .bind(number)
    .bind(&like)
    .bind(limit.clamp(1, 500))
    .fetch_all(db)
    .await?)
}

/// What the database holds about one run and what it left behind: the run,
/// its workspace, the rows first seen while it ran, who it turned away, the
/// searches and pages its plan's trail recorded in that time, and what is
/// waiting for the next run. `None` when there is no such run. The plan, the
/// settings and the log are added by the caller.
pub async fn debug_bundle(db: &Db, execution_id: i64) -> Result<Option<Value>> {
    let run: Option<Value> = sqlx::query_scalar(r#"SELECT to_jsonb(r) FROM execution r WHERE r.execution_id=$1"#).bind(execution_id).fetch_optional(db).await?;
    let Some(run) = run else { return Ok(None) };
    let plan_id = run["plan_id"].as_i64().unwrap_or(0);
    let account_id = run["account_id"].as_i64().unwrap_or(0);
    // The run's own window; one still going is open-ended.
    const WINDOW: &str = "(SELECT started_at FROM execution WHERE execution_id=$2) AND coalesce((SELECT finished_at FROM execution WHERE execution_id=$2), now())";
    let list = |sql: String| async move {
        sqlx::query_scalar::<_, Value>(&sql).bind(plan_id).bind(execution_id).fetch_all(db).await
    };
    let workspace: Option<Value> = sqlx::query_scalar(
        r#"SELECT to_jsonb(x) FROM (SELECT account_id, email, sell_usd_per_mtoken, modules, created_at FROM account WHERE account_id=$1) x"#,
    )
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    let people = list(format!(
        r#"SELECT to_jsonb(x) FROM (SELECT source_key, name, title, company, email, email_status, phone, website, linkedin, location, first_seen_utc
           FROM prospect WHERE plan_id=$1 AND first_seen_utc BETWEEN {WINDOW} ORDER BY prospect_id LIMIT 300) x"#
    ))
    .await?;
    let rows = list(format!(
        r#"SELECT to_jsonb(x) FROM (SELECT source_key, title, url, fields_json, first_seen_utc
           FROM artifact WHERE plan_id=$1 AND first_seen_utc BETWEEN {WINDOW} ORDER BY artifact_id LIMIT 300) x"#
    ))
    .await?;
    let turned_away = list(format!(
        r#"SELECT to_jsonb(x) FROM (SELECT source_key, label, reason, require_contact, turned_away_at, row_json
           FROM turned_away WHERE plan_id=$1 AND turned_away_at BETWEEN {WINDOW} ORDER BY turned_away_at LIMIT 500) x"#
    ))
    .await?;
    let searches = list(format!(
        r#"SELECT to_jsonb(x) FROM (SELECT query, engine, hits, max_depth, new_prospects, tokens, first_used_at, last_used_at
           FROM search_query WHERE plan_id=$1 AND last_used_at BETWEEN {WINDOW} ORDER BY last_used_at LIMIT 500) x"#
    ))
    .await?;
    let pages = list(format!(
        r#"SELECT to_jsonb(x) FROM (SELECT url, host, visits, first_seen_at, last_seen_at
           FROM visited_page WHERE plan_id=$1 AND last_seen_at BETWEEN {WINDOW} ORDER BY last_seen_at LIMIT 800) x"#
    ))
    .await?;
    let waiting: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM candidate WHERE plan_id=$1"#).bind(plan_id).fetch_one(db).await?;
    let held: i64 = sqlx::query_scalar(r#"SELECT (SELECT count(*) FROM prospect WHERE plan_id=$1) + (SELECT count(*) FROM artifact WHERE plan_id=$1)"#)
        .bind(plan_id)
        .fetch_one(db)
        .await?;
    Ok(Some(serde_json::json!({
        "run": run,
        "workspace": workspace,
        "kept": { "people": people, "rows": rows },
        "turned_away": turned_away,
        "trail": { "searches": searches, "pages": pages },
        "plan_totals": { "results_held": held, "candidates_waiting": waiting },
    })))
}

/// A plan's latest runs with what each one recorded, newest first, for the
/// debugger's run-against-run table.
pub async fn debug_plan_runs(db: &Db, plan_id: i64, limit: i64) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar(
        r#"SELECT to_jsonb(x) FROM (SELECT execution_id, status, trigger, started_at, finished_at, new_prospects, not_kept, web_searches,
                  input_tokens + output_tokens AS tokens, cost_usd_micros, model_scrape, skipped_reason
           FROM execution WHERE plan_id=$1 ORDER BY execution_id DESC LIMIT $2) x"#,
    )
    .bind(plan_id)
    .bind(limit.clamp(1, 50))
    .fetch_all(db)
    .await?)
}

// ---- support chat ------------------------------------------------------------
// Chats from the site and the app, answered in admin → Support. Not tenant
// data: a visitor has no account, and the operator reads across all of them.
// The customer side reaches a chat only through their session's account or a
// visitor's token (`web::support`), never by a bare id from the request.

/// The longest message either side may send, in characters.
pub const SUPPORT_BODY_MAX: usize = 4000;
/// The most images on one message, and the largest one. The browser scales an
/// image down before sending, so a real screenshot is well under this.
pub const SUPPORT_MAX_IMAGES: usize = 4;
pub const SUPPORT_MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// An image to store on a support message, its type already decided from
/// its bytes.
pub struct SupportImage {
    pub content_type: &'static str,
    pub bytes: Vec<u8>,
}

/// The image types a support message may carry, recognised by their first
/// bytes: what the browser or Slack says a file is does not count.
pub fn support_image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

const SUPPORT_COLS: &str = "conversation_id, account_id, workspace_id, email, name, token_sealed, status, page, ip, \
     created_at, last_message_at, customer_seen_at, operator_seen_at, closed_at, closed_by, slack_reason, slack_error, \
     slack_channel, slack_thread_ts";
const SUPPORT_MSG_COLS: &str = "message_id, conversation_id, author, operator_email, body, created_at, slack_ts";

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct SupportConversation {
    pub conversation_id: i64,
    pub account_id: Option<i64>,
    pub workspace_id: Option<i64>,
    pub email: String,
    pub name: String,
    /// The visitor's token, sealed, for the link in a reply email.
    #[serde(skip)]
    pub token_sealed: String,
    pub status: String,
    pub page: String,
    pub ip: String,
    pub created_at: DateTime<Utc>,
    pub last_message_at: DateTime<Utc>,
    pub customer_seen_at: Option<DateTime<Utc>>,
    pub operator_seen_at: Option<DateTime<Utc>>,
    pub closed_at: Option<DateTime<Utc>>,
    pub closed_by: String,
    /// '' (never announced) | 'new' | 'sent'. ('reopened' on older rows.)
    pub slack_reason: String,
    pub slack_error: String,
    /// The chat's thread in the operators' channel; empty until it is posted.
    pub slack_channel: String,
    pub slack_thread_ts: String,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct SupportMessage {
    pub message_id: i64,
    pub conversation_id: i64,
    /// 'customer' | 'operator'
    pub author: String,
    pub operator_email: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
    /// Its ts in the Slack thread; empty while it is owed there.
    #[serde(skip)]
    pub slack_ts: String,
    /// Its images (`support_attachment` ids, in order), fetched one at a
    /// time. Filled by `support_messages`; empty from the writes.
    #[sqlx(default)]
    pub image_ids: Vec<i64>,
}

/// A row of the operator's inbox: the chat, its newest message, and whether
/// the customer said something the operator has not seen.
#[derive(Debug, Clone, Serialize)]
pub struct SupportInboxRow {
    #[serde(flatten)]
    pub conversation: SupportConversation,
    pub last_body: String,
    pub last_author: String,
    pub unread: bool,
}

/// Who is starting a chat.
pub struct NewSupportChat<'a> {
    pub account_id: Option<i64>,
    pub workspace_id: Option<i64>,
    pub email: &'a str,
    pub name: &'a str,
    /// A visitor's token: its hash for lookup and its sealed copy.
    pub token: Option<(&'a str, &'a str)>,
    pub page: &'a str,
    pub ip: &'a str,
}

/// Start a chat. With its first message, Slack is owed a post about it; a
/// visitor's chat begins without one (name, email and the bot check come
/// first), and its first message is what announces it.
pub async fn support_start(db: &Db, who: &NewSupportChat<'_>, body: Option<&str>, images: &[SupportImage]) -> Result<SupportConversation> {
    let mut tx = db.begin().await?;
    let conv: SupportConversation = sqlx::query_as(&format!(
        r#"INSERT INTO support_conversation
             (account_id, workspace_id, email, name, token_hash, token_sealed, page, ip, customer_seen_at, slack_due_at, slack_reason)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8, now(),
                   CASE WHEN $9 THEN now() END, CASE WHEN $9 THEN 'new' ELSE '' END)
           RETURNING {SUPPORT_COLS}"#
    ))
    .bind(who.account_id)
    .bind(who.workspace_id)
    .bind(who.email)
    .bind(who.name)
    .bind(who.token.map(|t| t.0))
    .bind(who.token.map(|t| t.1).unwrap_or(""))
    .bind(who.page)
    .bind(who.ip)
    .bind(body.is_some())
    .fetch_one(&mut *tx)
    .await?;
    if let Some(body) = body {
        let id: i64 = sqlx::query_scalar(r#"INSERT INTO support_message (conversation_id, author, body) VALUES ($1,'customer',$2) RETURNING message_id"#)
            .bind(conv.conversation_id)
            .bind(body)
            .fetch_one(&mut *tx)
            .await?;
        support_attach(&mut tx, id, images).await?;
    }
    tx.commit().await?;
    Ok(conv)
}

/// A visitor's chat, by the SHA-256 of their token.
pub async fn support_by_token(db: &Db, token_hash: &str) -> Result<Option<SupportConversation>> {
    Ok(sqlx::query_as(&format!("SELECT {SUPPORT_COLS} FROM support_conversation WHERE token_hash=$1"))
        .bind(token_hash)
        .fetch_optional(db)
        .await?)
}

/// A signed-in person's current chat: the newest one they have not ended.
/// `None` once they end it; their next message starts another.
pub async fn support_for_account(db: &Db, account_id: i64) -> Result<Option<SupportConversation>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {SUPPORT_COLS} FROM support_conversation WHERE account_id=$1 AND status<>'ended' ORDER BY last_message_at DESC LIMIT 1"
    ))
    .bind(account_id)
    .fetch_optional(db)
    .await?)
}

/// One of a signed-in person's chats, ended or not, by id: `None` unless it
/// is theirs.
pub async fn support_of_account(db: &Db, account_id: i64, conversation_id: i64) -> Result<Option<SupportConversation>> {
    Ok(sqlx::query_as(&format!("SELECT {SUPPORT_COLS} FROM support_conversation WHERE conversation_id=$1 AND account_id=$2"))
        .bind(conversation_id)
        .bind(account_id)
        .fetch_optional(db)
        .await?)
}

/// One of a person's chats as their list of earlier ones shows it.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct SupportChatSummary {
    pub conversation_id: i64,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub last_message_at: DateTime<Utc>,
    /// Their first message, which names the chat.
    pub title: String,
    /// Answers they have not seen.
    pub unread: i64,
    /// A visitor's chat: which of their tokens it is.
    #[serde(skip)]
    pub token_hash: Option<String>,
}

/// A person's chats with at least one message, newest first: a signed-in
/// person's by account, a visitor's by the hashes of the tokens this browser
/// kept. Never more than 50.
pub async fn support_history(db: &Db, account_id: Option<i64>, token_hashes: &[String]) -> Result<Vec<SupportChatSummary>> {
    Ok(sqlx::query_as(
        r#"SELECT c.conversation_id, c.status, c.created_at, c.last_message_at, left(f.body, 140) AS title, c.token_hash,
             (SELECT count(*) FROM support_message m WHERE m.conversation_id=c.conversation_id AND m.author='operator'
                AND (c.customer_seen_at IS NULL OR m.created_at > c.customer_seen_at)) AS unread
           FROM support_conversation c
           JOIN LATERAL (SELECT body FROM support_message m WHERE m.conversation_id=c.conversation_id
                         ORDER BY (m.author='customer') DESC, message_id LIMIT 1) f ON true
           WHERE ($1::bigint IS NOT NULL AND c.account_id=$1) OR c.token_hash = ANY($2)
           ORDER BY c.last_message_at DESC LIMIT 50"#,
    )
    .bind(account_id)
    .bind(token_hashes)
    .fetch_all(db)
    .await?)
}

/// The person ends their chat. It stays readable to them, but they write in a
/// new one from here; an answer that still arrives is delivered, and does not
/// open it again. `false` when it had already ended.
pub async fn support_end(db: &Db, conversation_id: i64, by: &str) -> Result<bool> {
    let n = sqlx::query(r#"UPDATE support_conversation SET status='ended', closed_at=now(), closed_by=$2 WHERE conversation_id=$1 AND status<>'ended'"#)
        .bind(conversation_id)
        .bind(by)
        .execute(db)
        .await?;
    Ok(n.rows_affected() > 0)
}

/// Any chat, for the operator.
pub async fn support_get(db: &Db, conversation_id: i64) -> Result<Option<SupportConversation>> {
    Ok(sqlx::query_as(&format!("SELECT {SUPPORT_COLS} FROM support_conversation WHERE conversation_id=$1"))
        .bind(conversation_id)
        .fetch_optional(db)
        .await?)
}

/// Store a message's images, in the transaction that writes the message.
async fn support_attach(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, message_id: i64, images: &[SupportImage]) -> Result<()> {
    for image in images {
        sqlx::query("INSERT INTO support_attachment (message_id, content_type, bytes) VALUES ($1,$2,$3)")
            .bind(message_id)
            .bind(image.content_type)
            .bind(&image.bytes)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// One image, with the chat it is in, so the caller can check who may see
/// it: `(conversation_id, content_type, bytes)`.
pub async fn support_image(db: &Db, attachment_id: i64) -> Result<Option<(i64, String, Vec<u8>)>> {
    Ok(sqlx::query_as(
        "SELECT m.conversation_id, a.content_type, a.bytes FROM support_attachment a \
         JOIN support_message m ON m.message_id = a.message_id WHERE a.attachment_id=$1",
    )
    .bind(attachment_id)
    .fetch_optional(db)
    .await?)
}

/// A message's images, in order: `(content_type, bytes)`.
pub async fn support_message_images(db: &Db, message_id: i64) -> Result<Vec<(String, Vec<u8>)>> {
    Ok(sqlx::query_as("SELECT content_type, bytes FROM support_attachment WHERE message_id=$1 ORDER BY attachment_id")
        .bind(message_id)
        .fetch_all(db)
        .await?)
}

/// A chat's messages after `after` (0 for all), oldest first, with their
/// images' ids.
pub async fn support_messages(db: &Db, conversation_id: i64, after: i64) -> Result<Vec<SupportMessage>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {SUPPORT_MSG_COLS}, \
           COALESCE((SELECT array_agg(a.attachment_id ORDER BY a.attachment_id) FROM support_attachment a \
                     WHERE a.message_id = support_message.message_id), '{{}}') AS image_ids \
         FROM support_message WHERE conversation_id=$1 AND message_id>$2 ORDER BY message_id LIMIT 1000"
    ))
    .bind(conversation_id)
    .bind(after)
    .fetch_all(db)
    .await?)
}

/// The customer writes. Every message is owed to the chat's Slack thread;
/// the first one opens the thread, and one on a chat an operator closed opens
/// it again. (An ended chat is refused before this, in `web::support`.)
pub async fn support_customer_says(db: &Db, conversation_id: i64, body: &str, images: &[SupportImage]) -> Result<SupportMessage> {
    let mut tx = db.begin().await?;
    let msg: SupportMessage = sqlx::query_as(&format!(
        "INSERT INTO support_message (conversation_id, author, body) VALUES ($1,'customer',$2) RETURNING {SUPPORT_MSG_COLS}"
    ))
    .bind(conversation_id)
    .bind(body)
    .fetch_one(&mut *tx)
    .await?;
    support_attach(&mut tx, msg.message_id, images).await?;
    sqlx::query(
        r#"UPDATE support_conversation SET last_message_at=now(), customer_seen_at=now(),
             slack_due_at   = COALESCE(LEAST(slack_due_at, now()), now()),
             slack_reason   = CASE WHEN slack_reason='' THEN 'new' ELSE slack_reason END,
             -- Nothing was owed (sent, or given up on): a fresh start.
             slack_attempts = CASE WHEN slack_due_at IS NULL THEN 0 ELSE slack_attempts END,
             status='open', closed_at=NULL, closed_by=''
           WHERE conversation_id=$1"#,
    )
    .bind(conversation_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(msg)
}

/// The customer has the chat open: everything so far is read.
pub async fn support_customer_seen(db: &Db, conversation_id: i64) -> Result<()> {
    sqlx::query(r#"UPDATE support_conversation SET customer_seen_at=now() WHERE conversation_id=$1"#)
        .bind(conversation_id)
        .execute(db)
        .await?;
    Ok(())
}

/// A reply was emailed to the person just now.
pub async fn support_reply_emailed(db: &Db, conversation_id: i64) -> Result<()> {
    sqlx::query(r#"UPDATE support_conversation SET reply_emailed_at=now() WHERE conversation_id=$1"#)
        .bind(conversation_id)
        .execute(db)
        .await?;
    Ok(())
}

/// The operator's replies this person has not read: written after they last
/// had the chat open.
const SUPPORT_UNREAD: &str = "m.conversation_id=c.conversation_id AND m.author='operator' \
     AND (c.customer_seen_at IS NULL OR m.created_at > c.customer_seen_at)";

/// Chats with a reply nobody was emailed about, unread `after_seconds` on:
/// the person was on the page when it was written and left before it reached
/// them. Claimed as it is read (the stamp), so two passes never both send.
/// Only replies from the last hour, so turning this on does not email old ones.
pub async fn claim_support_unseen(db: &Db, after_seconds: i64) -> Result<Vec<SupportConversation>> {
    Ok(sqlx::query_as(&format!(
        r#"UPDATE support_conversation c SET reply_emailed_at=now()
           FROM (SELECT m.conversation_id, max(m.created_at) AS newest
                 FROM support_message m JOIN support_conversation c ON {SUPPORT_UNREAD}
                 WHERE m.created_at > now() - interval '1 hour' GROUP BY m.conversation_id) u
           WHERE u.conversation_id=c.conversation_id
             AND u.newest < now() - make_interval(secs => $1::double precision)
             AND (c.reply_emailed_at IS NULL OR c.reply_emailed_at < u.newest)
           RETURNING {}"#,
        SUPPORT_COLS.split(", ").map(|col| format!("c.{}", col.trim())).collect::<Vec<_>>().join(", ")
    ))
    .bind(after_seconds as f64)
    .fetch_all(db)
    .await?)
}

/// Chats whose oldest unread reply has waited `after_minutes` and that have
/// not been reminded since that moment came: one email per step of
/// `support::REMIND_AFTER_MINUTES`, however many replies follow, and a chat
/// first met long after several steps passed is reminded once, not once each.
/// Nothing older than a week is reminded.
pub async fn claim_support_reminders(db: &Db, after_minutes: i64) -> Result<Vec<SupportConversation>> {
    Ok(sqlx::query_as(&format!(
        r#"UPDATE support_conversation c SET reply_reminded_at=now()
           FROM (SELECT m.conversation_id, min(m.created_at) AS oldest
                 FROM support_message m JOIN support_conversation c ON {SUPPORT_UNREAD}
                 GROUP BY m.conversation_id) u
           WHERE u.conversation_id=c.conversation_id
             AND u.oldest < now() - make_interval(mins => $1)
             AND u.oldest > now() - interval '7 days'
             AND (c.reply_reminded_at IS NULL OR c.reply_reminded_at < u.oldest + make_interval(mins => $1))
           RETURNING {}"#,
        SUPPORT_COLS.split(", ").map(|col| format!("c.{}", col.trim())).collect::<Vec<_>>().join(", ")
    ))
    .bind(after_minutes as i32)
    .fetch_all(db)
    .await?)
}

/// What the unread replies say, oldest first.
pub async fn support_unread_replies(db: &Db, conversation_id: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT m.body FROM support_message m JOIN support_conversation c ON {SUPPORT_UNREAD} \
         WHERE c.conversation_id=$1 ORDER BY m.message_id LIMIT 10"
    ))
    .bind(conversation_id)
    .fetch_all(db)
    .await?)
}

/// Replies the customer has not seen yet.
pub fn support_unread_for_customer(c: &SupportConversation, msgs: &[SupportMessage]) -> usize {
    msgs.iter().filter(|m| m.author == "operator" && c.customer_seen_at.map_or(true, |s| m.created_at > s)).count()
}

/// The operator's inbox, newest activity first. `status` 'open' | 'closed'
/// (closed by an operator or ended by the person), anything else for all.
pub async fn support_inbox(db: &Db, status: &str, limit: i64) -> Result<Vec<SupportInboxRow>> {
    let rows = sqlx::query(&format!(
        r#"SELECT {cols},
             COALESCE(l.body, '') AS last_body, COALESCE(l.author, '') AS last_author,
             EXISTS (SELECT 1 FROM support_message m WHERE m.conversation_id=c.conversation_id AND m.author='customer'
                       AND (c.operator_seen_at IS NULL OR m.created_at > c.operator_seen_at)) AS unread
           FROM support_conversation c
           LEFT JOIN LATERAL (SELECT body, author FROM support_message m WHERE m.conversation_id=c.conversation_id
                              ORDER BY message_id DESC LIMIT 1) l ON true
           WHERE ($1 NOT IN ('open','closed') OR c.status=$1 OR ($1='closed' AND c.status='ended'))
             -- Begun but never written in (a visitor who gave a name and left):
             -- nothing to answer.
             AND l.body IS NOT NULL
           ORDER BY c.last_message_at DESC LIMIT $2"#,
        cols = SUPPORT_COLS.split(", ").map(|c| format!("c.{}", c.trim())).collect::<Vec<_>>().join(", ")
    ))
    .bind(status)
    .bind(limit.clamp(1, 500))
    .fetch_all(db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(SupportInboxRow {
            conversation: SupportConversation::from_row(&r)?,
            last_body: r.try_get("last_body")?,
            last_author: r.try_get("last_author")?,
            unread: r.try_get("unread")?,
        });
    }
    Ok(out)
}

/// Open chats with something from the customer the operator has not seen.
pub async fn support_unread_count(db: &Db) -> Result<i64> {
    Ok(sqlx::query_scalar(
        r#"SELECT count(*) FROM support_conversation c WHERE c.status='open' AND EXISTS (
             SELECT 1 FROM support_message m WHERE m.conversation_id=c.conversation_id AND m.author='customer'
               AND (c.operator_seen_at IS NULL OR m.created_at > c.operator_seen_at))"#,
    )
    .fetch_one(db)
    .await?)
}

pub async fn support_operator_seen(db: &Db, conversation_id: i64) -> Result<()> {
    sqlx::query(r#"UPDATE support_conversation SET operator_seen_at=now() WHERE conversation_id=$1"#)
        .bind(conversation_id)
        .execute(db)
        .await?;
    Ok(())
}

/// An operator answers. Answering a closed chat opens it again; one the
/// person ended stays ended (it is delivered, and they see it there).
///
/// From the admin (`slack_ts` None) the reply is owed to the chat's Slack
/// thread, when it has one, so the thread stays the whole conversation. From
/// Slack it is already there: its ts is recorded, and the same ts twice (Slack
/// delivering a reply again) is `None`, recorded once.
pub async fn support_operator_reply(
    db: &Db,
    conversation_id: i64,
    operator: &str,
    body: &str,
    images: &[SupportImage],
    slack_ts: Option<&str>,
) -> Result<Option<SupportMessage>> {
    let mut tx = db.begin().await?;
    let msg: Option<SupportMessage> = sqlx::query_as(&format!(
        r#"INSERT INTO support_message (conversation_id, author, operator_email, body, slack_ts) VALUES ($1,'operator',$2,$3,$4)
           ON CONFLICT (conversation_id, slack_ts) WHERE slack_ts <> '' DO NOTHING
           RETURNING {SUPPORT_MSG_COLS}"#
    ))
    .bind(conversation_id)
    .bind(operator)
    .bind(body)
    .bind(slack_ts.unwrap_or(""))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(m) = &msg else {
        return Ok(None);
    };
    support_attach(&mut tx, m.message_id, images).await?;
    sqlx::query(
        r#"UPDATE support_conversation SET last_message_at=now(), operator_seen_at=now(),
             status    = CASE WHEN status='ended' THEN status ELSE 'open' END,
             closed_at = CASE WHEN status='ended' THEN closed_at END,
             closed_by = CASE WHEN status='ended' THEN closed_by ELSE '' END,
             slack_due_at = CASE WHEN $2 AND slack_thread_ts <> '' THEN COALESCE(LEAST(slack_due_at, now()), now()) ELSE slack_due_at END
           WHERE conversation_id=$1"#,
    )
    .bind(conversation_id)
    .bind(slack_ts.is_none())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(msg)
}

/// The chat whose Slack thread this is.
pub async fn support_by_thread(db: &Db, channel: &str, thread_ts: &str) -> Result<Option<SupportConversation>> {
    if thread_ts.is_empty() {
        return Ok(None);
    }
    Ok(sqlx::query_as(&format!(
        "SELECT {SUPPORT_COLS} FROM support_conversation WHERE slack_channel=$1 AND slack_thread_ts=$2"
    ))
    .bind(channel)
    .bind(thread_ts)
    .fetch_optional(db)
    .await?)
}

/// Messages still owed to the chat's Slack thread, oldest first.
pub async fn support_slack_pending(db: &Db, conversation_id: i64) -> Result<Vec<SupportMessage>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {SUPPORT_MSG_COLS} FROM support_message WHERE conversation_id=$1 AND slack_ts='' ORDER BY message_id LIMIT 200"
    ))
    .bind(conversation_id)
    .fetch_all(db)
    .await?)
}

/// A message is in the thread now, at `ts`.
pub async fn support_slack_posted(db: &Db, message_id: i64, ts: &str) -> Result<()> {
    sqlx::query("UPDATE support_message SET slack_ts=$2 WHERE message_id=$1")
        .bind(message_id)
        .bind(ts)
        .execute(db)
        .await?;
    Ok(())
}

/// History from before the chat had a thread, too old to be worth posting:
/// marked as not owed (a ts no Slack message has, unique per message).
pub async fn support_slack_skip(db: &Db, conversation_id: i64, before_message_id: i64) -> Result<()> {
    sqlx::query("UPDATE support_message SET slack_ts='skip-' || message_id WHERE conversation_id=$1 AND slack_ts='' AND message_id<$2")
        .bind(conversation_id)
        .bind(before_message_id)
        .execute(db)
        .await?;
    Ok(())
}

/// The chat's thread was started: its channel and the parent post's ts.
pub async fn support_set_thread(db: &Db, conversation_id: i64, channel: &str, ts: &str) -> Result<()> {
    sqlx::query("UPDATE support_conversation SET slack_channel=$2, slack_thread_ts=$3 WHERE conversation_id=$1")
        .bind(conversation_id)
        .bind(channel)
        .bind(ts)
        .execute(db)
        .await?;
    Ok(())
}

/// Close or reopen a chat. `false` when there is no such chat, or it is one
/// the person ended (they start a new one; it is not the operator's to reopen).
pub async fn support_set_status(db: &Db, conversation_id: i64, open: bool, operator: &str) -> Result<bool> {
    let n = if open {
        sqlx::query(r#"UPDATE support_conversation SET status='open', closed_at=NULL, closed_by='' WHERE conversation_id=$1 AND status<>'ended'"#)
            .bind(conversation_id)
            .execute(db)
            .await?
    } else {
        sqlx::query(r#"UPDATE support_conversation SET status='closed', closed_at=now(), closed_by=$2 WHERE conversation_id=$1 AND status<>'ended'"#)
            .bind(conversation_id)
            .bind(operator)
            .execute(db)
            .await?
    };
    Ok(n.rows_affected() > 0)
}

/// Take the next chat whose Slack post is due, leased for `lease_secs` so a
/// second notification service skips it. Returns its attempts so far.
pub async fn claim_due_support_slack(db: &Db, lease_secs: i64) -> Result<Option<(SupportConversation, i32)>> {
    let row = sqlx::query(&format!(
        r#"UPDATE support_conversation SET slack_attempts=slack_attempts+1, slack_due_at=now() + make_interval(secs => $1)
           WHERE conversation_id = (SELECT conversation_id FROM support_conversation
                                    WHERE slack_due_at IS NOT NULL AND slack_due_at <= now()
                                    ORDER BY slack_due_at LIMIT 1 FOR UPDATE SKIP LOCKED)
           RETURNING {SUPPORT_COLS}, slack_attempts"#
    ))
    .bind(lease_secs as f64)
    .fetch_optional(db)
    .await?;
    match row {
        Some(r) => Ok(Some((SupportConversation::from_row(&r)?, r.try_get("slack_attempts")?))),
        None => Ok(None),
    }
}

/// How a pass over a chat's Slack thread ended.
pub enum SupportSlackDone<'a> {
    /// Everything owed went. Anything written meanwhile is due straight away.
    Sent,
    /// Try again in this many seconds.
    Retry(&'a str, i64),
    /// Will not go: Slack is not set up, or refused for good. Not owed again
    /// until someone writes.
    Dropped(&'a str),
}

pub async fn finish_support_slack(db: &Db, conversation_id: i64, done: SupportSlackDone<'_>) -> Result<()> {
    let (error, retry_in, sent) = match done {
        SupportSlackDone::Sent => ("", None, true),
        SupportSlackDone::Retry(e, s) => (e, Some(s), false),
        SupportSlackDone::Dropped(e) => (e, None, false),
    };
    sqlx::query(
        r#"UPDATE support_conversation SET slack_error=$2,
             slack_reason = CASE WHEN $4 THEN 'sent' ELSE slack_reason END,
             slack_attempts = CASE WHEN $4 THEN 0 ELSE slack_attempts END,
             slack_due_at = CASE
               WHEN $3::bigint IS NOT NULL THEN now() + make_interval(secs => $3::bigint::float8)
               WHEN $4 AND EXISTS (SELECT 1 FROM support_message m WHERE m.conversation_id=$1 AND m.slack_ts='') THEN now()
               ELSE NULL END
           WHERE conversation_id=$1"#,
    )
    .bind(conversation_id)
    .bind(error)
    .bind(retry_in)
    .bind(sent)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The schema is what makes the feature off for everyone, so that is what
    /// the test reads. A default that drifts to `true` in a later edit would
    /// silently switch it on for every existing workspace at the next migrate.
    #[test]
    fn permissions_empty_uses_role_defaults() {
        let member = parse_permissions("member", false, "");
        assert!(member.plans && !member.credits && member.keys);
        let admin = parse_permissions("admin", false, "");
        assert!(admin.plans && admin.credits && admin.keys);
    }

    #[test]
    fn permissions_readonly_clears_writes() {
        let c = parse_permissions("admin", false, "readonly,plans");
        assert!(!c.plans && !c.credits && !c.keys);
        assert_eq!(c.as_tokens(), vec!["readonly"]);
    }

    #[test]
    fn permissions_explicit_overrides_defaults() {
        let c = parse_permissions("member", false, "credits,keys");
        assert!(!c.plans && c.credits && c.keys);
    }

    #[test]
    fn permissions_owner_always_all() {
        let c = parse_permissions("member", true, "readonly");
        assert!(c.plans && c.credits && c.keys);
    }

    #[test]
    fn sanitize_permissions_drops_unknown_and_readonly_wins() {
        assert_eq!(sanitize_permissions(&["plans".into(), "shell".into()]), "plans");
        assert_eq!(sanitize_permissions(&["plans".into(), "readonly".into()]), "readonly");
        assert_eq!(sanitize_permissions(&[]), "");
    }

    #[test]
    fn connected_logins_default_to_off() {
        let sql = include_str!("../../local-infra/db/public/account.sql");
        let line = sql
            .lines()
            .find(|l| l.trim_start().starts_with("connected_logins"))
            .expect("account.sql must define connected_logins");
        assert!(line.contains("DEFAULT false"), "connected logins must default to off, got: {line}");
        assert!(line.contains("NOT NULL"), "a null would read as neither on nor off: {line}");
    }

    #[test]
    fn schedule_normalisation() {
        assert_eq!(normalize_schedule_time("9:05").unwrap(), "09:05");
        assert_eq!(normalize_schedule_time("").unwrap(), "");
        assert!(normalize_schedule_time("25:00").is_err());
        assert_eq!(normalize_schedule_days("1, 3,1").unwrap(), "1,3");
        assert_eq!(normalize_schedule_days("0,1,2,3,4,5,6").unwrap(), "");
        assert!(normalize_schedule_days("7").is_err());
    }

    #[test]
    fn fires_between_lists_each_run_in_the_window() {
        // Daily at 09:00 New York, from Wed 2026-09-02 12:00 UTC for three days.
        let from = Utc.with_ymd_and_hms(2026, 9, 2, 12, 0, 0).unwrap();
        let fires = fires_between("09:00", "", "America/New_York", from, from + Duration::days(3));
        assert_eq!(fires.len(), 3);
        assert_eq!(fires[0], Utc.with_ymd_and_hms(2026, 9, 2, 13, 0, 0).unwrap());
        assert_eq!(fires[2], Utc.with_ymd_and_hms(2026, 9, 4, 13, 0, 0).unwrap());
        // Mondays only: none in a Wed–Sat window.
        assert!(fires_between("09:00", "1", "America/New_York", from, from + Duration::days(3)).is_empty());
    }

    #[test]
        fn next_fire_respects_days_and_zone() {
        // Wednesday 2026-09-02 12:00 UTC == 07:00 New York.
        let now = Utc.with_ymd_and_hms(2026, 9, 2, 12, 0, 0).unwrap();
        let next = next_fire("09:00", "", "America/New_York", now).unwrap();
        assert_eq!(next, Utc.with_ymd_and_hms(2026, 9, 2, 13, 0, 0).unwrap());
        // Only Mondays (1): the following Monday, 7 Sep.
        let next = next_fire("09:00", "1", "America/New_York", now).unwrap();
        assert_eq!(next, Utc.with_ymd_and_hms(2026, 9, 7, 13, 0, 0).unwrap());
    }

    #[test]
    fn urls_are_redacted() {
        assert_eq!(redact("postgres://u:pw@h:1/db"), "postgres://***@h:1/db");
        assert_eq!(redact("postgres://h/db"), "postgres://h/db");
    }

    #[test]
    fn effort_means_both_how_many_rounds_and_how_far_each_one_looks() {
        // The gap this closes: effort set the number of rounds and nothing
        // else, so "thorough" was six shallow passes over the same results.
        let of = |e: &str| (effort_settings(e).0, effort_pages(e));
        let (quick_rounds, quick_pages) = of("quick");
        let (normal_rounds, normal_pages) = of("normal");
        let (thorough_rounds, thorough_pages) = of("thorough");
        let (most_rounds, most_pages) = of("exhaustive");

        assert!(quick_rounds < normal_rounds && normal_rounds < thorough_rounds && thorough_rounds < most_rounds);
        assert!(quick_pages < normal_pages && normal_pages < thorough_pages && thorough_pages < most_pages);
        // Trying harder has to mean reading more, not only trying again.
        assert!(thorough_pages >= quick_pages * 3, "quick {quick_pages}, thorough {thorough_pages}");
        // Anything unrecognised is the middle, never the most expensive.
        assert_eq!(effort_pages("nonsense"), normal_pages);
    }

    #[test]
    fn an_account_rate_overrides_the_default_only_when_sane() {
        assert_eq!(tokens_to_usd_micros_at(1_000_000, 8.0), 8_000_000);
        assert_eq!(tokens_to_usd_micros_at(250_000, 12.5), 3_125_000);
        assert_eq!(effective_sell_rate(Some(8.0)), 8.0);
        let default = crate::config::sell_usd_per_mtoken();
        assert_eq!(effective_sell_rate(None), default);
        assert_eq!(effective_sell_rate(Some(0.0)), default, "zero is not free runs");
        assert_eq!(effective_sell_rate(Some(f64::NAN)), default);
    }

    #[test]
    fn tokens_price_at_the_sell_rate() {
        // Default $1 / million tokens → 1 µUSD each, $1 for a million.
        assert_eq!(tokens_to_usd_micros(0), 0);
        assert_eq!(tokens_to_usd_micros(-3), 0);
        assert_eq!(tokens_to_usd_micros(1), 1);
        assert_eq!(tokens_to_usd_micros(1_000_000), 1_000_000);
    }

    #[test]
    fn new_accounts_start_with_no_complimentary_budget() {
        let sql = include_str!("../../local-infra/db/public/account_usage.sql");
        let line = sql
            .lines()
            .find(|l| l.trim_start().starts_with("budget_usd_micros"))
            .expect("account_usage.sql must define budget_usd_micros");
        assert!(
            line.contains("DEFAULT 0"),
            "new accounts must buy credits; a complimentary default would let them run for free: {line}"
        );
        assert!(
            sql.contains("credit_usd_micros"),
            "the prepaid wallet column must exist"
        );
        assert!(
            sql.contains("account_usage_credit_nonnegative"),
            "Postgres must reject a negative wallet independently of Rust"
        );
        assert!(
            sql.contains("billed_usd_micros") && sql.contains("account_usage_billed_nonnegative"),
            "customer-attributed spend must be tracked separately and stay nonnegative"
        );
        let execution_sql = include_str!("../../local-infra/db/public/execution.sql");
        assert!(
            execution_sql.contains("execution_one_active_per_account_idx"),
            "two processes must not spend one account wallet concurrently"
        );
    }
}

#[cfg(test)]
mod account_model_tests {
    use super::*;

    #[test]
    fn a_workspaces_choice_outranks_the_installations_for_one_kind_of_plan() {
        let map = |pairs: &[(&str, &str)]| -> HashMap<String, String> { pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        let everyone = map(&[("scrape", "g:all"), ("report.scrape", "g:reports"), ("creeper.scrape", "g:creeper"), ("draft", "g:draft")]);
        // The workspace researches on its own model, and has its own for creeper reports.
        let merged = merge_models(everyone.clone(), map(&[("scrape", "w:all"), ("creeper.scrape", "w:creeper")]));
        let of = |t: &str| crate::agent::models_for_plan_type(&merged, t);
        assert_eq!(of("prospects")["scrape"], "w:all");
        assert_eq!(of("report")["scrape"], "w:all", "its general choice beats everyone's report model");
        assert_eq!(of("creeper")["scrape"], "w:creeper");
        assert_eq!(of("report")["draft"], "g:draft");
        // A workspace with no say gets the installation's, typed and all.
        let merged = merge_models(everyone, HashMap::new());
        assert_eq!(crate::agent::models_for_plan_type(&merged, "report")["scrape"], "g:reports");
        assert_eq!(crate::agent::models_for_plan_type(&merged, "prospects")["scrape"], "g:all");
    }

    #[test]
    fn a_workspaces_own_models_keep_only_real_stages_with_a_choice() {
        let m = parse_account_models(r#"{"scrape":" openrouter:vendor/model ","draft":"","bogus":"x","creeper.scrape":"openai:gpt-9","report.enrich":"x"}"#);
        assert_eq!(m.len(), 2);
        assert_eq!(m["scrape"], "openrouter:vendor/model");
        assert_eq!(m["creeper.scrape"], "openai:gpt-9");
        assert!(parse_account_models("").is_empty());
        assert!(parse_account_models("not json").is_empty());
    }

    /// Against the dev database: an account's own choice wins for its stage,
    /// every other stage and every other account stay on the installation's.
    #[tokio::test]
    #[ignore = "needs the dev database"]
    async fn an_accounts_model_overrides_the_default_for_that_account_only() {
        let Ok(url) = crate::config::database_url() else { return };
        let db = connect(&url, 2).await.unwrap();
        migrate(&db).await.unwrap();
        let id: i64 = sqlx::query_scalar("SELECT account_id FROM account ORDER BY account_id LIMIT 1").fetch_one(&db).await.unwrap();
        let before: String = sqlx::query_scalar("SELECT stage_models FROM account WHERE account_id=$1").bind(id).fetch_one(&db).await.unwrap();
        let everyone = stage_models(&db).await;

        let own: HashMap<String, String> = [("scrape".to_string(), "openrouter:test/own".to_string()), ("draft".to_string(), String::new())].into();
        assert!(set_account_stage_models(&db, id, &own).await.unwrap());
        let now = stage_models_for(&db, id).await;
        assert_eq!(now["scrape"], "openrouter:test/own");
        assert_eq!(now.get("draft"), everyone.get("draft"), "a stage left empty follows everyone's");
        assert_eq!(stage_models_for(&db, -1).await, everyone, "another account is untouched");

        assert!(set_account_stage_models(&db, id, &HashMap::new()).await.unwrap());
        assert_eq!(stage_models_for(&db, id).await, everyone);
        assert!(!set_account_stage_models(&db, -1, &own).await.unwrap());
        sqlx::query("UPDATE account SET stage_models=$2 WHERE account_id=$1").bind(id).bind(before).execute(&db).await.unwrap();
    }
}

#[cfg(test)]
mod kind_permission_tests {
    use super::*;

    #[test]
    fn a_stored_list_keeps_only_real_kinds() {
        assert_eq!(parse_kinds("artifacts, report"), ["artifacts", "report"]);
        // PlanKind::parse maps anything unknown to prospects; that must not
        // turn a typo into a granted permission.
        assert!(parse_kinds("reprot, nonsense").is_empty());
        assert_eq!(parse_kinds("ARTIFACTS,artifacts"), ["artifacts"], "case folded and deduped");
        assert!(parse_kinds("").is_empty());
    }

    #[test]
    fn the_built_in_default_is_the_two_finished_kinds() {
        assert_eq!(DEFAULT_KINDS, ["prospects", "artifacts"]);
        assert!(!DEFAULT_KINDS.contains(&"report"));
        assert!(!DEFAULT_KINDS.contains(&"assets"));
    }
}

#[cfg(test)]
mod purge_tests {
    use super::*;

    /// Against the dev database: a reminder gives an invited person a new
    /// link (the old one stops working) and counts; nobody else can be
    /// reminded; a fresh invitation starts the count again.
    #[tokio::test]
    #[ignore = "needs the dev database"]
    async fn a_reminder_replaces_the_link_and_only_for_an_open_invitation() {
        let db = connect(&crate::config::database_url().unwrap(), 2).await.unwrap();
        migrate(&db).await.unwrap();
        let email = format!("remind-{}@local.test", chrono::Utc::now().timestamp_nanos_opt().unwrap());
        assert!(join_waitlist(&db, &email, "Ada", "", "").await.unwrap());
        let id: i64 = sqlx::query_scalar("SELECT waitlist_id FROM waitlist WHERE email=$1").bind(&email).fetch_one(&db).await.unwrap();
        assert!(remind_signup(&db, id, &sha256_hex("early"), 14).await.unwrap().is_none(), "someone still waiting has no invitation to be reminded of");

        invite_to_signup(&db, &email, "", "ops@huntwell.test", &sha256_hex("first"), 14).await.unwrap();
        let row = remind_signup(&db, id, &sha256_hex("second"), 14).await.unwrap().unwrap();
        assert_eq!((row.status.as_str(), row.reminders, row.reminded_at.is_some()), ("invited", 1, true));
        assert!(signup_invite(&db, &sha256_hex("first")).await.unwrap().is_none());
        assert_eq!(signup_invite(&db, &sha256_hex("second")).await.unwrap().map(|x| x.0), Some(email.clone()));
        assert_eq!(remind_signup(&db, id, &sha256_hex("third"), 14).await.unwrap().unwrap().reminders, 2);

        let again = invite_to_signup(&db, &email, "", "ops@huntwell.test", &sha256_hex("fourth"), 14).await.unwrap();
        assert_eq!((again.reminders, again.reminded_at), (0, None));
        assert!(decline_waitlist(&db, id).await.unwrap());
        assert!(remind_signup(&db, id, &sha256_hex("fifth"), 14).await.unwrap().is_none());
        delete_waitlist(&db, id).await.unwrap();
    }

    /// Against the dev database: free credit lands in the wallet as a grant,
    /// the owner is emailed once, and a repeated payment is neither credited
    /// nor announced twice.
    #[tokio::test]
    #[ignore = "needs the dev database"]
    async fn credit_is_added_once_and_announced_once() {
        let db = connect(&crate::config::database_url().unwrap(), 2).await.unwrap();
        let email = format!("credit-{}@local.test", chrono::Utc::now().timestamp_nanos_opt().unwrap());
        let a: i64 = sqlx::query_scalar("INSERT INTO account (email) VALUES ($1) RETURNING account_id").bind(&email).fetch_one(&db).await.unwrap();

        assert!(apply_credit_grant(&db, a, 100_000_000, "Welcome aboard", "ops@huntwell.test").await.unwrap());
        crate::web::billing::announce_credit(&db, a, 100_000_000, crate::mail::CreditKind::Grant, "Welcome aboard").await;
        let (kind, note, by): (String, String, String) =
            sqlx::query_as("SELECT kind, note, granted_by FROM credit_purchase WHERE account_id=$1").bind(a).fetch_one(&db).await.unwrap();
        assert_eq!((kind.as_str(), note.as_str(), by.as_str()), ("grant", "Welcome aboard", "ops@huntwell.test"));
        assert_eq!(ensure_usage(&db, a).await.unwrap().credits_usd, 100.0);

        // A purchase, then the same payment again (a retry, a repeated webhook).
        assert!(apply_credit_purchase(&db, a, 25_000_000, &format!("pi_test_{a}")).await.unwrap());
        assert!(!apply_credit_purchase(&db, a, 25_000_000, &format!("pi_test_{a}")).await.unwrap());
        assert_eq!(ensure_usage(&db, a).await.unwrap().credits_usd, 125.0);

        let mail: Vec<(String, String, String)> =
            sqlx::query_as("SELECT to_address, kind, subject FROM mail_outbox WHERE account_id=$1").bind(a).fetch_all(&db).await.unwrap();
        assert_eq!(mail, vec![(email.clone(), "credit_grant".into(), "$100.00 in free credit added".into())]);
        purge_account(&db, a).await.unwrap();
    }

    /// Against the dev database: what a run leaves for the next one — rows it
    /// did not get to, and rows it turned away.
    #[tokio::test]
    #[ignore = "needs the dev database"]
    async fn a_run_leaves_its_leftovers_and_its_refusals_for_the_next() {
        let db = connect(&crate::config::database_url().unwrap(), 2).await.unwrap();
        let tag = chrono::Utc::now().timestamp_nanos_opt().unwrap();
        let a: i64 = sqlx::query_scalar("INSERT INTO account (email) VALUES ($1) RETURNING account_id").bind(format!("left-{tag}@local.test")).fetch_one(&db).await.unwrap();
        let plan: i64 = sqlx::query_scalar("INSERT INTO plan (account_id, source) VALUES ($1,'leftovers') RETURNING plan_id").bind(a).fetch_one(&db).await.unwrap();
        let run = create_execution(&db, a, plan, "manual", &serde_json::json!({}), 0).await.unwrap();

        // Leftovers: saved once, read back for the same plan shape only.
        let rows = vec![("k1".to_string(), serde_json::json!({"name": "Jane"})), ("k2".to_string(), serde_json::json!({"name": "Sam"}))];
        save_candidates(&db, plan, "shape-a", &rows).await.unwrap();
        save_candidates(&db, plan, "shape-a", &rows).await.unwrap();
        assert_eq!(load_candidates(&db, plan, "shape-a", 200).await.unwrap().len(), 2);
        assert!(load_candidates(&db, plan, "shape-b", 200).await.unwrap().is_empty());
        drop_candidates(&db, plan, &["k1".to_string()]).await.unwrap();
        assert_eq!(load_candidates(&db, plan, "shape-a", 200).await.unwrap(), vec![serde_json::json!({"name": "Sam"})]);
        // An edited plan saving its first leftovers clears the old plan's.
        save_candidates(&db, plan, "shape-b", &[("k9".to_string(), serde_json::json!({"name": "Pat"}))]).await.unwrap();
        assert!(load_candidates(&db, plan, "shape-a", 200).await.unwrap().is_empty());

        // Sites a search opened for nothing: remembered for the plan as it is.
        pass_over(&db, plan, "shape-b", &["acme.com".to_string(), "list.example".to_string()]).await.unwrap();
        pass_over(&db, plan, "shape-b", &["acme.com".to_string()]).await.unwrap();
        assert_eq!(passed_over(&db, plan, "shape-b", 60).await.unwrap().len(), 2);
        assert!(passed_over(&db, plan, "shape-c", 60).await.unwrap().is_empty());
        unpass(&db, plan, &["list.example".to_string()]).await.unwrap();
        assert_eq!(passed_over(&db, plan, "shape-b", 60).await.unwrap(), vec!["acme.com".to_string()]);
        prune_passed_over(&db, plan, "shape-c").await.unwrap();
        assert!(passed_over(&db, plan, "shape-b", 60).await.unwrap().is_empty(), "an edited plan starts clean");

        // Refusals: remembered under the must-haves they failed, counted on the run.
        turn_away(&db, plan, Some(run), "k1", "Jane (Acme)", "no work email", "work_email", Some(&serde_json::json!({"name": "Jane"}))).await.unwrap();
        // …with their details, for when the must-haves change: not under the same ones.
        assert!(turned_away_under_other(&db, plan, "work_email").await.unwrap().is_empty());
        assert_eq!(turned_away_under_other(&db, plan, "any,work_email,phone").await.unwrap(), vec![("k1".to_string(), serde_json::json!({"name": "Jane"}))]);
        // Turned away again without details: the ones already held are kept.
        turn_away(&db, plan, None, "k1", "Jane (Acme)", "no work email", "work_email", None).await.unwrap();
        assert_eq!(turned_away_under_other(&db, plan, "phone").await.unwrap().len(), 1);
        assert!(turned_away_keys(&db, plan, "work_email").await.unwrap().contains("k1"));
        assert!(turned_away_keys(&db, plan, "work_email,personal_email").await.unwrap().is_empty(), "loosened must-haves let them back");
        assert_eq!(turned_away_labels(&db, plan, "work_email", 40).await.unwrap(), vec!["Jane (Acme)".to_string()]);
        assert_eq!(get_execution(&db, a, run).await.unwrap().unwrap().not_kept, 1);

        // Someone another plan of the workspace already has, and only there.
        let other: i64 = sqlx::query_scalar("INSERT INTO plan (account_id, source) VALUES ($1,'other') RETURNING plan_id").bind(a).fetch_one(&db).await.unwrap();
        sqlx::query("INSERT INTO prospect (account_id, plan_id, source_key, name, company, email, phone) VALUES ($1,$2,'jane','Jane Doe','Acme Inc','jane@acme.com','555 0100')")
            .bind(a)
            .bind(other)
            .execute(&db)
            .await
            .unwrap();
        let k = known_person(&db, a, plan, " jane doe ", "ACME INC").await.unwrap().unwrap();
        assert_eq!((k.email.as_str(), k.phone.as_str()), ("jane@acme.com", "555 0100"));
        assert!(known_person(&db, a, other, "Jane Doe", "Acme Inc").await.unwrap().is_none(), "not from the plan itself");
        assert!(known_person(&db, a + 1_000_000, plan, "Jane Doe", "Acme Inc").await.unwrap().is_none(), "not from another workspace");
        // A queued run would keep the account (and start on a dev server).
        finish_execution(&db, run, "cancelled", None).await.unwrap();
        assert!(matches!(purge_account(&db, a).await.unwrap(), Purge::Done { .. }), "the test's account is removed");
    }

    /// Against the dev database: which design a draft is written to.
    #[tokio::test]
    #[ignore = "needs the dev database"]
    async fn a_draft_is_written_to_the_right_design() {
        let db = connect(&crate::config::database_url().unwrap(), 2).await.unwrap();
        let tag = chrono::Utc::now().timestamp_nanos_opt().unwrap();
        let acct = |e: String| {
            let db = db.clone();
            async move { sqlx::query_scalar::<_, i64>("INSERT INTO account (email) VALUES ($1) RETURNING account_id").bind(e).fetch_one(&db).await.unwrap() }
        };
        let (ws, other) = (acct(format!("c-{tag}@local.test")).await, acct(format!("c-o-{tag}@local.test")).await);
        let plan = |a: i64, name: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, i64>("INSERT INTO plan (account_id, source) VALUES ($1,$2) RETURNING plan_id").bind(a).bind(name).fetch_one(&db).await.unwrap()
            }
        };
        let (plain, own, linked) = (plan(ws, "plain").await, plan(ws, "own").await, plan(ws, "linked").await);
        let d = PlanOutreach { custom: true, design_id: None, brief: "renovated".into(), product: String::new(), rules: String::new() };
        let design = save_outreach_design(&db, ws, None, "Renovated", &d, ws).await.unwrap().unwrap();
        let theirs = save_outreach_design(&db, other, None, "Theirs", &d, other).await.unwrap().unwrap();
        set_plan_outreach(&db, ws, own, &PlanOutreach { custom: true, design_id: None, brief: "own brief".into(), ..Default::default() }).await.unwrap();
        set_plan_outreach(&db, ws, linked, &PlanOutreach { custom: false, design_id: Some(design), ..Default::default() }).await.unwrap();

        let c = |d: Option<i64>, p: Option<i64>| {
            let db = db.clone();
            async move { outreach_campaign(&db, ws, d, p).await.unwrap().map(|c| (c.name, c.plan_id, c.design_id)) }
        };
        assert_eq!(c(None, None).await, None);
        assert_eq!(c(None, Some(plain)).await, None, "a plan with nothing set uses the workspace's settings");
        assert_eq!(c(None, Some(own)).await, Some(("own".into(), Some(own), None)));
        assert_eq!(c(None, Some(linked)).await, Some(("Renovated".into(), None, Some(design))), "a plan using a profile");
        assert_eq!(c(Some(design), Some(own)).await, Some(("Renovated".into(), None, Some(design))), "a picked profile wins over the plan");
        assert_eq!(c(Some(theirs), None).await, None, "another workspace's profile is invisible");
        // Deleting a profile sends the plan that used it back to the workspace's settings.
        assert!(delete_outreach_design(&db, ws, design).await.unwrap());
        assert_eq!(c(None, Some(linked)).await, None);

        for a in [ws, other] {
            purge_account(&db, a).await.unwrap();
        }
    }

    /// Against the dev database (`./local-infra/start.sh`): a deleted account
    /// leaves no row anywhere, and nobody else's data goes with it.
    #[tokio::test]
    #[ignore = "needs the dev database"]
    async fn deleting_an_account_leaves_nothing_behind() {
        let db = connect(&crate::config::database_url().unwrap(), 2).await.unwrap();
        let tag = format!("purge-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap());
        let mk = |who: &str| format!("{who}-{tag}@local.test");
        let q = |sql: &'static str| sqlx::query(sql);
        let id = |email: String| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, i64>("INSERT INTO account (email) VALUES ($1) RETURNING account_id").bind(email).fetch_one(&db).await.unwrap()
            }
        };
        let (gone, mate, other) = (id(mk("gone")).await, id(mk("mate")).await, id(mk("other")).await);

        // Everything the account can own, plus its ties to other workspaces.
        for (sql, a) in [
            ("INSERT INTO plan (account_id, source) VALUES ($1, 'p')", gone),
            ("INSERT INTO plan (account_id, source) VALUES ($1, 'p')", other),
            ("INSERT INTO account_browser (account_id) VALUES ($1)", gone),
            ("INSERT INTO account_usage (account_id) VALUES ($1)", gone),
            ("INSERT INTO billing_event (account_id, event_id, event_type) VALUES ($1, 'evt_'||$1, 't')", gone),
            ("INSERT INTO credit_purchase (account_id, payment_ref, usd_micros) VALUES ($1, 'pi_'||$1, 1)", gone),
            ("INSERT INTO session (account_id, token_hash, expires_at) VALUES ($1, md5($1::text)||md5($1::text), now())", gone),
            ("INSERT INTO mail_outbox (account_id, to_address, subject, html, text) VALUES ($1, 'x', 's', 'h', 't')", gone),
            ("INSERT INTO outreach_profile (account_id) VALUES ($1)", gone),
            ("INSERT INTO api_audit (account_id) VALUES ($1)", gone),
            ("INSERT INTO api_key (account_id, token_hash) VALUES ($1, md5('k'||$1)||md5('k'||$1))", gone),
        ] {
            sqlx::query(sql).bind(a).execute(&db).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let plan: i64 = sqlx::query_scalar("SELECT plan_id FROM plan WHERE account_id=$1").bind(gone).fetch_one(&db).await.unwrap();
        let exe: i64 = sqlx::query_scalar("INSERT INTO execution (account_id, plan_id, status) VALUES ($1,$2,'succeeded') RETURNING execution_id")
            .bind(gone).bind(plan).fetch_one(&db).await.unwrap();
        q("INSERT INTO route_log (execution_id, event) VALUES ($1, 'routed')").bind(exe).execute(&db).await.unwrap();
        q("INSERT INTO prospect (account_id, plan_id, source_key, name) VALUES ($1,$2,'k','n')").bind(gone).bind(plan).execute(&db).await.unwrap();
        q("INSERT INTO asset (account_id, plan_id, source_key, object_key) VALUES ($1,$2,'k','acct/file.pdf')").bind(gone).bind(plan).execute(&db).await.unwrap();
        q("INSERT INTO watched_page (account_id, plan_id, url, url_key) VALUES ($1,$2,'u','u')").bind(gone).bind(plan).execute(&db).await.unwrap();
        q("INSERT INTO slack_outbox (account_id, plan_id, since) VALUES ($1,$2,now())").bind(gone).bind(plan).execute(&db).await.unwrap();
        let o: i64 = sqlx::query_scalar("INSERT INTO outreach (account_id, created_by) VALUES ($1,$1) RETURNING outreach_id").bind(gone).fetch_one(&db).await.unwrap();
        q("INSERT INTO outreach_version (account_id, outreach_id, version, created_by) VALUES ($1,$2,1,$1)").bind(gone).bind(o).execute(&db).await.unwrap();
        // A teammate in the deleted workspace, working in it right now.
        q("INSERT INTO membership (workspace_id, member_id) VALUES ($1,$2)").bind(gone).bind(mate).execute(&db).await.unwrap();
        q("UPDATE account SET active_workspace_id=$1 WHERE account_id=$2").bind(gone).bind(mate).execute(&db).await.unwrap();
        q("INSERT INTO invite (workspace_id, email, invited_by_id, token) VALUES ($1,'x@y.z',$1,'t'||$1)").bind(gone).execute(&db).await.unwrap();
        // The deleted person as a member of someone else's workspace, with a key they made there.
        q("INSERT INTO membership (workspace_id, member_id) VALUES ($1,$2)").bind(other).bind(gone).execute(&db).await.unwrap();
        q("INSERT INTO api_key (account_id, token_hash, created_by) VALUES ($1, md5('o'||$1)||md5('o'||$1), $2)").bind(other).bind(gone).execute(&db).await.unwrap();
        q("INSERT INTO waitlist (email, account_id, status) VALUES ($1,$2,'joined')").bind(mk("gone")).bind(gone).execute(&db).await.unwrap();

        // A run in progress blocks it.
        q("UPDATE execution SET status='running' WHERE execution_id=$1").bind(exe).execute(&db).await.unwrap();
        assert!(matches!(purge_account(&db, gone).await.unwrap(), Purge::Busy(1)));
        q("UPDATE execution SET status='succeeded' WHERE execution_id=$1").bind(exe).execute(&db).await.unwrap();

        match purge_account(&db, gone).await.unwrap() {
            Purge::Done { plans, object_keys, .. } => {
                assert_eq!(plans, 1);
                assert_eq!(object_keys, vec!["acct/file.pdf".to_string()]);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(purge_account(&db, gone).await.unwrap(), Purge::NotFound));

        // Nothing anywhere still points at it.
        let cols: Vec<(String, String)> = sqlx::query_as(
            r#"SELECT table_name::text, column_name::text FROM information_schema.columns
               WHERE table_schema='public' AND column_name IN ('account_id','workspace_id','member_id','created_by','active_workspace_id')"#,
        )
        .fetch_all(&db)
        .await
        .unwrap();
        for (t, c) in cols {
            let n: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {t} WHERE {c}::bigint = $1")).bind(gone).fetch_one(&db).await.unwrap();
            assert_eq!(n, 0, "{t}.{c} still has rows for the deleted account");
        }
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM route_log WHERE execution_id=$1").bind(exe).fetch_one(&db).await.unwrap();
        assert_eq!(n, 0);
        // The teammate is fine, just back in their own workspace; the other workspace keeps its plan.
        let ws: Option<i64> = sqlx::query_scalar("SELECT active_workspace_id FROM account WHERE account_id=$1").bind(mate).fetch_one(&db).await.unwrap();
        assert_eq!(ws, None);
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM plan WHERE account_id=$1").bind(other).fetch_one(&db).await.unwrap();
        assert_eq!(n, 1);

        for a in [mate, other] {
            purge_account(&db, a).await.unwrap();
        }
    }
}
