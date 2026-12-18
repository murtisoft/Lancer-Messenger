//! Delivery state of a message we sent, shown as ticks next to it.
//!
//! `Sent`: written to the peer's connection. `Received`: the peer acked it. `Failed`: it cannot be
//! delivered (offline group member, refused). `Unknown`: queued for an offline direct peer, or no
//! ack after [`ACK_TIMEOUT`].

use std::{collections::HashSet, time::Duration};

use crate::identity::UserId;

/// How long to wait for an ack before the state becomes `Unknown`.
pub const ACK_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    Received,
    Failed,
    Unknown,
}

/// One tick of a message's pair of ticks (12.5): the first tick is "sent" (it left this computer), the
/// second "received" (the peer acked it). Not a read receipt: whether it was read never matters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tick {
    /// Nothing known yet: not drawn.
    #[default]
    Pending,
    /// Grey tick: it worked.
    Ok,
    /// Red cross: known failure.
    Cross,
    /// Yellow question mark: no answer, nobody knows.
    Question,
}

/// Both ticks of one message, updated by every `Delivery` report (also late ones: a late ack turns a
/// question mark or a cross into a grey tick; `Received` is final and never taken back).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ticks {
    pub sent: Tick,
    pub received: Tick,
}

impl Ticks {
    pub fn apply(self, report: Delivery) -> Ticks {
        let was_sent = self.sent == Tick::Ok;
        let got_it = self.received == Tick::Ok;
        match report {
            // (sent again after a failure: the second tick starts over)
            Delivery::Sent => Ticks { sent: Tick::Ok, received: if got_it { Tick::Ok } else { Tick::Pending } },
            Delivery::Received => Ticks { sent: Tick::Ok, received: Tick::Ok },
            Delivery::Failed if was_sent => Ticks { sent: Tick::Ok, received: if got_it { Tick::Ok } else { Tick::Cross } },
            Delivery::Failed => Ticks { sent: Tick::Cross, received: Tick::Pending },
            Delivery::Unknown if was_sent => {
                let received = match self.received {
                    Tick::Ok => Tick::Ok,
                    Tick::Cross => Tick::Cross, // a known failure stays known until a new attempt
                    _ => Tick::Question,
                };
                Ticks { sent: Tick::Ok, received }
            }
            // not sent yet (queued for an offline peer)
            Delivery::Unknown => Ticks { sent: Tick::Question, received: Tick::Pending },
        }
    }
}

/// Which members still have to ack one group message. Only members that were reachable when it
/// was sent are waited for. The message counts as fully received only if every member got it: one
/// that was unreachable at send time, or dropped out before acking, makes the end result `Failed`.
#[derive(Clone, Debug)]
pub struct GroupChatAcks {
    waiting: HashSet<UserId>,
    lost: bool,
}

impl GroupChatAcks {
    pub fn new(reachable: impl IntoIterator<Item = UserId>) -> Self {
        GroupChatAcks { waiting: reachable.into_iter().collect(), lost: false }
    }

    /// Some member could not be reached when the message went out: it can never be fully received.
    pub fn with_missed(mut self, missed: bool) -> Self {
        self.lost = missed;
        self
    }

    /// `from` acked. `Some(end result)` when this was the last one we were waiting for.
    pub fn ack(&mut self, from: &UserId) -> Option<Delivery> {
        if self.waiting.remove(from) { self.outcome() } else { None }
    }

    /// `who` can no longer ack. `Some(end result)` when nobody is left to wait for.
    pub fn drop_member(&mut self, who: &UserId) -> Option<Delivery> {
        if self.waiting.remove(who) {
            self.lost = true;
            self.outcome()
        } else {
            None
        }
    }

    fn outcome(&self) -> Option<Delivery> {
        self.waiting.is_empty().then_some(if self.lost { Delivery::Failed } else { Delivery::Received })
    }

