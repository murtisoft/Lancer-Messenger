//! Persistent outbox: every text we send stays here until the receiver acknowledges it,
//! and is re-sent whenever the peer (re)connects or an ack is overdue.
//! Only message *content* is stored; the receiver stamps its own receive time.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{fsutil, identity::UserId};

const FILE_NAME: &str = "outbox.bin";
/// Safety cap so a typo'd or long-gone peer cannot grow the queue forever.
pub const MAX_PER_PEER: usize = 500;

/// One unsent direct message. `group` is kept for the file format and is always `None`:
/// group messages are live only and never queued.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub id: Uuid,
    pub to: UserId,
    pub group: Option<Uuid>,
    pub text: String,
}

#[derive(Default)]
pub struct Outbox {
    path: Option<PathBuf>,
    items: Vec<Pending>,
    /// When we last tried to send each item (memory only).
    sent_at: HashMap<(UserId, Uuid), Instant>,
}

impl Outbox {
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Load `outbox.bin` from `dir` (empty if missing); changes are saved back there.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE_NAME);
        let shown = path.display();
        let items = match fsutil::read_opt(&path).with_context(|| format!("cannot read {shown}"))? {
            Some(bytes) => postcard::from_bytes(&bytes)
                .with_context(|| format!("corrupt outbox file {shown}"))?,
            None => Vec::new(),
        };
        let mut o = Outbox { path: Some(path), items, sent_at: HashMap::new() };
        // Group chat messages queued by older versions are stale by definition: drop them.
        o.retain(|p| p.group.is_none())?;
        Ok(o)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len_for(&self, peer: &UserId) -> usize {
        self.items.iter().filter(|p| &p.to == peer).count()
    }

    pub fn push(&mut self, p: Pending) -> Result<()> {
        if self.items.iter().any(|i| i.id == p.id && i.to == p.to) {
            return Ok(());
        }
        if self.len_for(&p.to) >= MAX_PER_PEER {
            bail!("too many unsent messages for {}", p.to);
        }
        self.items.push(p);
        self.save()
    }

    /// Remove a delivered message. Returns false if it was not pending.
    pub fn ack(&mut self, to: &UserId, id: &Uuid) -> Result<bool> {
        let before = self.items.len();
        self.items.retain(|p| !(p.id == *id && &p.to == to));
        self.sent_at.remove(&(to.clone(), *id));
        let removed = self.items.len() != before;
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    /// Everything pending for `peer`, oldest first.
    pub fn for_peer(&self, peer: &UserId) -> Vec<Pending> {
        self.items.iter().filter(|p| &p.to == peer).cloned().collect()
    }

    /// Did we ever try to send this item (so a disconnect without an ack is a failure, not "still queued")?
    pub fn was_sent(&self, to: &UserId, id: &Uuid) -> bool {
        self.sent_at.contains_key(&(to.clone(), *id))
    }

    pub fn mark_sent(&mut self, to: &UserId, id: &Uuid, now: Instant) {
        self.sent_at.insert((to.clone(), *id), now);
    }

    /// Items never sent, or last sent at least `retry_after` ago.
    pub fn due(&self, now: Instant, retry_after: Duration) -> Vec<Pending> {
        self.items
            .iter()
            .filter(|p| {
                self.sent_at
                    .get(&(p.to.clone(), p.id))
                    .map_or(true, |t| now.duration_since(*t) >= retry_after)
            })
            .cloned()
            .collect()
    }

    fn retain(&mut self, keep: impl Fn(&Pending) -> bool) -> Result<()> {
        let before = self.items.len();
        self.items.retain(|p| keep(p));
        if self.items.len() != before {
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        if let Some(path) = &self.path {
            fsutil::atomic_write(path, &postcard::to_stdvec(&self.items)?)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn u(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    fn pend(to: &str, group: Option<Uuid>, text: &str) -> Pending {
        Pending { id: Uuid::new_v4(), to: u(to), group, text: text.into() }
    }

    #[test]
    fn push_ack_order_and_dedupe() {
        let mut o = Outbox::in_memory();
        let (a, b, c) = (pend("amy", None, "1"), pend("amy", None, "2"), pend("bob", None, "3"));
        for p in [&a, &b, &c] {
            o.push(p.clone()).unwrap();
        }
        o.push(a.clone()).unwrap(); // duplicate ignored
        assert_eq!(o.len(), 3);
        assert_eq!(o.for_peer(&u("amy")), vec![a.clone(), b.clone()]);
        assert!(o.ack(&u("amy"), &a.id).unwrap());
        assert!(!o.ack(&u("amy"), &a.id).unwrap());
        assert!(!o.ack(&u("bob"), &b.id).unwrap(), "wrong recipient");
        assert_eq!(o.len_for(&u("amy")), 1);
    }

    #[test]
    fn same_group_message_is_tracked_per_member() {
        let mut o = Outbox::in_memory();
        let id = Uuid::new_v4();
        for to in ["amy", "bob"] {
            o.push(Pending { id, to: u(to), group: Some(Uuid::new_v4()), text: "x".into() }).unwrap();
        }
        assert_eq!(o.len(), 2);
        o.ack(&u("amy"), &id).unwrap();
        assert_eq!(o.len(), 1);
    }

    #[test]
    fn cap_per_peer() {
        let mut o = Outbox::in_memory();
        for i in 0..MAX_PER_PEER {
            o.push(pend("amy", None, &i.to_string())).unwrap();
        }
        assert!(o.push(pend("amy", None, "one too many")).is_err());
        assert!(o.push(pend("bob", None, "other peer fine")).is_ok());
    }

    #[test]
    fn due_respects_retry_interval() {
        let mut o = Outbox::in_memory();
        let p = pend("amy", None, "x");
        o.push(p.clone()).unwrap();
        let t0 = Instant::now();
        assert_eq!(o.due(t0, Duration::from_secs(5)).len(), 1, "never sent");
        o.mark_sent(&p.to, &p.id, t0);
        assert!(o.due(t0 + Duration::from_secs(1), Duration::from_secs(5)).is_empty());
        assert_eq!(o.due(t0 + Duration::from_secs(5), Duration::from_secs(5)).len(), 1);
    }

    #[test]
    fn survives_restart() {
        let dir = std::env::temp_dir().join(format!("lancer-outbox-{}", Uuid::new_v4()));
        let mut o = Outbox::load(&dir).unwrap();
        let p = pend("amy", None, "persist me");
        o.push(p.clone()).unwrap();
        let o2 = Outbox::load(&dir).unwrap();
        assert_eq!(o2.for_peer(&u("amy")), vec![p]);
        fs::remove_dir_all(dir).ok();
    }
}
