//! Support chat: what the website, the admin and the notification service share.
//!
//! Someone writes from the bubble on the site or in the app (`web::support`);
//! the operator answers in admin → Support (`admin::api`) or in the chat's
//! Slack thread (`slack`). What the person writes is posted to Slack by the
//! notification service, never inline: the website must answer the person
//! whatever Slack is doing. A reply typed in Slack reaches the website through
//! Slack's Events API. A reply reaches the person in the bubble, and by email
//! when they are no longer on the page.

pub mod slack;

use anyhow::Result;
use chrono::{Duration, Utc};

use crate::store::{self, Db, SupportConversation};

/// A reply is emailed too when the person has not had the chat open for this
/// long. Under it they are watching the bubble, and an email would be noise.
const AWAY_SECONDS: i64 = 120;

/// A visitor's key to their chat: `hwc_` and 192 random bits.
pub fn new_token() -> String {
    let mut b = [0u8; 24];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut b);
    format!("hwc_{}", hex::encode(b))
}

/// Where the person picks the chat up again. Signed in: the app, which knows
/// them. A visitor: the site, with their token after `#` so it never reaches
/// a server log.
pub fn customer_link(c: &SupportConversation) -> Option<String> {
    let base = crate::mail::link_base();
    if c.account_id.is_some() {
        return Some(format!("{base}/app#support"));
    }
    let token = crate::web::signing::open_secret(&c.token_sealed)?;
    Some(format!("{base}/#support={token}"))
}

/// Email a reply when the person is not watching the chat. `true` if queued.
pub async fn email_reply_if_away(db: &Db, c: &SupportConversation, reply: &str) -> Result<bool> {
    let away = c.customer_seen_at.map_or(true, |t| Utc::now() - t > Duration::seconds(AWAY_SECONDS));
    if !away {
        return Ok(false);
    }
    let Some(link) = customer_link(c) else {
        tracing::warn!(conversation_id = c.conversation_id, "support reply not emailed: the chat's link could not be opened on this server");
        return Ok(false);
    };
    let msg = crate::mail::support_reply(&c.name, reply, &link);
    store::queue_mail(db, c.account_id, &c.email, "support_reply", &msg).await?;
    store::support_reply_emailed(db, c.conversation_id).await?;
    Ok(true)
}

/// A reply nobody was emailed about is emailed once it has sat unread this
/// long: they were on the page when it was written, so `email_reply_if_away`
/// held back, and then they left before the bubble showed it.
const UNSEEN_SECONDS: i64 = 300;

/// A reply still unread is worth a reminder after each of these: half an hour
/// on, then once more at half a day. Shortest first.
pub const REMIND_AFTER_MINUTES: [i64; 2] = [30, 12 * 60];

/// The notification service's pass over replies people have not read: the
/// ones never emailed, then the ones due a reminder. Each chat is claimed
/// in the query that finds it, so a pass that fails midway does not resend.
pub async fn remind(db: &Db) {
    let unseen = store::claim_support_unseen(db, UNSEEN_SECONDS).await.unwrap_or_else(|e| {
        tracing::warn!("support: looking for unread replies: {e:#}");
        Vec::new()
    });
    for c in unseen {
        send_unread(db, &c, false).await;
    }
    for after in REMIND_AFTER_MINUTES {
        let waiting = store::claim_support_reminders(db, after).await.unwrap_or_else(|e| {
            tracing::warn!("support: looking for replies to remind of: {e:#}");
            Vec::new()
        });
        for c in waiting {
            send_unread(db, &c, true).await;
        }
    }
}

async fn send_unread(db: &Db, c: &SupportConversation, reminder: bool) {
    let replies = store::support_unread_replies(db, c.conversation_id).await.unwrap_or_default();
    // Read in the meantime: nothing to say.
    if replies.is_empty() {
        return;
    }
    let Some(link) = customer_link(c) else {
        tracing::warn!(conversation_id = c.conversation_id, "support reply not emailed: the chat's link could not be opened on this server");
        return;
    };
    let (kind, msg) = if reminder {
        ("support_reminder", crate::mail::support_reminder(&c.name, &replies, &link))
    } else {
        ("support_reply", crate::mail::support_reply(&c.name, &replies.join("\n\n"), &link))
    };
    match store::queue_mail(db, c.account_id, &c.email, kind, &msg).await {
        Ok(_) => tracing::info!(conversation_id = c.conversation_id, reminder, replies = replies.len(), "unread support reply emailed"),
        Err(e) => tracing::warn!(conversation_id = c.conversation_id, "unread support reply not emailed: {e:#}"),
    }
}

fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    format!("{}…", s.chars().take(max).collect::<String>().trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the dev database: a reply the person never saw is emailed once
    /// after a few minutes, they are reminded once after half a day, and
    /// nothing is sent for a reply they have read.
    #[tokio::test]
    #[ignore = "needs the dev database"]
    async fn an_unread_reply_is_emailed_then_reminded_once() {
        let db = store::connect(&crate::config::database_url().unwrap(), 2).await.unwrap();
        let tag = Utc::now().timestamp_nanos_opt().unwrap();
        let email = format!("unread-{tag}@local.test");
        let acc: i64 = sqlx::query_scalar("INSERT INTO account (email) VALUES ($1) RETURNING account_id").bind(&email).fetch_one(&db).await.unwrap();
        // They wrote, were on the page (seen 10 minutes ago), and left; the answer came 8 minutes ago.
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO support_conversation (account_id, email, name, customer_seen_at) VALUES ($1,$2,'Ada', now()-interval '10 minutes') RETURNING conversation_id",
        )
        .bind(acc)
        .bind(&email)
        .fetch_one(&db)
        .await
        .unwrap();
        let say = |who: &'static str, body: &'static str, ago: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query(&format!("INSERT INTO support_message (conversation_id, author, body, created_at) VALUES ($1,$2,$3, now()-interval '{ago}')"))
                    .bind(id)
                    .bind(who)
                    .bind(body)
                    .execute(&db)
                    .await
                    .unwrap();
            }
        };
        say("customer", "Does it do X?", "11 minutes").await;
        say("operator", "Yes, it does.", "8 minutes").await;
        let mailed = |kind: &'static str| {
            let (db, email) = (db.clone(), email.clone());
            async move {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM mail_outbox WHERE to_address=$1 AND kind=$2").bind(email).bind(kind).fetch_one(&db).await.unwrap()
            }
        };

        remind(&db).await;
        remind(&db).await;
        assert_eq!(mailed("support_reply").await, 1, "emailed once, a few minutes on");
        assert_eq!(mailed("support_reminder").await, 0, "too soon to remind");

        // Half an hour on it is still unread: the first reminder.
        sqlx::query("UPDATE support_message SET created_at=now()-interval '40 minutes' WHERE conversation_id=$1 AND author='operator'").bind(id).execute(&db).await.unwrap();
        sqlx::query("UPDATE support_conversation SET customer_seen_at=now()-interval '45 minutes' WHERE conversation_id=$1").bind(id).execute(&db).await.unwrap();
        remind(&db).await;
        remind(&db).await;
        assert_eq!(mailed("support_reminder").await, 1, "reminded once at half an hour");
        sqlx::query("UPDATE support_conversation SET reply_reminded_at=now()-interval '12 hours 20 minutes' WHERE conversation_id=$1").bind(id).execute(&db).await.unwrap();

        // Half a day later, still unread: the second and last, carrying the answer.
        sqlx::query("UPDATE support_message SET created_at=now()-interval '13 hours' WHERE conversation_id=$1 AND author='operator'").bind(id).execute(&db).await.unwrap();
        sqlx::query("UPDATE support_conversation SET customer_seen_at=now()-interval '14 hours', reply_emailed_at=now()-interval '13 hours' WHERE conversation_id=$1").bind(id).execute(&db).await.unwrap();
        remind(&db).await;
        say("operator", "Anything else?", "6 minutes").await;
        remind(&db).await;
        assert_eq!(mailed("support_reminder").await, 2, "one more at half a day, however many replies follow");
        let text: String = sqlx::query_scalar("SELECT text FROM mail_outbox WHERE to_address=$1 AND kind='support_reminder' ORDER BY mail_id DESC LIMIT 1").bind(&email).fetch_one(&db).await.unwrap();
        assert!(text.contains("Yes, it does.") && text.contains("/app#support"), "{text}");
        assert_eq!(mailed("support_reply").await, 2, "the later reply is emailed in its own right");

        // Read: nothing more, now or later.
        store::support_customer_seen(&db, id).await.unwrap();
        sqlx::query("UPDATE support_conversation SET reply_emailed_at=NULL, reply_reminded_at=NULL WHERE conversation_id=$1").bind(id).execute(&db).await.unwrap();
        remind(&db).await;
        assert_eq!((mailed("support_reply").await, mailed("support_reminder").await), (2, 2));

        // A reply emailed at once (they were away) is not emailed again five minutes on.
        sqlx::query("UPDATE support_conversation SET customer_seen_at=now()-interval '20 minutes' WHERE conversation_id=$1").bind(id).execute(&db).await.unwrap();
        say("operator", "One more thing.", "7 minutes").await;
        sqlx::query("UPDATE support_conversation SET reply_emailed_at=now()-interval '5 minutes 30 seconds' WHERE conversation_id=$1").bind(id).execute(&db).await.unwrap();
        remind(&db).await;
        assert_eq!(mailed("support_reply").await, 2);

        // Met for the first time a day late (as on the day this shipped): one reminder, not one per step.
        sqlx::query("DELETE FROM mail_outbox WHERE to_address=$1").bind(&email).execute(&db).await.unwrap();
        sqlx::query("UPDATE support_message SET created_at=now()-interval '1 day' WHERE conversation_id=$1 AND author='operator'").bind(id).execute(&db).await.unwrap();
        sqlx::query("UPDATE support_conversation SET customer_seen_at=now()-interval '2 days', reply_emailed_at=now(), reply_reminded_at=NULL WHERE conversation_id=$1").bind(id).execute(&db).await.unwrap();
        remind(&db).await;
        remind(&db).await;
        assert_eq!(mailed("support_reminder").await, 1);

        sqlx::query("DELETE FROM mail_outbox WHERE to_address=$1").bind(&email).execute(&db).await.unwrap();
        sqlx::query("DELETE FROM support_conversation WHERE conversation_id=$1").bind(id).execute(&db).await.unwrap();
        sqlx::query("DELETE FROM account WHERE account_id=$1").bind(acc).execute(&db).await.unwrap();
    }

    #[test]
    fn a_visitor_token_is_long_and_marked() {
        let t = new_token();
        assert!(t.starts_with("hwc_") && t.len() == 52 && t[4..].chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(t, new_token());
    }
}
