//! Things worth telling the user about (sound, toast, badge). The engine only *emits* these;
//! deciding what to do with them (muted, focused chat, window hidden...) is the app's job.
//!
//! All variants (messages, peers online, calls, files, nudges) are emitted by the engine.

use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::identity::UserId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotifyEvent {
    /// A direct message arrived (first delivery only; retries are not repeated).
    MessageReceived { from: UserId },
    /// A group message arrived.
    GroupChatMessageReceived { group: Uuid, from: UserId },
    /// A peer became visible online (profile updates do not count).
    PeerOnline { peer: UserId },
    IncomingCall { from: UserId },
    CallEnded { peer: UserId },
    FileOffer { from: UserId },
    FileComplete { peer: UserId },
    FileFailed { peer: UserId },
    /// A peer nudged us (direct chat or a group we share).
    Nudge { from: UserId },
}

/// Nudges are limited to one per chat per `NUDGE_COOLDOWN`; the sender's button and the
/// receiver both use this, so a nudge inside the cooldown is ignored. Pure: the caller passes `now`.
pub const NUDGE_COOLDOWN: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct NudgeGate {
    last: Option<Instant>,
}

impl NudgeGate {
    /// True (and starts a new cooldown) if a nudge is allowed at `now`.
    pub fn try_pass(&mut self, now: Instant) -> bool {
        if self.ready_at(now) {
            self.last = Some(now);
            true
        } else {
            false
        }
    }

    /// Would a nudge pass at `now`? Does not change anything.
    pub fn ready_at(&self, now: Instant) -> bool {
        self.last.map_or(true, |l| now.saturating_duration_since(l) >= NUDGE_COOLDOWN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nudge_gate_blocks_for_five_seconds() {
        let t0 = Instant::now();
        let mut g = NudgeGate::default();
        assert!(g.try_pass(t0));
        assert!(!g.try_pass(t0 + Duration::from_secs(4)));
        assert!(!g.ready_at(t0 + Duration::from_millis(4999)));
        assert!(g.try_pass(t0 + Duration::from_secs(5)));
        assert!(!g.try_pass(t0 + Duration::from_secs(6)));
    }
}
