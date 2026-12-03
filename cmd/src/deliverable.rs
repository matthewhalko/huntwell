//! Whether an address's domain can receive mail at all.
//!
//! One DNS question per domain, asked of the machine's own resolver: does it
//! publish a mail server (MX), or failing that an address a mail server could
//! fall back to (A/AAAA)? A mistyped or lapsed domain answers "no such
//! domain", and a result that carries only that address is not reachable.
//!
//! Only a definite "no" counts. A timeout, a resolver that will not start, an
//! answer that is anything but "this does not exist" — all read as "fine", so
//! a network hiccup never costs a result.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use hickory_resolver::error::ResolveErrorKind;
use hickory_resolver::TokioAsyncResolver;

fn resolver() -> Option<&'static TokioAsyncResolver> {
    static R: OnceLock<Option<TokioAsyncResolver>> = OnceLock::new();
    R.get_or_init(|| TokioAsyncResolver::tokio_from_system_conf().ok()).as_ref()
}

fn cache() -> &'static Mutex<HashMap<String, bool>> {
    static C: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// The domain of the first address in `text`, lower-cased.
pub fn domain_of(text: &str) -> Option<String> {
    let addr = crate::outreach::find_email(text)?;
    let (_, domain) = addr.rsplit_once('@')?;
    Some(domain.trim_end_matches('.').to_ascii_lowercase())
}

/// True only when the resolver said, definitely, that nothing answers for
/// this address's domain. `HUNTWELL_EMAIL_DNS_CHECK=0` switches the check off.
pub async fn cannot_receive(addr: &str) -> bool {
    if crate::config::get("HUNTWELL_EMAIL_DNS_CHECK").is_some_and(|v| matches!(v.trim(), "0" | "off" | "false")) {
        return false;
    }
    let Some(domain) = domain_of(addr) else { return false };
    if let Some(known) = cache().lock().ok().and_then(|c| c.get(&domain).copied()) {
        return known;
    }
    let dead = tokio::time::timeout(Duration::from_secs(6), lookup(&domain)).await.unwrap_or(false);
    if let Ok(mut c) = cache().lock() {
        c.insert(domain, dead);
    }
    dead
}

async fn lookup(domain: &str) -> bool {
    let Some(r) = resolver() else { return false };
    let name = format!("{domain}.");
    match r.mx_lookup(name.as_str()).await {
        Ok(_) => false,
        Err(e) if definitely_none(e.kind()) => match r.lookup_ip(name.as_str()).await {
            Ok(_) => false,
            Err(e) => definitely_none(e.kind()),
        },
        Err(_) => false,
    }
}

/// "No such domain" or "it exists and has no record of this kind" — the
/// resolver's own answers, as opposed to its failing to get one.
fn definitely_none(kind: &ResolveErrorKind) -> bool {
    use hickory_resolver::proto::op::ResponseCode;
    matches!(kind, ResolveErrorKind::NoRecordsFound { response_code: ResponseCode::NXDomain | ResponseCode::NoError, .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_domain_is_read_from_an_address_however_it_is_written() {
        assert_eq!(domain_of("Jane <Jane.Doe@Acme.COM>").as_deref(), Some("acme.com"));
        assert_eq!(domain_of("not an address"), None);
    }

    /// Asks real DNS, so it is not part of the ordinary run.
    #[tokio::test]
    #[ignore = "needs the network"]
    async fn a_real_domain_receives_mail_and_a_made_up_one_does_not() {
        assert!(!cannot_receive("someone@gmail.com").await);
        assert!(cannot_receive("someone@no-such-domain-huntwell-test-7f3a9c.com").await);
        assert!(!cannot_receive("not an address").await);
    }
}
