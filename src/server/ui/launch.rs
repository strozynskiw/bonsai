//! One-time launch codes for `bonsai web`.
//!
//! The browser is opened on `/#launch=<code>` instead of a URL carrying the
//! bearer token. The fragment never reaches the server in a request line, and
//! the code is single-use and short-lived, so the copy left in browser history
//! or a process list is worthless once the page has redeemed it.
use std::{
    fmt,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::Result;

/// How long an unredeemed launch code stays valid.
pub(crate) const LAUNCH_TTL: Duration = Duration::from_secs(120);

/// Holds at most one outstanding launch code and the token it unlocks.
#[derive(Debug, Default)]
pub(crate) struct LaunchCodes(Mutex<Option<Pending>>);

struct Pending {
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
    /// Issues a fresh code for `token`, replacing any outstanding one.
    ///
    /// # Errors
    /// Fails when OS randomness is unavailable.
    pub(crate) fn issue(&self, token: String) -> Result<String> {
        self.issue_for(token, LAUNCH_TTL)
    }

    fn issue_for(&self, token: String, ttl: Duration) -> Result<String> {
        let code = crate::server::auth::random_id()?;
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Pending {
            digest: blake3::hash(code.as_bytes()),
            token,
            expires: Instant::now() + ttl,
        });
        Ok(code)
    }

    /// Exchanges a matching, unexpired code for its token exactly once.
    pub(crate) fn redeem(&self, code: &str) -> Option<String> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let pending = slot.as_ref()?;
        if Instant::now() >= pending.expires {
            *slot = None;
            return None;
        }
        // blake3::Hash equality is constant-time.
        if blake3::hash(code.as_bytes()) != pending.digest {
            return None;
        }
        slot.take().map(|pending| pending.token)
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
        let code = codes.issue_for("secret".into(), Duration::ZERO).unwrap();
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
}
