//! Which incoming messages we already have, so a re-sent one is shown only once.

use super::*;

/// Bounded memory of received message ids.
#[derive(Default)]
pub(super) struct Seen {
    order: VecDeque<(UserId, Uuid)>,
    set: HashSet<(UserId, Uuid)>,
    /// Peers whose saved messages are already in `set`.
    loaded: HashSet<UserId>,
}

impl Seen {
    const CAP: usize = 4096;

    /// Remember what the saved direct chat with `from` already holds (read once per peer): a sender
    /// re-sends what was never acked, also after we restarted.
    pub(super) fn load_saved(&mut self, history: &History, from: &UserId) {
        if !self.loaded.insert(from.clone()) {
            return;
        }
        match history.load(&ChatId::Direct(from.clone()), None) {
            Ok(saved) => {
                for m in saved.iter().filter(|m| !m.outgoing) {
                    self.first_time(from, m.id);
                }
            }
            Err(e) => crate::debuglog::warn(format!("reading history failed: {e:#}")),
        }
    }

    /// True the first time `(from, id)` is seen.
    pub(super) fn first_time(&mut self, from: &UserId, id: Uuid) -> bool {
        let key = (from.clone(), id);
        if !self.set.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        if self.order.len() > Self::CAP {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}