    pub fn is_done(&self) -> bool {
        self.waiting.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    #[test]
    fn done_when_every_reachable_member_acked() {
        let mut a = GroupChatAcks::new([u("bob"), u("cy")]);
        assert!(!a.is_done());
        assert_eq!(a.ack(&u("bob")), None);
        assert_eq!(a.ack(&u("cy")), Some(Delivery::Received));
        assert!(a.is_done());
    }

    #[test]
    fn duplicate_and_unknown_acks_change_nothing() {
        let mut a = GroupChatAcks::new([u("bob"), u("cy")]);
        assert_eq!(a.ack(&u("zed")), None);
        assert_eq!(a.ack(&u("bob")), None);
        assert_eq!(a.ack(&u("bob")), None);
        assert!(!a.is_done());
    }

    #[test]
    fn a_member_dropping_out_means_not_everybody_got_it() {
        let mut a = GroupChatAcks::new([u("bob"), u("cy")]);
        assert_eq!(a.ack(&u("bob")), None);
        assert_eq!(a.drop_member(&u("cy")), Some(Delivery::Failed));
        let mut none = GroupChatAcks::new([]);
        assert!(none.is_done());
        assert_eq!(none.drop_member(&u("bob")), None);
        // dropping out after acking changes nothing
        let mut b = GroupChatAcks::new([u("bob"), u("cy")]);
        assert_eq!(b.ack(&u("bob")), None);
        assert_eq!(b.drop_member(&u("bob")), None);
        assert_eq!(b.ack(&u("cy")), Some(Delivery::Received));
    }

    #[test]
    fn a_member_that_was_unreachable_at_send_time_means_no_double_tick() {
        let mut a = GroupChatAcks::new([u("bob")]).with_missed(true);
        assert_eq!(a.ack(&u("bob")), Some(Delivery::Failed));
    }

    fn t(sent: Tick, received: Tick) -> Ticks {
        Ticks { sent, received }
    }

    #[test]
    fn ticks_follow_the_reports() {
        let fresh = Ticks::default();
        let sent = fresh.apply(Delivery::Sent);
        assert_eq!(sent, t(Tick::Ok, Tick::Pending));
        assert_eq!(sent.apply(Delivery::Received), t(Tick::Ok, Tick::Ok));
        // never left this computer
        assert_eq!(fresh.apply(Delivery::Failed), t(Tick::Cross, Tick::Pending));
        // queued for an offline peer
        assert_eq!(fresh.apply(Delivery::Unknown), t(Tick::Question, Tick::Pending));
        // sent, but nobody answers / the peer is gone
        assert_eq!(sent.apply(Delivery::Unknown), t(Tick::Ok, Tick::Question));
        assert_eq!(sent.apply(Delivery::Failed), t(Tick::Ok, Tick::Cross));
    }

    #[test]
    fn ticks_are_updated_later() {
        let question = Ticks::default().apply(Delivery::Sent).apply(Delivery::Unknown);
        assert_eq!(question.apply(Delivery::Received), t(Tick::Ok, Tick::Ok), "a late ack");
        let cross = Ticks::default().apply(Delivery::Sent).apply(Delivery::Failed);
        assert_eq!(cross.apply(Delivery::Received), t(Tick::Ok, Tick::Ok));
        assert_eq!(cross.apply(Delivery::Unknown), cross, "a stale timeout does not soften a known failure");
        assert_eq!(cross.apply(Delivery::Sent), t(Tick::Ok, Tick::Pending), "sent again");
        assert_eq!(Ticks::default().apply(Delivery::Unknown).apply(Delivery::Sent), t(Tick::Ok, Tick::Pending), "queued, then out");
    }

    #[test]
    fn a_received_message_is_never_downgraded() {
        let done = Ticks::default().apply(Delivery::Received);
        for late in [Delivery::Sent, Delivery::Unknown, Delivery::Failed] {
            assert_eq!(done.apply(late), done, "{late:?}");
        }
    }
}
