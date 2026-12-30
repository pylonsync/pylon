//! Limits on the streaming function calls that run at the same time.
//!
//! A streaming call goes on after its client leaves, so that the client can
//! resume it. The slot belongs to the call, and frees when the function ends.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use pylon_auth::AuthContext;

/// Streaming calls of one user at once. Several open tabs with an AI reply in
/// each fit in it.
const DEFAULT_PER_USER: u32 = 16;
pub(super) const PER_USER_ENV: &str = "PYLON_STREAM_PER_USER_MAX";

/// Who a streaming call counts for. `None` when nobody can be told apart: an
/// anonymous call from an address that many users share, or the operator.
pub(super) fn call_owner(auth: &AuthContext, ip: IpAddr) -> Option<CallOwner> {
    if auth.is_admin && auth.user_id.is_none() {
        return None;
    }
    let shared = crate::ip_limit::is_shared_address(ip);
    match auth.user_id.as_deref() {
        Some(user) if !auth.is_guest || shared => Some(CallOwner {
            key: user.to_string(),
            anonymous: auth.is_guest,
        }),
        _ if shared => None,
        _ => Some(CallOwner {
            key: format!("ip:{}", crate::ip_limit::client_key(ip)),
            anonymous: true,
        }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CallOwner {
    pub(super) key: String,
    /// An address can stand for more than one person, so it gets twice the
    /// limit of a user.
    anonymous: bool,
}

pub(super) struct RunningCalls {
    held: Mutex<HashMap<String, u32>>,
    per_user: u32,
}

impl RunningCalls {
    pub(super) fn from_env() -> Arc<Self> {
        let per_user = std::env::var(PER_USER_ENV)
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_PER_USER);
        Self::new(per_user)
    }

    fn new(per_user: u32) -> Arc<Self> {
        Arc::new(Self {
            held: Mutex::new(HashMap::new()),
            per_user,
        })
    }

    /// A slot for one call, or the limit that is reached.
    pub(super) fn acquire(
        self: &Arc<Self>,
        owner: Option<&CallOwner>,
    ) -> Result<Option<CallSlot>, u32> {
        let Some(owner) = owner else {
            return Ok(None);
        };
        let limit = if owner.anonymous {
            self.per_user.saturating_mul(2)
        } else {
            self.per_user
        };
        let mut held = self.held.lock().unwrap();
        let running = held.get(&owner.key).copied().unwrap_or(0);
        if running >= limit {
            return Err(limit);
        }
        held.insert(owner.key.clone(), running + 1);
        Ok(Some(CallSlot {
            calls: Arc::clone(self),
            key: owner.key.clone(),
        }))
    }
}

pub(super) struct CallSlot {
    calls: Arc<RunningCalls>,
    key: String,
}

impl Drop for CallSlot {
    fn drop(&mut self) {
        let mut held = self.calls.held.lock().unwrap();
        if let Some(running) = held.get_mut(&self.key) {
            *running -= 1;
            if *running == 0 {
                held.remove(&self.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_user_has_their_own_limit_and_a_finished_call_frees_its_slot() {
        let calls = RunningCalls::new(2);
        let ip: IpAddr = "8.8.8.8".parse().unwrap();
        let ann = call_owner(&AuthContext::authenticated("ann".into()), ip);
        let bob = call_owner(&AuthContext::authenticated("bob".into()), ip);
        let first = calls.acquire(ann.as_ref()).ok().unwrap();
        let _second = calls.acquire(ann.as_ref()).ok().unwrap();
        assert_eq!(calls.acquire(ann.as_ref()).err(), Some(2));
        assert!(calls.acquire(bob.as_ref()).is_ok());
        drop(first);
        assert!(calls.acquire(ann.as_ref()).is_ok());
    }

    #[test]
    fn a_proxy_address_does_not_make_all_anonymous_callers_one() {
        let anonymous = AuthContext::anonymous();
        assert_eq!(call_owner(&anonymous, "10.0.0.1".parse().unwrap()), None);
        assert_eq!(call_owner(&anonymous, "104.16.0.1".parse().unwrap()), None);
        let owner = call_owner(&anonymous, "8.8.8.8".parse().unwrap()).unwrap();
        assert!(owner.anonymous);
        assert_eq!(owner.key, "ip:8.8.8.8");
    }
}
