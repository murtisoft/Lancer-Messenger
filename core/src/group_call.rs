//! Group call plan: who is in the call. Pure (no network, no clock).
//!
//! Full mesh: every participant has one audio link to every other participant, so at most
//! `MAX_PARTICIPANTS` can be in a call (that is 28 links). The smaller `UserId` of a pair starts the
//! setup (`engine/group_calls`), so two members never try to connect to each other at the same time.
//!
//! `GroupCallMachine` (below) is the group counterpart of `CallMachine`: one group call at a time,
//! every method returns the `GroupCallAction`s the engine must carry out. It does not know group
//! membership: the engine passes only members of the group in and drops signals from strangers.

use uuid::Uuid;

use crate::{identity::UserId, protocol::GroupCallSignal};

/// Largest group call (full mesh: n * (n - 1) / 2 links).
pub const MAX_PARTICIPANTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinError {
    /// Already in the call.
    AlreadyIn,
    /// The call has `MAX_PARTICIPANTS` people.
    Full,
}

/// Who is in the call, in join order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupCallPlan {
    participants: Vec<UserId>,
    /// Participants whose camera or screen share is on.
    video: Vec<UserId>,
}

/// One person in the call, as the UI shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Participant {
    pub id: UserId,
    pub video: bool,
}

impl GroupCallPlan {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn participants(&self) -> &[UserId] {
        &self.participants
    }

    pub fn contains(&self, id: &UserId) -> bool {
        self.participants.contains(id)
    }

    pub fn is_empty(&self) -> bool {
        self.participants.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.participants.len() >= MAX_PARTICIPANTS
    }

    /// `id` joins.
    pub fn join(&mut self, id: UserId) -> Result<(), JoinError> {
        if self.contains(&id) {
            return Err(JoinError::AlreadyIn);
        }
        if self.is_full() {
            return Err(JoinError::Full);
        }
        self.participants.push(id);
        Ok(())
    }

    /// `id` leaves (nothing happens if `id` is not in the call).
    pub fn leave(&mut self, id: &UserId) {
        self.participants.retain(|p| p != id);
        self.video.retain(|v| v != id);
    }

    /// Set `id`'s video flag. Returns whether it changed (false for strangers and repeats).
    pub fn set_video(&mut self, id: &UserId, on: bool) -> bool {
        if !self.contains(id) || self.has_video(id) == on {
            return false;
        }
        if on {
            self.video.push(id.clone());
        } else {
            self.video.retain(|v| v != id);
        }
        true
    }

    pub fn has_video(&self, id: &UserId) -> bool {
        self.video.contains(id)
    }

    /// Everyone in the call with their video flag, in join order.
    pub fn members(&self) -> Vec<Participant> {
        self.participants.iter().map(|p| Participant { id: p.clone(), video: self.has_video(p) }).collect()
    }
}

/// What the engine must do after a `GroupCallMachine` step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupCallAction {
    Send { to: UserId, group: Uuid, signal: GroupCallSignal },
    /// We are in the call now.
    Started { group: Uuid },
    /// `peer` is in the call: set up the audio link.
    PeerJoined { group: Uuid, peer: UserId },
    /// `peer` is gone: drop the audio link.
    PeerLeft { group: Uuid, peer: UserId },
    /// `peer` turned their video on or off.
    PeerVideo { group: Uuid, peer: UserId, on: bool },
    /// We left the call (stop all links).
    Ended { group: Uuid },
}

/// Returned by `join` when we are already in a group call.
#[derive(Debug, PartialEq, Eq)]
pub struct AlreadyInCall;

/// Our side of the (at most one) group call we are in.
#[derive(Debug)]
pub struct GroupCallMachine {
    me: UserId,
    current: Option<(Uuid, GroupCallPlan)>,
    /// Our own video state; kept between calls (the next call starts with it).
    video: bool,
}

impl GroupCallMachine {
    pub fn new(me: UserId) -> Self {
        GroupCallMachine { me, current: None, video: false }
    }

