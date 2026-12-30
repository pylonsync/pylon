//! Who a subscriber id belongs to.
//!
//! Several connections can use one subscriber id, and a module's
//! `authorize_subscribe` can admit callers other than the player it stands
//! for (spectators, say). When the player moves to another shard, its new
//! ticket goes only to the connections of the same caller.

use std::collections::{HashMap, VecDeque};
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
pub(crate) struct Departed {
    holders: HashMap<SubscriberId, (ShardAuth, Instant)>,
    /// Every insert, oldest first. One whose time is not the holder's is out
    /// of date: the id was removed or inserted again since.
    expiry: VecDeque<(Instant, SubscriberId)>,
}

impl Departed {
    pub(crate) fn insert(&mut self, id: &SubscriberId, auth: &ShardAuth) {
        self.insert_at(id, auth, Instant::now());
    }

    /// The caller holds the shard's locks, so this does constant work on
    /// average, also when the map is full.
    fn insert_at(&mut self, id: &SubscriberId, auth: &ShardAuth, now: Instant) {
        self.drop_expired(now);
        match self.holders.get(id) {
            // Another caller that used the id later does not take it over.
            Some((known, _)) if rank(id, known) > rank(id, auth) => return,
            None if self.holders.len() >= MAX_DEPARTED => return,
            _ => {}
        }
        // At most half of a full queue is current, so this runs once in at
        // least `MAX_DEPARTED` inserts.
        if self.expiry.len() >= 2 * MAX_DEPARTED {
            let holders = &self.holders;
            self.expiry
                .retain(|(at, id)| holders.get(id).is_some_and(|(_, t)| t == at));
        }
        self.holders.insert(id.clone(), (auth.clone(), now));
        self.expiry.push_back((now, id.clone()));
    }

    fn drop_expired(&mut self, now: Instant) {
        while let Some((at, id)) = self.expiry.front() {
            if now.duration_since(*at) < DEPARTED_TTL {
                break;
            }
            if self.holders.get(id).is_some_and(|(_, t)| t == at) {
                self.holders.remove(id);
            }
            self.expiry.pop_front();
        }
    }

    pub(crate) fn get(&self, id: &SubscriberId) -> Option<&ShardAuth> {
        self.holders
            .get(id)
            .filter(|(_, at)| at.elapsed() < DEPARTED_TTL)
            .map(|(auth, _)| auth)
    }

    pub(crate) fn remove(&mut self, id: &SubscriberId) {
        self.holders.remove(id);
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
                origin: Default::default(),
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

    #[test]
    fn departed_holders_expire_in_order_within_the_size_limit() {
        let start = Instant::now();
        let id = |n: usize| SubscriberId::new(format!("p{n}"));
        let ms = Duration::from_millis;
        let mut d = Departed::default();
        for n in 0..MAX_DEPARTED {
            d.insert_at(&id(n), &session("u"), start + ms(n as u64));
        }
        // Full: a new id is not recorded, a known one is recorded again.
        let late = start + DEPARTED_TTL - ms(1);
        d.insert_at(&id(MAX_DEPARTED), &session("u"), late);
        d.insert_at(&id(0), &session("v"), late);
        assert_eq!(d.holders.len(), MAX_DEPARTED);
        assert!(!d.holders.contains_key(&id(MAX_DEPARTED)));

        // The time of p1 is over, that of p0 started again, and p2 is live.
        d.insert_at(
            &id(MAX_DEPARTED),
            &session("u"),
            start + DEPARTED_TTL + ms(1),
        );
        assert_eq!(d.holders.len(), MAX_DEPARTED);
        assert!(d.holders.contains_key(&id(MAX_DEPARTED)));
        assert!(!d.holders.contains_key(&id(1)));
        assert!(d.holders.contains_key(&id(0)) && d.holders.contains_key(&id(2)));
    }

    #[test]
    fn a_player_that_keeps_reconnecting_does_not_grow_the_queue() {
        let p1 = SubscriberId::new("p1");
        let start = Instant::now();
        let mut d = Departed::default();
        for n in 0..5 * MAX_DEPARTED as u64 {
            d.insert_at(&p1, &session("p1"), start + Duration::from_micros(n));
            assert!(d.expiry.len() <= 2 * MAX_DEPARTED);
        }
        assert_eq!(d.holders.len(), 1);
        // The current entry survives: the holder still expires.
        d.drop_expired(start + DEPARTED_TTL + Duration::from_secs(1));
        assert!(d.holders.is_empty() && d.expiry.is_empty());
    }
}
