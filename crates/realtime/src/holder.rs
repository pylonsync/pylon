//! Who a subscriber id belongs to.
//!
//! Several connections can use one subscriber id, and a module's
//! `authorize_subscribe` can admit callers other than the player it stands
//! for (spectators, say). When the player moves to another shard, its new
//! ticket goes only to the connections of the same caller.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::{ShardAuth, SubscriberId};

/// How long a shard remembers the holder of an id with no connection.
const DEPARTED_TTL: Duration = Duration::from_secs(600);

/// Most departed holders a shard remembers.
const MAX_DEPARTED: usize = 16 * 1024;

impl ShardAuth {
    /// The user this caller is: the ticket's when it names one, else the
    /// session's.
    pub fn holder_user(&self) -> Option<&str> {
        self.ticket
            .as_ref()
            .and_then(|t| t.user_id.as_deref())
            .or(self.user_id.as_deref())
    }

    /// Whether this caller's own credentials name `id`: a ticket for it, or
    /// a session of that user.
    pub fn owns(&self, id: &SubscriberId) -> bool {
        self.ticket.is_some() || self.user_id.as_deref() == Some(id.as_str())
    }
}

/// The caller a subscriber id belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct Holder {
    pub user_id: Option<String>,
    /// It joined with a ticket.
    #[serde(default)]
    pub ticket: bool,
    #[serde(default)]
    pub admin: bool,
}

impl Holder {
    pub fn of(auth: &ShardAuth) -> Self {
        Self {
            user_id: auth.holder_user().map(str::to_string),
            ticket: auth.ticket.is_some(),
            admin: auth.is_admin,
        }
    }

    /// Whether `auth` is the caller `holder` describes. With no known
    /// holder, it is one whose own credentials name `id`.
    pub fn admits(holder: Option<&Holder>, id: &SubscriberId, auth: &ShardAuth) -> bool {
        match holder {
            None => auth.owns(id),
            Some(h) if h.user_id.is_some() => h.user_id.as_deref() == auth.holder_user(),
            // No user: the same kind of caller.
            Some(h) => *h == Holder::of(auth),
        }
    }
}

/// The auth that holds `id` among `auths`, oldest first: a ticket for the
/// id, then a session of that user, then the latest other caller.
pub(crate) fn holder_among<'a>(
    id: &SubscriberId,
    auths: impl Iterator<Item = &'a ShardAuth>,
) -> Option<&'a ShardAuth> {
    // `max_by_key` returns the last of equal elements, so the latest wins.
    auths.max_by_key(|a| rank(id, a))
}

fn rank(id: &SubscriberId, auth: &ShardAuth) -> u8 {
    if auth.ticket.is_some() {
        2
    } else {
        u8::from(auth.owns(id))
    }
}

/// The holders of ids whose last connection ended, so a player whose
/// connection is down when it moves still gets its ticket.
#[derive(Default)]
pub(crate) struct Departed(HashMap<SubscriberId, (ShardAuth, Instant)>);

impl Departed {
    pub(crate) fn insert(&mut self, id: &SubscriberId, auth: &ShardAuth) {
        self.insert_at(id, auth, Instant::now());
    }

    fn insert_at(&mut self, id: &SubscriberId, auth: &ShardAuth, now: Instant) {
        if let Some((known, at)) = self.0.get(id) {
            // Another caller that used the id later does not take it over.
            let live = now.duration_since(*at) < DEPARTED_TTL;
            if live && rank(id, known) > rank(id, auth) {
                return;
            }
        } else if self.0.len() >= MAX_DEPARTED {
            self.0
                .retain(|_, (_, at)| now.duration_since(*at) < DEPARTED_TTL);
            if self.0.len() >= MAX_DEPARTED {
                return;
            }
        }
        self.0.insert(id.clone(), (auth.clone(), now));
    }

    pub(crate) fn get(&self, id: &SubscriberId) -> Option<&ShardAuth> {
        self.0
            .get(id)
            .filter(|(_, at)| at.elapsed() < DEPARTED_TTL)
            .map(|(auth, _)| auth)
    }

    pub(crate) fn remove(&mut self, id: &SubscriberId) {
        self.0.remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(user: &str) -> ShardAuth {
        ShardAuth {
            user_id: Some(user.into()),
            ..Default::default()
        }
    }

    fn ticket(user: Option<&str>) -> ShardAuth {
        ShardAuth {
            ticket: Some(crate::ShardTicket {
                shard: "west".into(),
                sid: "p1".into(),
                user_id: user.map(str::to_string),
                exp: u64::MAX,
                iat: 0,
                claims: serde_json::Value::Null,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn the_holder_is_the_caller_whose_credentials_name_the_id() {
        let p1 = SubscriberId::new("p1");
        let pick = |auths: &[ShardAuth]| {
            holder_among(&p1, auths.iter()).map(|a| (a.ticket.is_some(), a.user_id.clone()))
        };
        assert_eq!(pick(&[]), None);
        // A later connection of another user does not take the id over.
        assert_eq!(
            pick(&[session("p1"), session("mallory")]),
            Some((false, Some("p1".into())))
        );
        assert_eq!(
            pick(&[ticket(Some("u")), session("mallory")]),
            Some((true, None))
        );
        // Between equals, the latest.
        assert_eq!(
            pick(&[session("a"), session("b")]),
            Some((false, Some("b".into())))
        );
    }

    #[test]
    fn only_the_same_caller_is_admitted() {
        let p1 = SubscriberId::new("p1");
        let user = Holder::of(&ticket(Some("alice")));
        assert!(Holder::admits(Some(&user), &p1, &session("alice")));
        assert!(!Holder::admits(Some(&user), &p1, &session("mallory")));
        assert!(!Holder::admits(Some(&user), &p1, &ShardAuth::default()));
        let guest = Holder::of(&ticket(None));
        assert!(Holder::admits(Some(&guest), &p1, &ticket(None)));
        assert!(!Holder::admits(Some(&guest), &p1, &ShardAuth::default()));
        assert!(Holder::admits(None, &p1, &session("p1")));
        assert!(!Holder::admits(None, &p1, &session("mallory")));
        assert!(!Holder::admits(None, &p1, &ShardAuth::default()));
    }

    #[test]
    fn a_departed_holder_is_kept_for_a_while() {
        let p1 = SubscriberId::new("p1");
        let mut d = Departed::default();
        d.insert(&p1, &session("p1"));
        d.insert(&p1, &session("mallory"));
        assert_eq!(d.get(&p1).unwrap().user_id.as_deref(), Some("p1"));
        d.remove(&p1);
        assert!(d.get(&p1).is_none());
    }
}
