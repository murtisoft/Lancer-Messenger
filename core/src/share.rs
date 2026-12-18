//! A file shared with a group chat (pure bookkeeping, no I/O). The host offers one file to the members;
//! each member gets its own transfer, at most `MAX_SERVED` stream at once (the engine's send slots,
//! the rest wait) and the share lives until the host stops it (or quits).

use uuid::Uuid;

use crate::identity::UserId;

/// Peers served at the same time (same limit as the engine's send slots).
pub const MAX_SERVED: usize = 8;

/// One shared file: the transfers started for it, as `(peer, transfer id)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Share {
    transfers: Vec<(UserId, Uuid)>,
}

impl Share {
    /// Remember the transfer started for `peer` (a peer is listed once).
    pub fn add(&mut self, peer: UserId, id: Uuid) {
        if !self.transfers.iter().any(|(p, _)| *p == peer) {
            self.transfers.push((peer, id));
        }
    }

    /// A transfer ended (done, failed or cancelled): forget it.
    pub fn remove(&mut self, peer: &UserId, id: Uuid) {
        self.transfers.retain(|(p, i)| !(p == peer && *i == id));
    }

    pub fn transfers(&self) -> &[(UserId, Uuid)] {
        &self.transfers
    }

    pub fn is_empty(&self) -> bool {
        self.transfers.is_empty()
    }

    /// How many of the transfers stream now and how many wait, given `running` of them have a slot.
    pub fn split(&self, running: usize) -> (usize, usize) {
        let now = running.min(self.transfers.len()).min(MAX_SERVED);
        (now, self.transfers.len() - now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(n: usize) -> UserId {
        UserId(format!("u{n}@t"))
    }

    fn share_of(n: usize) -> Share {
        let mut s = Share::default();
        for i in 0..n {
            s.add(u(i), Uuid::from_u128(i as u128));
        }
        s
    }

    #[test]
    fn at_most_eight_stream_at_once_the_rest_wait() {
        assert_eq!(share_of(3).split(8), (3, 0));
        assert_eq!(share_of(8).split(8), (8, 0));
        assert_eq!(share_of(10).split(8), (8, 2));
        assert_eq!(share_of(10).split(20), (8, 2), "never more than MAX_SERVED");
        assert_eq!(share_of(10).split(5), (5, 5), "other files use slots too");
    }

    #[test]
    fn a_finished_transfer_lets_a_waiting_one_stream() {
        let mut s = share_of(9);
        assert_eq!(s.split(8), (8, 1));
        s.remove(&u(0), Uuid::from_u128(0));
        assert_eq!(s.split(8), (8, 0), "the 9th peer now streams");
    }

    #[test]
    fn a_peer_is_listed_once_and_remove_needs_the_right_id() {
        let mut s = share_of(2);
        s.add(u(1), Uuid::from_u128(99));
        assert_eq!(s.transfers().len(), 2);
        s.remove(&u(1), Uuid::from_u128(99));
        assert_eq!(s.transfers().len(), 2);
        s.remove(&u(1), Uuid::from_u128(1));
        s.remove(&u(0), Uuid::from_u128(0));
        assert!(s.is_empty());
    }
}