    /// The group we are in a call with.
    pub fn group(&self) -> Option<Uuid> {
        self.current.as_ref().map(|(g, _)| *g)
    }

    pub fn plan(&self) -> Option<&GroupCallPlan> {
        self.current.as_ref().map(|(_, p)| p)
    }

    /// Our video state (also what the next call starts with).
    pub fn video(&self) -> bool {
        self.video
    }

    /// Turn our video on or off; in a call, everyone in it is told.
    pub fn set_video(&mut self, on: bool) -> Vec<GroupCallAction> {
        self.video = on;
        let Some((group, plan)) = &mut self.current else { return vec![] };
        if !plan.set_video(&self.me, on) {
            return vec![];
        }
        plan.participants()
            .iter()
            .filter(|p| **p != self.me)
            .map(|p| GroupCallAction::Send { to: p.clone(), group: *group, signal: GroupCallSignal::Video { on } })
            .collect()
    }

    /// We join (or start) the call of `group`; `online_members` are the connected members we tell.
    pub fn join(&mut self, group: Uuid, online_members: &[UserId]) -> Result<Vec<GroupCallAction>, AlreadyInCall> {
        if self.current.is_some() {
            return Err(AlreadyInCall);
        }
        let mut plan = GroupCallPlan::new();
        plan.join(self.me.clone()).expect("an empty plan has room");
        plan.set_video(&self.me, self.video);
        self.current = Some((group, plan));
        let mut out = vec![GroupCallAction::Started { group }];
        for m in online_members.iter().filter(|m| **m != self.me) {
            out.push(GroupCallAction::Send { to: m.clone(), group, signal: GroupCallSignal::Join });
        }
        Ok(out)
    }

    /// A group call signal arrived from `from`. Signals for another group (or while we are not in
    /// a call) are ignored.
    pub fn on_signal(&mut self, from: &UserId, group: Uuid, signal: GroupCallSignal) -> Vec<GroupCallAction> {
        let Some((g, plan)) = &mut self.current else { return vec![] };
        if *g != group || *from == self.me {
            return vec![];
        }
        let peer = from.clone();
        // a newcomer does not know our video state yet
        let tell_video = |to: &UserId| (self.video).then(|| GroupCallAction::Send { to: to.clone(), group, signal: GroupCallSignal::Video { on: true } });
        match signal {
            GroupCallSignal::Join => match plan.join(peer.clone()) {
                Ok(()) => {
                    let mut out = vec![
                        GroupCallAction::PeerJoined { group, peer: peer.clone() },
                        GroupCallAction::Send { to: peer.clone(), group, signal: GroupCallSignal::Here },
                    ];
                    out.extend(tell_video(&peer));
                    out
                }
                // both joined at the same moment: they already count, just answer
                Err(JoinError::AlreadyIn) => vec![GroupCallAction::Send { to: peer, group, signal: GroupCallSignal::Here }],
                Err(JoinError::Full) => vec![],
            },
            GroupCallSignal::Here => match plan.join(peer.clone()) {
                Ok(()) => {
                    let mut out = vec![GroupCallAction::PeerJoined { group, peer: peer.clone() }];
                    out.extend(tell_video(&peer));
                    out
                }
                Err(_) => vec![],
            },
            GroupCallSignal::Video { on } => {
                if plan.set_video(&peer, on) {
                    vec![GroupCallAction::PeerVideo { group, peer, on }]
                } else {
                    vec![]
                }
            }
            GroupCallSignal::Leave => {
                if plan.contains(&peer) {
                    plan.leave(&peer);
                    vec![GroupCallAction::PeerLeft { group, peer }]
                } else {
                    vec![]
                }
            }
        }
    }

    /// We leave the call: tell everyone in it.
    pub fn leave(&mut self) -> Vec<GroupCallAction> {
        let Some((group, plan)) = self.current.take() else { return vec![] };
        let mut out: Vec<GroupCallAction> = plan
            .participants()
            .iter()
            .filter(|p| **p != self.me)
            .map(|p| GroupCallAction::Send { to: p.clone(), group, signal: GroupCallSignal::Leave })
            .collect();
        out.push(GroupCallAction::Ended { group });
        out
    }

