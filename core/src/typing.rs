//! Typing indicators, pure logic (no I/O, no clock of its own: callers pass `now`).
//! [`Typing`] tracks who is typing in one chat; [`TypingSender`] decides when our own signal is sent.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use crate::identity::UserId;

/// A peer counts as typing for this long after their last signal.
pub const EXPIRE: Duration = Duration::from_secs(5);
/// While we keep typing, our signal is repeated at most this often (shorter than [`EXPIRE`]).
pub const SEND_EVERY: Duration = Duration::from_secs(3);

/// Who is typing in one chat.
#[derive(Debug, Default)]
pub struct Typing {
    last: HashMap<UserId, Instant>,
}

impl Typing {
    /// A typing signal arrived from `peer`.
    pub fn note(&mut self, peer: UserId, now: Instant) {
        self.last.insert(peer, now);
    }

    /// `peer` stopped typing (stop signal, message arrived, went offline).
    pub fn clear(&mut self, peer: &UserId) {
        self.last.remove(peer);
    }

    /// Peers whose last signal is younger than [`EXPIRE`], sorted so the result is stable.
    pub fn active(&self, now: Instant) -> Vec<UserId> {
        let mut peers: Vec<UserId> = self.last.iter().filter(|(_, t)| now.saturating_duration_since(**t) < EXPIRE).map(|(p, _)| p.clone()).collect();
        peers.sort();
        peers
    }

    /// Forget expired entries.
    pub fn prune(&mut self, now: Instant) {
        self.last.retain(|_, t| now.saturating_duration_since(*t) < EXPIRE);
    }

    pub fn is_empty(&self) -> bool {
        self.last.is_empty()
    }
}

/// Throttle for our own typing signal in one chat.
#[derive(Debug, Default)]
pub struct TypingSender {
    last_sent: Option<Instant>,
}

impl TypingSender {
    /// The input text changed. `Some(true)` = send "typing", `Some(false)` = send "stopped", `None` = send nothing.
    /// "Typing" goes out at the first keystroke and then at most every [`SEND_EVERY`]; "stopped" goes out
    /// once, when the input becomes empty.
    pub fn input_changed(&mut self, has_text: bool, now: Instant) -> Option<bool> {
        if !has_text {
            return self.stop();
        }
        match self.last_sent {
            Some(t) if now.saturating_duration_since(t) < SEND_EVERY => None,
            _ => {
                self.last_sent = Some(now);
                Some(true)
            }
        }
    }

    /// The message was sent (or the chat closed): `Some(false)` if a "typing" signal is still standing.
    pub fn stop(&mut self) -> Option<bool> {
        self.last_sent.take().map(|_| false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uid(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    fn secs(base: Instant, s: f64) -> Instant {
        base + Duration::from_secs_f64(s)
    }

    #[test]
    fn peer_is_active_until_expiry() {
        let t0 = Instant::now();
        let mut t = Typing::default();
        t.note(uid("amy"), t0);
        assert_eq!(t.active(t0), vec![uid("amy")]);
        assert_eq!(t.active(secs(t0, 4.9)), vec![uid("amy")]);
        assert!(t.active(secs(t0, 5.0)).is_empty());
    }

    #[test]
    fn new_signal_extends_expiry() {
        let t0 = Instant::now();
        let mut t = Typing::default();
        t.note(uid("amy"), t0);
        t.note(uid("amy"), secs(t0, 4.0));
        assert_eq!(t.active(secs(t0, 8.0)), vec![uid("amy")]);
        assert!(t.active(secs(t0, 9.0)).is_empty());
    }

    #[test]
    fn clear_removes_only_that_peer() {
        let t0 = Instant::now();
        let mut t = Typing::default();
        t.note(uid("amy"), t0);
        t.note(uid("bob"), t0);
        t.clear(&uid("amy"));
        assert_eq!(t.active(t0), vec![uid("bob")]);
        t.clear(&uid("nobody"));
        assert_eq!(t.active(t0), vec![uid("bob")]);
    }

    #[test]
    fn active_is_sorted() {
        let t0 = Instant::now();
        let mut t = Typing::default();
        for n in ["cy", "amy", "bob"] {
            t.note(uid(n), t0);
        }
        assert_eq!(t.active(t0), vec![uid("amy"), uid("bob"), uid("cy")]);
    }

    #[test]
    fn prune_drops_expired_entries() {
        let t0 = Instant::now();
        let mut t = Typing::default();
        t.note(uid("amy"), t0);
        t.note(uid("bob"), secs(t0, 3.0));
        t.prune(secs(t0, 6.0));
        assert!(!t.is_empty());
        assert_eq!(t.active(secs(t0, 6.0)), vec![uid("bob")]);
        t.prune(secs(t0, 9.0));
        assert!(t.is_empty());
    }

    #[test]
    fn sender_first_keystroke_then_throttled() {
        let t0 = Instant::now();
        let mut s = TypingSender::default();
        assert_eq!(s.input_changed(true, t0), Some(true));
        assert_eq!(s.input_changed(true, secs(t0, 0.5)), None);
        assert_eq!(s.input_changed(true, secs(t0, 2.9)), None);
        assert_eq!(s.input_changed(true, secs(t0, 3.0)), Some(true));
        assert_eq!(s.input_changed(true, secs(t0, 3.5)), None);
    }

    #[test]
    fn sender_stops_once_when_emptied() {
        let t0 = Instant::now();
        let mut s = TypingSender::default();
        assert_eq!(s.input_changed(false, t0), None, "nothing to stop");
        s.input_changed(true, t0);
        assert_eq!(s.input_changed(false, secs(t0, 1.0)), Some(false));
        assert_eq!(s.input_changed(false, secs(t0, 1.1)), None);
        assert_eq!(s.stop(), None);
    }

    #[test]
    fn sender_stop_after_send_then_typing_restarts() {
        let t0 = Instant::now();
        let mut s = TypingSender::default();
        s.input_changed(true, t0);
        assert_eq!(s.stop(), Some(false));
        assert_eq!(s.input_changed(true, secs(t0, 0.1)), Some(true), "no throttle after a stop");
    }
}
