//! Call state machine: one call at a time, pure (no network, no clock; callers pass `now`).
//! Every method returns the `Action`s the engine must carry out (send a signal, tell the UI,
//! start or stop the voice session). The engine wires it to `Packet::Call` (`engine/calls.rs`).
//!
//! States: Idle -> RingingOut / RingingIn -> Active -> Idle. A second ring while busy is
//! rejected. Known limit: if both sides call each other at the same moment, both calls are
//! rejected and the users try again.

use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::{identity::UserId, protocol::CallSignal};

/// An unanswered call (either direction) ends after this long.
pub const RING_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallState {
    Idle,
    RingingOut { peer: UserId, call_id: Uuid, video: bool, since: Instant },
    RingingIn { peer: UserId, call_id: Uuid, video: bool, since: Instant },
    Active { peer: UserId, call_id: Uuid, video: bool, since: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// We hung up (or cancelled our own ring).
    LocalHangup,
    /// The other side hung up (while ringing in: a missed call).
    RemoteHangup,
    /// We declined an incoming call.
    Declined,
    /// The other side declined (or was busy).
    Rejected,
    /// Nobody answered within `RING_TIMEOUT`.
    Timeout,
    /// The connection to the peer dropped.
    ConnectionLost,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Send { to: UserId, call_id: Uuid, signal: CallSignal },
    /// Show the incoming-call UI (and ring).
    Incoming { peer: UserId, call_id: Uuid, video: bool },
    /// The call became active: start the voice session.
    Started { peer: UserId, call_id: Uuid, video: bool },
    /// The call is over: stop ringing / the voice session.
    Ended { peer: UserId, call_id: Uuid, reason: EndReason },
    /// The peer turned their video on or off during the active call.
    PeerVideo { peer: UserId, call_id: Uuid, on: bool },
}

/// Returned by `start` when a call is already going on.
#[derive(Debug, PartialEq, Eq)]
pub struct Busy;

#[derive(Debug)]
pub struct CallMachine {
    state: CallState,
    /// Is our video on / is the peer's video on (only meaningful while the call is active).
    local_video: bool,
    remote_video: bool,
}

impl Default for CallMachine {
    fn default() -> Self {
        CallMachine { state: CallState::Idle, local_video: false, remote_video: false }
    }
}

impl CallMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> &CallState {
        &self.state
    }

    /// The other party of the current call, if any.
    pub fn peer(&self) -> Option<&UserId> {
        match &self.state {
            CallState::Idle => None,
            CallState::RingingOut { peer, .. } | CallState::RingingIn { peer, .. } | CallState::Active { peer, .. } => Some(peer),
        }
    }

    /// `(our video on, peer's video on)` in the active call; `(false, false)` otherwise.
    /// The caller starts with video on when it rang with `video: true`; the callee then sees the
    /// caller's video on and starts with its own off. Later changes come from `set_video` and
    /// `CallSignal::Video`.
    pub fn video(&self) -> (bool, bool) {
        match self.state {
            CallState::Active { .. } => (self.local_video, self.remote_video),
            _ => (false, false),
        }
    }

    /// We turn our video on or off. Only in an active call and only when it changes anything;
    /// the peer is told with `CallSignal::Video`.
    pub fn set_video(&mut self, on: bool) -> Vec<Action> {
        let CallState::Active { peer, call_id, .. } = self.state.clone() else { return vec![] };
        if self.local_video == on {
            return vec![];
        }
        self.local_video = on;
        vec![Action::Send { to: peer, call_id, signal: CallSignal::Video { on } }]
    }

    /// We call `peer`.
    pub fn start(&mut self, peer: UserId, video: bool, call_id: Uuid, now: Instant) -> Result<Vec<Action>, Busy> {
        if self.state != CallState::Idle {
            return Err(Busy);
        }
        let ring = Action::Send { to: peer.clone(), call_id, signal: CallSignal::Ring { video } };
        self.state = CallState::RingingOut { peer, call_id, video, since: now };
        Ok(vec![ring])
    }

    /// A call signal arrived from `from`.
    pub fn on_signal(&mut self, from: &UserId, call_id: Uuid, signal: CallSignal, now: Instant) -> Vec<Action> {
        let same = matches!(self.current(), Some((p, id, _)) if p == *from && id == call_id);
        match (signal, self.state.clone()) {
            (CallSignal::Ring { video }, CallState::Idle) => {
                self.state = CallState::RingingIn { peer: from.clone(), call_id, video, since: now };
                vec![Action::Incoming { peer: from.clone(), call_id, video }]
            }
            (CallSignal::Ring { .. }, _) if same => vec![], // duplicate ring
            (CallSignal::Ring { .. }, _) => vec![Action::Send { to: from.clone(), call_id, signal: CallSignal::Reject }], // busy
            (CallSignal::Accept, CallState::RingingOut { peer, call_id, video, .. }) if same => {
                self.state = CallState::Active { peer: peer.clone(), call_id, video, since: now };
                (self.local_video, self.remote_video) = (video, false);
                vec![Action::Started { peer, call_id, video }]
            }
            (CallSignal::Video { on }, CallState::Active { peer, call_id, .. }) if same => {
                if self.remote_video == on {
                    return vec![];
                }
                self.remote_video = on;
                vec![Action::PeerVideo { peer, call_id, on }]
            }
            (CallSignal::Reject, CallState::RingingOut { peer, call_id, .. }) if same => self.end(peer, call_id, EndReason::Rejected),
            (CallSignal::Hangup, CallState::RingingOut { peer, call_id, .. })
            | (CallSignal::Hangup, CallState::RingingIn { peer, call_id, .. })
            | (CallSignal::Hangup, CallState::Active { peer, call_id, .. })
                if same =>
            {
                self.end(peer, call_id, EndReason::RemoteHangup)
            }
            _ => vec![], // stale or unrelated
        }
    }

    /// The user accepted the incoming call.
    pub fn accept(&mut self, now: Instant) -> Vec<Action> {
        let CallState::RingingIn { peer, call_id, video, .. } = self.state.clone() else { return vec![] };
        self.state = CallState::Active { peer: peer.clone(), call_id, video, since: now };
        (self.local_video, self.remote_video) = (false, video);
        vec![
            Action::Send { to: peer.clone(), call_id, signal: CallSignal::Accept },
            Action::Started { peer, call_id, video },
        ]
    }

    /// The user declined the incoming call.
    pub fn reject(&mut self) -> Vec<Action> {
        let CallState::RingingIn { peer, call_id, .. } = self.state.clone() else { return vec![] };
        let mut out = vec![Action::Send { to: peer.clone(), call_id, signal: CallSignal::Reject }];
        out.extend(self.end(peer, call_id, EndReason::Declined));
        out
    }

    /// The user hung up (or cancelled while it was still ringing).
    pub fn hangup(&mut self) -> Vec<Action> {
        match self.state.clone() {
            CallState::Idle => vec![],
            CallState::RingingIn { .. } => self.reject(),
            CallState::RingingOut { peer, call_id, .. } | CallState::Active { peer, call_id, .. } => {
                let mut out = vec![Action::Send { to: peer.clone(), call_id, signal: CallSignal::Hangup }];
                out.extend(self.end(peer, call_id, EndReason::LocalHangup));
                out
            }
        }
    }

    /// Call regularly (about once a second): ends calls nobody answered.
    pub fn tick(&mut self, now: Instant) -> Vec<Action> {
        match self.state.clone() {
            CallState::RingingOut { peer, call_id, since, .. } if now.saturating_duration_since(since) >= RING_TIMEOUT => {
                let mut out = vec![Action::Send { to: peer.clone(), call_id, signal: CallSignal::Hangup }];
                out.extend(self.end(peer, call_id, EndReason::Timeout));
                out
            }
            CallState::RingingIn { peer, call_id, since, .. } if now.saturating_duration_since(since) >= RING_TIMEOUT => {
                self.end(peer, call_id, EndReason::Timeout)
            }
            _ => vec![],
        }
    }

    /// The connection to `peer` dropped.
    pub fn peer_disconnected(&mut self, peer: &UserId) -> Vec<Action> {
        match self.current() {
            Some((p, call_id, _)) if p == *peer => self.end(p, call_id, EndReason::ConnectionLost),
            _ => vec![],
        }
    }

    fn current(&self) -> Option<(UserId, Uuid, bool)> {
        match &self.state {
            CallState::Idle => None,
            CallState::RingingOut { peer, call_id, video, .. }
            | CallState::RingingIn { peer, call_id, video, .. }
            | CallState::Active { peer, call_id, video, .. } => Some((peer.clone(), *call_id, *video)),
        }
    }

    fn end(&mut self, peer: UserId, call_id: Uuid, reason: EndReason) -> Vec<Action> {
        self.state = CallState::Idle;
        (self.local_video, self.remote_video) = (false, false);
        vec![Action::Ended { peer, call_id, reason }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uid(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    fn send(to: &UserId, call_id: Uuid, signal: CallSignal) -> Action {
        Action::Send { to: to.clone(), call_id, signal }
    }

    /// A machine in `RingingOut` to bob.
    fn calling() -> (CallMachine, UserId, Uuid, Instant) {
        let (mut m, bob, id, t0) = (CallMachine::new(), uid("bob"), Uuid::new_v4(), Instant::now());
        m.start(bob.clone(), false, id, t0).unwrap();
        (m, bob, id, t0)
    }

    /// A machine in `RingingIn` from amy.
    fn ringing() -> (CallMachine, UserId, Uuid, Instant) {
        let (mut m, amy, id, t0) = (CallMachine::new(), uid("amy"), Uuid::new_v4(), Instant::now());
        m.on_signal(&amy, id, CallSignal::Ring { video: false }, t0);
        (m, amy, id, t0)
    }

    /// A machine in `Active` with bob.
    fn talking() -> (CallMachine, UserId, Uuid, Instant) {
        let (mut m, bob, id, t0) = calling();
        m.on_signal(&bob, id, CallSignal::Accept, t0);
        (m, bob, id, t0)
    }

    #[test]
    fn outgoing_call_rings_then_is_accepted() {
        let (mut m, bob, id, t0) = (CallMachine::new(), uid("bob"), Uuid::new_v4(), Instant::now());
        assert_eq!(m.start(bob.clone(), true, id, t0), Ok(vec![send(&bob, id, CallSignal::Ring { video: true })]));
        assert!(matches!(m.state(), CallState::RingingOut { video: true, .. }));
        assert_eq!(m.on_signal(&bob, id, CallSignal::Accept, t0), vec![Action::Started { peer: bob.clone(), call_id: id, video: true }]);
        assert!(matches!(m.state(), CallState::Active { .. }));
        assert_eq!(m.peer(), Some(&bob));
    }

    #[test]
    fn incoming_call_can_be_accepted() {
        let (mut m, amy, id, t0) = (CallMachine::new(), uid("amy"), Uuid::new_v4(), Instant::now());
        let acts = m.on_signal(&amy, id, CallSignal::Ring { video: true }, t0);
        assert_eq!(acts, vec![Action::Incoming { peer: amy.clone(), call_id: id, video: true }]);
        assert!(matches!(m.state(), CallState::RingingIn { .. }));
        assert_eq!(
            m.accept(t0),
            vec![send(&amy, id, CallSignal::Accept), Action::Started { peer: amy.clone(), call_id: id, video: true }]
        );
        assert!(matches!(m.state(), CallState::Active { .. }));
    }

    #[test]
    fn incoming_call_can_be_declined() {
        let (mut m, amy, id, _) = ringing();
        assert_eq!(
            m.reject(),
            vec![send(&amy, id, CallSignal::Reject), Action::Ended { peer: amy, call_id: id, reason: EndReason::Declined }]
        );
        assert_eq!(m.state(), &CallState::Idle);
    }

    #[test]
    fn remote_reject_ends_our_ring() {
        let (mut m, bob, id, t0) = calling();
        assert_eq!(m.on_signal(&bob, id, CallSignal::Reject, t0), vec![Action::Ended { peer: bob, call_id: id, reason: EndReason::Rejected }]);
        assert_eq!(m.state(), &CallState::Idle);
    }

    #[test]
    fn hangup_works_in_every_state() {
        assert_eq!(CallMachine::new().hangup(), vec![]);
        for (mut m, peer, id, _) in [calling(), talking()] {
            assert_eq!(
                m.hangup(),
                vec![send(&peer, id, CallSignal::Hangup), Action::Ended { peer, call_id: id, reason: EndReason::LocalHangup }]
            );
            assert_eq!(m.state(), &CallState::Idle);
        }
        let (mut m, peer, id, _) = ringing(); // hanging up while it rings = declining
        assert_eq!(
            m.hangup(),
            vec![send(&peer, id, CallSignal::Reject), Action::Ended { peer, call_id: id, reason: EndReason::Declined }]
        );
    }

    #[test]
    fn remote_hangup_ends_ringing_and_active_calls_without_replying() {
        for (mut m, peer, id, t0) in [calling(), ringing(), talking()] {
            assert_eq!(m.on_signal(&peer, id, CallSignal::Hangup, t0), vec![Action::Ended { peer, call_id: id, reason: EndReason::RemoteHangup }]);
            assert_eq!(m.state(), &CallState::Idle);
        }
    }

    #[test]
    fn a_second_call_gets_busy() {
        let (mut m, bob, id, t0) = talking();
        let (cy, other) = (uid("cy"), Uuid::new_v4());
        assert_eq!(m.on_signal(&cy, other, CallSignal::Ring { video: false }, t0), vec![send(&cy, other, CallSignal::Reject)]);
        assert!(matches!(m.state(), CallState::Active { call_id, .. } if *call_id == id));
        assert_eq!(m.peer(), Some(&bob));
        assert_eq!(m.start(cy, false, other, t0), Err(Busy));
    }

    #[test]
    fn duplicate_ring_is_ignored() {
        let (mut m, amy, id, t0) = ringing();
        assert_eq!(m.on_signal(&amy, id, CallSignal::Ring { video: false }, t0), vec![]);
        assert!(matches!(m.state(), CallState::RingingIn { .. }));
    }

    #[test]
    fn stale_and_unrelated_signals_are_ignored() {
        let (mut m, bob, id, t0) = calling();
        assert_eq!(m.on_signal(&bob, Uuid::new_v4(), CallSignal::Accept, t0), vec![]); // wrong call id
        assert_eq!(m.on_signal(&uid("cy"), id, CallSignal::Accept, t0), vec![]); // wrong peer
        assert_eq!(m.on_signal(&uid("cy"), id, CallSignal::Hangup, t0), vec![]);
        assert!(matches!(m.state(), CallState::RingingOut { .. }));
        let mut idle = CallMachine::new();
        for s in [CallSignal::Accept, CallSignal::Reject, CallSignal::Hangup] {
            assert_eq!(idle.on_signal(&bob, id, s, t0), vec![]);
        }
        assert_eq!(idle.state(), &CallState::Idle);
    }

    #[test]
    fn accept_and_reject_only_work_while_ringing_in() {
        let mut idle = CallMachine::new();
        assert_eq!((idle.accept(Instant::now()), idle.reject()), (vec![], vec![]));
        let (mut m, ..) = calling();
        assert_eq!((m.accept(Instant::now()), m.reject()), (vec![], vec![]));
        let (mut m, ..) = talking();
        assert_eq!((m.accept(Instant::now()), m.reject()), (vec![], vec![]));
        assert!(matches!(m.state(), CallState::Active { .. }));
    }

    #[test]
    fn unanswered_calls_time_out_but_active_calls_do_not() {
        let (mut m, bob, id, t0) = calling();
        assert_eq!(m.tick(t0 + RING_TIMEOUT - Duration::from_secs(1)), vec![]);
        assert_eq!(
            m.tick(t0 + RING_TIMEOUT),
            vec![send(&bob, id, CallSignal::Hangup), Action::Ended { peer: bob, call_id: id, reason: EndReason::Timeout }]
        );
        let (mut m, amy, id, t0) = ringing();
        assert_eq!(m.tick(t0 + RING_TIMEOUT), vec![Action::Ended { peer: amy, call_id: id, reason: EndReason::Timeout }]);
        let (mut m, _, _, t0) = talking();
        assert_eq!(m.tick(t0 + Duration::from_secs(3600)), vec![]);
        assert!(matches!(m.state(), CallState::Active { .. }));
    }

    #[test]
    fn losing_the_connection_ends_only_that_peers_call() {
        let (mut m, bob, id, _) = talking();
        assert_eq!(m.peer_disconnected(&uid("cy")), vec![]);
        assert_eq!(m.peer_disconnected(&bob), vec![Action::Ended { peer: bob, call_id: id, reason: EndReason::ConnectionLost }]);
        assert_eq!(m.state(), &CallState::Idle);
        assert_eq!(m.peer_disconnected(&uid("bob")), vec![]);
    }

    #[test]
    fn video_flags_start_from_the_ring_flag() {
        let (mut caller, bob, id, t0) = (CallMachine::new(), uid("bob"), Uuid::new_v4(), Instant::now());
        caller.start(bob.clone(), true, id, t0).unwrap();
        assert_eq!(caller.video(), (false, false), "not active yet");
        caller.on_signal(&bob, id, CallSignal::Accept, t0);
        assert_eq!(caller.video(), (true, false), "the caller rang with video: its camera is on");

        let (mut callee, amy, id2) = (CallMachine::new(), uid("amy"), Uuid::new_v4());
        callee.on_signal(&amy, id2, CallSignal::Ring { video: true }, t0);
        assert_eq!(callee.video(), (false, false), "ringing in");
        callee.accept(t0);
        assert_eq!(callee.video(), (false, true), "the callee sees the caller's video, its own is off");

        let (m, ..) = talking(); // voice call
        assert_eq!(m.video(), (false, false));
        assert_eq!(CallMachine::new().video(), (false, false));
    }

    #[test]
    fn set_video_tells_the_peer_once_per_change() {
        let (mut m, bob, id, _) = talking();
        assert_eq!(m.set_video(true), vec![send(&bob, id, CallSignal::Video { on: true })]);
        assert_eq!(m.video(), (true, false));
        assert!(m.set_video(true).is_empty(), "already on");
        assert_eq!(m.set_video(false), vec![send(&bob, id, CallSignal::Video { on: false })]);
        assert_eq!(m.video(), (false, false));
        assert!(m.set_video(false).is_empty(), "already off");
    }

    #[test]
    fn set_video_does_nothing_outside_an_active_call() {
        assert!(CallMachine::new().set_video(true).is_empty());
        let (mut calling, ..) = calling();
        assert!(calling.set_video(true).is_empty(), "still ringing");
        let (mut ringing, ..) = ringing();
        assert!(ringing.set_video(true).is_empty());
        assert_eq!(ringing.video(), (false, false));
    }

    #[test]
    fn the_peers_video_toggle_is_reported_on_change_only() {
        let (mut m, bob, id, t0) = talking();
        assert_eq!(m.on_signal(&bob, id, CallSignal::Video { on: true }, t0), vec![Action::PeerVideo { peer: bob.clone(), call_id: id, on: true }]);
        assert_eq!(m.video(), (false, true));
        assert!(m.on_signal(&bob, id, CallSignal::Video { on: true }, t0).is_empty(), "same again");
        assert_eq!(m.on_signal(&bob, id, CallSignal::Video { on: false }, t0), vec![Action::PeerVideo { peer: bob, call_id: id, on: false }]);
        assert_eq!(m.video(), (false, false));
    }

    #[test]
    fn video_signals_from_strangers_other_calls_or_no_call_are_ignored() {
        let (mut m, bob, id, t0) = talking();
        assert!(m.on_signal(&uid("zed"), id, CallSignal::Video { on: true }, t0).is_empty());
        assert!(m.on_signal(&bob, Uuid::new_v4(), CallSignal::Video { on: true }, t0).is_empty());
        assert_eq!(m.video(), (false, false));
        assert!(matches!(m.state(), CallState::Active { .. }), "the call is untouched");
        assert!(CallMachine::new().on_signal(&bob, id, CallSignal::Video { on: true }, t0).is_empty(), "no call");
        let (mut ringing, amy, rid, _) = ringing();
        assert!(ringing.on_signal(&amy, rid, CallSignal::Video { on: true }, t0).is_empty(), "not answered yet");
    }

    #[test]
    fn both_videos_can_be_on_and_everything_resets_with_the_call() {
        let (mut m, bob, id, t0) = talking();
        m.set_video(true);
        m.on_signal(&bob, id, CallSignal::Video { on: true }, t0);
        assert_eq!(m.video(), (true, true));
        m.on_signal(&bob, id, CallSignal::Hangup, t0);
        assert_eq!(m.video(), (false, false));
        let id2 = Uuid::new_v4();
        m.start(bob.clone(), false, id2, t0).unwrap();
        m.on_signal(&bob, id2, CallSignal::Accept, t0);
        assert_eq!(m.video(), (false, false), "the next call starts with no video");
    }
}