    /// The connection to `peer` dropped.
    pub fn peer_disconnected(&mut self, peer: &UserId) -> Vec<GroupCallAction> {
        let Some((group, plan)) = &mut self.current else { return vec![] };
        if *peer != self.me && plan.contains(peer) {
            plan.leave(peer);
            vec![GroupCallAction::PeerLeft { group: *group, peer: peer.clone() }]
        } else {
            vec![]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    fn plan_of(names: &[&str]) -> GroupCallPlan {
        let mut p = GroupCallPlan::new();
        for n in names {
            p.join(u(n)).unwrap();
        }
        p
    }

    #[test]
    fn people_are_kept_in_join_order_and_a_ninth_is_refused() {
        let mut p = GroupCallPlan::new();
        for i in 0..MAX_PARTICIPANTS {
            p.join(u(&format!("p{i}"))).unwrap();
        }
        assert!(p.is_full());
        assert_eq!(p.join(u("ninth")), Err(JoinError::Full));
        assert_eq!(p.join(u("p0")), Err(JoinError::AlreadyIn), "already in wins over the size limit");
        // a free place appears when somebody leaves
        p.leave(&u("p3"));
        p.join(u("ninth")).unwrap();
        assert_eq!(p.participants().last(), Some(&u("ninth")));
        assert!(!p.contains(&u("p3")));
    }

    #[test]
    fn machine_join_tells_online_members_but_not_us() {
        let (g, mut m) = (Uuid::new_v4(), GroupCallMachine::new(u("amy")));
        let out = m.join(g, &[u("amy"), u("bob"), u("cy")]).unwrap();
        assert_eq!(out[0], GroupCallAction::Started { group: g });
        let sent: Vec<_> = out.iter().filter(|a| matches!(a, GroupCallAction::Send { signal: GroupCallSignal::Join, .. })).collect();
        assert_eq!(sent.len(), 2);
        assert_eq!(m.group(), Some(g));
        assert_eq!(m.plan().unwrap().participants(), &[u("amy")]);
        assert_eq!(m.join(g, &[]), Err(AlreadyInCall));
    }

    #[test]
    fn machine_answers_join_and_counts_here() {
        let (g, mut m) = (Uuid::new_v4(), GroupCallMachine::new(u("amy")));
        m.join(g, &[u("bob"), u("cy")]).unwrap();
        let out = m.on_signal(&u("bob"), g, GroupCallSignal::Join);
        assert_eq!(out, vec![
            GroupCallAction::PeerJoined { group: g, peer: u("bob") },
            GroupCallAction::Send { to: u("bob"), group: g, signal: GroupCallSignal::Here },
        ]);
        assert_eq!(m.on_signal(&u("cy"), g, GroupCallSignal::Here), vec![GroupCallAction::PeerJoined { group: g, peer: u("cy") }]);
        assert_eq!(m.plan().unwrap().participants().len(), 3);
    }

    #[test]
    fn machine_same_moment_joins_do_not_double_count() {
        let (g, mut m) = (Uuid::new_v4(), GroupCallMachine::new(u("amy")));
        m.join(g, &[u("bob")]).unwrap();
        m.on_signal(&u("bob"), g, GroupCallSignal::Here);
        let out = m.on_signal(&u("bob"), g, GroupCallSignal::Join);
        assert_eq!(out, vec![GroupCallAction::Send { to: u("bob"), group: g, signal: GroupCallSignal::Here }]);
        assert_eq!(m.plan().unwrap().participants().len(), 2);
    }

    #[test]
    fn machine_ignores_other_groups_strangers_and_idle() {
        let (g, mut m) = (Uuid::new_v4(), GroupCallMachine::new(u("amy")));
        assert!(m.on_signal(&u("bob"), g, GroupCallSignal::Join).is_empty(), "not in a call");
        m.join(g, &[u("bob")]).unwrap();
        assert!(m.on_signal(&u("bob"), Uuid::new_v4(), GroupCallSignal::Join).is_empty(), "other group");
        assert!(m.on_signal(&u("amy"), g, GroupCallSignal::Join).is_empty(), "our own echo");
        assert!(m.on_signal(&u("bob"), g, GroupCallSignal::Leave).is_empty(), "never joined");
    }

    #[test]
    fn machine_leave_and_disconnect() {
        let (g, mut m) = (Uuid::new_v4(), GroupCallMachine::new(u("amy")));
        m.join(g, &[u("bob"), u("cy")]).unwrap();
        m.on_signal(&u("bob"), g, GroupCallSignal::Here);
        m.on_signal(&u("cy"), g, GroupCallSignal::Here);
        assert_eq!(m.on_signal(&u("bob"), g, GroupCallSignal::Leave), vec![GroupCallAction::PeerLeft { group: g, peer: u("bob") }]);
        assert_eq!(m.peer_disconnected(&u("cy")), vec![GroupCallAction::PeerLeft { group: g, peer: u("cy") }]);
        assert!(m.peer_disconnected(&u("cy")).is_empty());
        assert!(m.leave().last() == Some(&GroupCallAction::Ended { group: g }));
        assert_eq!(m.group(), None);
        assert!(m.leave().is_empty(), "leaving twice does nothing");
    }

    #[test]
    fn machine_leave_tells_everyone_still_in_the_call() {
        let (g, mut m) = (Uuid::new_v4(), GroupCallMachine::new(u("amy")));
        m.join(g, &[u("bob"), u("cy")]).unwrap();
        m.on_signal(&u("bob"), g, GroupCallSignal::Here);
        let out = m.leave();
        assert_eq!(out, vec![
            GroupCallAction::Send { to: u("bob"), group: g, signal: GroupCallSignal::Leave },
            GroupCallAction::Ended { group: g },
        ]);
    }

    #[test]
    fn plan_video_flags_follow_membership() {
        let mut p = plan_of(&["amy", "bob"]);
        assert!(!p.set_video(&u("zed"), true), "strangers have no flag");
        assert!(p.set_video(&u("bob"), true));
        assert!(!p.set_video(&u("bob"), true), "no change");
        let members = p.members();
        assert_eq!(members.iter().map(|m| (m.id.clone(), m.video)).collect::<Vec<_>>(), vec![(u("amy"), false), (u("bob"), true)]);
        p.leave(&u("bob"));
        p.join(u("bob")).unwrap();
        assert!(!p.has_video(&u("bob")), "the flag went with the person");
        assert!(p.set_video(&u("bob"), true) && p.set_video(&u("bob"), false));
    }

    #[test]
    fn machine_video_is_remembered_announced_and_tracked() {
        let (g, mut m) = (Uuid::new_v4(), GroupCallMachine::new(u("amy")));
        assert!(m.set_video(true).is_empty(), "nobody to tell outside a call");
        assert!(m.video());
        m.join(g, &[u("bob")]).unwrap();
        assert!(m.plan().unwrap().has_video(&u("amy")), "the call starts with our remembered state");

        // a newcomer is told about our video along with the answer
        let out = m.on_signal(&u("bob"), g, GroupCallSignal::Here);
        assert_eq!(out, vec![
            GroupCallAction::PeerJoined { group: g, peer: u("bob") },
            GroupCallAction::Send { to: u("bob"), group: g, signal: GroupCallSignal::Video { on: true } },
        ]);

        // their video flag: change reported once, strangers ignored
        let on = GroupCallSignal::Video { on: true };
        assert_eq!(m.on_signal(&u("bob"), g, on.clone()), vec![GroupCallAction::PeerVideo { group: g, peer: u("bob"), on: true }]);
        assert!(m.on_signal(&u("bob"), g, on.clone()).is_empty());
        assert!(m.on_signal(&u("zed"), g, on).is_empty());

        // turning ours off tells the others, not us
        assert_eq!(m.set_video(false), vec![GroupCallAction::Send { to: u("bob"), group: g, signal: GroupCallSignal::Video { on: false } }]);
        assert!(!m.video());
    }
}
