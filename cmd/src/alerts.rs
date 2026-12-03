//! Operator alerts: a Slack message to the operators' own channel when
//! something happens on the installation (admin → Alerts). One incoming
//! webhook per event, so each can go to its own channel, or nowhere.
//!
//! The website queues (`queue`), the notification service sends (`drain`),
//! like the mail: a sign-up never waits on Slack and a Slack outage loses
//! nothing. Each webhook is sealed in `control_setting` and only ever shown
//! as `slack::hint`. Everything a person typed is `slack::escape`d here.

use crate::slack;
use crate::store::{self, Db};

/// The events an alert can be set for: id, name, and what sets it off.
pub const EVENTS: &[(&str, &str, &str)] = &[
    ("signup", "New sign-up", "Someone creates an account."),
    ("signin", "Sign-in", "Someone signs in to the app. Every sign-in posts, so this one is busy."),
    ("waitlist", "Waitlist request", "Someone asks to join the waitlist."),
    ("credit", "Credit bought", "A workspace pays for credit, by hand or by auto-reload."),
];

pub fn known(event: &str) -> bool {
    EVENTS.iter().any(|(id, _, _)| *id == event)
}

pub fn setting(event: &str) -> String {
    format!("alert_hook_{event}")
}

/// Queue an alert when its event has a webhook. Never fails its caller: an
/// alert is a courtesy to the operators, not part of what the person did.
pub async fn queue(db: &Db, event: &str, text: String) {
    debug_assert!(known(event));
    match store::get_setting(db, &setting(event)).await {
        Ok(Some(hook)) if !hook.trim().is_empty() => {
            if let Err(e) = store::queue_operator_alert(db, event, &text).await {
                tracing::warn!("alert {event} not queued: {e:#}");
            }
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("alert {event}: reading its webhook: {e:#}"),
    }
}

/// "Name (email)", escaped; the name left out when there is none.
pub fn who(name: &str, email: &str) -> String {
    let (name, email) = (slack::escape(name.trim()), slack::escape(email.trim()));
    if name.is_empty() {
        email
    } else {
        format!("{name} ({email})")
    }
}

pub fn signup_text(name: &str, email: &str, how: &str) -> String {
    format!(":tada: *New sign-up:* {}\n{}", who(name, email), slack::escape(how))
}

pub fn signin_text(name: &str, email: &str) -> String {
    format!(":key: *Signed in:* {}", who(name, email))
}

pub fn waitlist_text(name: &str, email: &str, note: &str) -> String {
    let note = note.trim();
    let quoted = if note.is_empty() { String::new() } else { format!("\n> {}", slack::escape(&note.replace('\n', " "))) };
    format!(":wave: *Waitlist request:* {}{quoted}", who(name, email))
}

pub fn credit_text(name: &str, email: &str, usd: f64, auto: bool) -> String {
    format!(":moneybag: *Credit bought:* ${usd:.2} by {}{}", who(name, email), if auto { " (auto-reload)" } else { "" })
}

pub fn body(text: &str) -> serde_json::Value {
    serde_json::json!({ "text": text, "unfurl_links": false, "unfurl_media": false })
}

/// Send what is owed. An event whose webhook was removed since is dropped.
pub async fn drain(db: &Db) {
    use crate::notification::{backoff_seconds, CLAIM_LEASE_SECONDS, MAX_ATTEMPTS};
    loop {
        let (id, event, text, attempts) = match store::claim_due_operator_alert(db, CLAIM_LEASE_SECONDS).await {
            Ok(Some(a)) => a,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!("claiming due alerts: {e:#}");
                return;
            }
        };
        let sealed = store::get_setting(db, &setting(&event)).await.ok().flatten().unwrap_or_default();
        if sealed.trim().is_empty() {
            let _ = store::finish_operator_alert(db, id).await;
            continue;
        }
        let Some(url) = slack::open_webhook(&sealed) else {
            tracing::warn!("alert {event}: its saved webhook can't be read on this server; paste it again in the admin");
            let _ = store::finish_operator_alert(db, id).await;
            continue;
        };
        match slack::send(&url, &body(&text)).await {
            Ok(()) => {
                let _ = store::finish_operator_alert(db, id).await;
            }
            Err(slack::SendError::Retry(why, wait)) if attempts < MAX_ATTEMPTS => {
                let _ = store::retry_operator_alert(db, id, &why, wait.unwrap_or_else(|| backoff_seconds(attempts))).await;
            }
            Err(slack::SendError::Retry(why, _)) | Err(slack::SendError::Permanent(why)) => {
                tracing::warn!("alert {event} dropped: {why}");
                let _ = store::set_setting(db, &format!("alert_error_{event}"), &why).await;
                let _ = store::finish_operator_alert(db, id).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_person_typed_cannot_become_slack_markup() {
        let t = signup_text("<!channel> Eve", "eve@x.example", "Open sign-up");
        assert!(t.contains("&lt;!channel&gt; Eve (eve@x.example)") && !t.contains("<!"));
        let w = waitlist_text("", "a@b.c", "hi <https://evil.example|click>\nsecond");
        assert!(w.contains("a@b.c\n> hi &lt;https://evil.example|click&gt; second"));
        assert_eq!(waitlist_text("Al", "a@b.c", " "), ":wave: *Waitlist request:* Al (a@b.c)");
        assert!(credit_text("Al", "a@b.c", 25.0, true).contains("$25.00 by Al (a@b.c) (auto-reload)"));
    }

    #[test]
    fn every_event_has_its_own_setting() {
        let mut keys: Vec<String> = EVENTS.iter().map(|(id, _, _)| setting(id)).collect();
        keys.dedup();
        assert_eq!(keys.len(), EVENTS.len());
        assert!(known("signup") && !known("nope"));
    }
}
