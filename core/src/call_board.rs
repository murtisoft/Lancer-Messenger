//! Group calls we watch but are not in (12.4.2, 12.4.3). `GroupCallMachine` only tracks the call
//! we joined; the board remembers who is in the calls of our other group chats, from the join / leave
//! signals the members send everybody. The engine turns changes into chat lines ("Amy joined the
//! call") and `Event::GroupCallOngoing` (the "ongoing group call 2/8" ribbon). Pure data.

use std::collections::HashMap;

use uuid::Uuid;

use crate::{group_call::MAX_PARTICIPANTS, identity::UserId};

#[derive(Debug, Default)]
pub struct CallBoard {
    calls: HashMap<Uuid, Vec<UserId>>,
}

impl CallBoard {
    /// `who` is in the call of `group`. True when that is news (not seen before, call not full).
    pub fn joined(&mut self, group: Uuid, who: UserId) -> bool {
        let members = self.calls.entry(group).or_default();
        if members.contains(&who) || members.len() >= MAX_PARTICIPANTS {
            return false;
        }
        members.push(who);
        true
    }

    /// `who` left the call of `group`. True when they were in it; an empty call is forgotten.
    pub fn left(&mut self, group: Uuid, who: &UserId) -> bool {
        let Some(members) = self.calls.get_mut(&group) else { return false };
        let before = members.len();
        members.retain(|m| m != who);
        let changed = members.len() != before;
        if members.is_empty() {
            self.calls.remove(&group);
        }
        changed
    }

    /// How many people are in the call of `group` (0 = no call).
    pub fn count(&self, group: Uuid) -> usize {
        self.calls.get(&group).map_or(0, Vec::len)
    }

    /// Replace the people of the call of `group` (an empty list forgets the call).
    pub fn set(&mut self, group: Uuid, members: Vec<UserId>) {
        if members.is_empty() {
            self.calls.remove(&group);
        } else {
            self.calls.insert(group, members);
        }
    }

    /// We are in the call of `group` ourselves now: the machine tracks it, not the board.
    pub fn clear(&mut self, group: Uuid) {
        self.calls.remove(&group);
    }

    /// `who` disconnected: out of every call. Returns each changed call with its new size.
    pub fn gone(&mut self, who: &UserId) -> Vec<(Uuid, usize)> {
        let groups: Vec<Uuid> = self.calls.iter().filter(|(_, m)| m.contains(who)).map(|(g, _)| *g).collect();
        groups.into_iter().map(|g| {
            self.left(g, who);
            (g, self.count(g))
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    fn g(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn joins_and_leaves_are_counted_once() {
        let mut b = CallBoard::default();
        assert!(b.joined(g(1), u("amy")));
        assert!(!b.joined(g(1), u("amy")), "a repeat is not news");
        assert!(b.joined(g(1), u("bob")));
        assert_eq!(b.count(g(1)), 2);
        assert_eq!(b.count(g(2)), 0);
        assert!(b.left(g(1), &u("amy")));
        assert!(!b.left(g(1), &u("amy")));
        assert!(b.left(g(1), &u("bob")));
        assert_eq!(b.count(g(1)), 0, "an empty call is forgotten");
    }

    #[test]
    fn a_full_call_takes_nobody_else() {
        let mut b = CallBoard::default();
        for i in 0..MAX_PARTICIPANTS {
            assert!(b.joined(g(1), u(&format!("p{i}"))));
        }
        assert!(!b.joined(g(1), u("late")));
        assert_eq!(b.count(g(1)), MAX_PARTICIPANTS);
    }

    #[test]
    fn set_clear_and_disconnects() {
        let mut b = CallBoard::default();
        b.set(g(1), vec![u("amy"), u("bob")]);
        b.set(g(2), vec![u("amy")]);
        let mut gone = b.gone(&u("amy"));
        gone.sort();
        assert_eq!(gone, vec![(g(1), 1), (g(2), 0)]);
        b.clear(g(1));
        assert_eq!(b.count(g(1)), 0);
        b.set(g(1), vec![]);
        assert!(b.gone(&u("amy")).is_empty());
    }
}
