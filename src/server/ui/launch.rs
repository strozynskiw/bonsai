//! One-time launch codes for `bonsai web`.
//!
//! The browser is opened on `/#launch=<code>` instead of a URL carrying the
//! bearer token. The fragment never reaches the server in a request line, and
//! the code is single-use and short-lived, so the copy left in browser history
//! or a process list is worthless once the page has redeemed it.
//!
//! A signed-in page also asks for a code to survive its next reload. It keeps
//! that code, never the token, in the tab's session storage. Codes live in this
//! process only, so they end with the server.
use std::{
    fmt,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::Result;

/// How long an unredeemed launch code stays valid.
pub(crate) const LAUNCH_TTL: Duration = Duration::from_secs(120);

/// How long a signed-in tab can wait before its reload asks for a token again.
const RELOAD_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Outstanding codes kept at once; the oldest makes room for a new one.
const MAX_PENDING: usize = 32;

/// Holds the outstanding codes and the tokens they unlock.
#[derive(Debug, Default)]
pub(crate) struct LaunchCodes(Mutex<Vec<Pending>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    /// The sign-in link. Only the newest one works.
    Link,
    /// The next reload of one signed-in tab.
    Reload,
}

struct Pending {
    purpose: Use,
    digest: blake3::Hash,
    token: String,
    expires: Instant,
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending")
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

impl LaunchCodes {
    /// Issues the code of a sign-in link for `token`, replacing any earlier link.
    ///
    /// # Errors
    /// Fails when OS randomness is unavailable.
    pub(crate) fn issue(&self, token: String) -> Result<String> {
        self.issue_for(Use::Link, token, LAUNCH_TTL)
    }

    /// Issues a code that signs a page in again after a reload.
    ///
    /// # Errors
    /// Fails when OS randomness is unavailable.
    pub(crate) fn issue_reload(&self, token: String) -> Result<String> {
        self.issue_for(Use::Reload, token, RELOAD_TTL)
    }

    fn issue_for(&self, purpose: Use, token: String, ttl: Duration) -> Result<String> {
        let code = crate::server::auth::random_id()?;
        let now = Instant::now();
        let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|entry| {
            entry.expires > now && (purpose == Use::Reload || entry.purpose == Use::Reload)
        });
        if pending.len() == MAX_PENDING {
            pending.remove(0);
        }
        pending.push(Pending {
            purpose,
            digest: blake3::hash(code.as_bytes()),
            token,
            expires: now + ttl,
        });
        Ok(code)
    }

    /// Exchanges a matching, unexpired code for its token exactly once.
    pub(crate) fn redeem(&self, code: &str) -> Option<String> {
        let digest = blake3::hash(code.as_bytes());
        let now = Instant::now();
        let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|entry| entry.expires > now);
        // blake3::Hash equality is constant-time.
        let index = pending.iter().position(|entry| entry.digest == digest)?;
        Some(pending.remove(index).token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_redeems_once() {
        let codes = LaunchCodes::default();
        let code = codes.issue("secret".into()).unwrap();
        assert_eq!(codes.redeem("wrong"), None);
        assert_eq!(codes.redeem(&code).as_deref(), Some("secret"));
        assert_eq!(codes.redeem(&code), None);
    }

    #[test]
    fn an_expired_code_is_dropped() {
        let codes = LaunchCodes::default();
        let code = codes
            .issue_for(Use::Link, "secret".into(), Duration::ZERO)
            .unwrap();
        assert_eq!(codes.redeem(&code), None);
    }

    #[test]
    fn a_new_code_replaces_the_old_one() {
        let codes = LaunchCodes::default();
        let old = codes.issue("a".into()).unwrap();
        let new = codes.issue("b".into()).unwrap();
        assert_eq!(codes.redeem(&old), None);
        assert_eq!(codes.redeem(&new).as_deref(), Some("b"));
    }

    #[test]
    fn debug_output_never_shows_the_token() {
        let codes = LaunchCodes::default();
        codes.issue("secret".into()).unwrap();
        assert!(!format!("{codes:?}").contains("secret"));
    }

    #[test]
    fn tabs_hold_their_own_codes_and_the_oldest_makes_room() {
        let codes = LaunchCodes::default();
        let first = codes.issue_reload("first".into()).unwrap();
        let second = codes.issue_reload("second".into()).unwrap();
        for _ in 2..=MAX_PENDING {
            codes.issue_reload("other".into()).unwrap();
        }
        assert_eq!(codes.redeem(&first), None);
        assert_eq!(codes.redeem(&second).as_deref(), Some("second"));
    }
}
