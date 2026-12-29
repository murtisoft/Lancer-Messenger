//! Pure model of file transfers for the UI: what each transfer looks like right now.
//! Fed from `Event::File*` and from the user's own actions (accept / decline); no UI and no I/O here.

use std::{collections::HashMap, path::PathBuf};

use lancer_core::{
    delivery::{Tick, Ticks},
    engine::Event,
    identity::UserId,
};
use uuid::Uuid;

use crate::i18n::{tr, tr_args};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Incoming: waiting for our answer. Outgoing: waiting for theirs.
    Offered,
    Active,
    Done,
    Failed,
    Rejected,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Transfer {
    pub id: Uuid,
    /// The other side (files only exist in direct chats).
    pub peer: UserId,
    pub incoming: bool,
    pub name: String,
    pub size: u64,
    pub done: u64,
    pub state: State,
    /// Incoming: where it was saved. Outgoing: the source file.
    pub path: Option<PathBuf>,
    pub reason: Option<String>,
    /// Incoming: the preview picture of the file (WebP, already checked by the engine).
    pub preview: Option<Vec<u8>>,
    /// Incoming, accepted: the sender is busy and this many transfers wait before ours; `None` once data flows.
    pub queued: Option<u32>,
    /// Outgoing: the other side got the offer (`FileOfferAcked`, or it already answered it).
    pub offer_acked: bool,
}

impl Transfer {
    /// 0..=100.
    pub fn percent(&self) -> u32 {
        match (self.state, self.size) {
            (State::Done, _) => 100,
            (_, 0) => 0,
            (_, size) => (self.done.saturating_mul(100) / size).min(100) as u32,
        }
    }

    /// Nothing more will happen to this transfer.
    #[cfg(test)]
    pub fn is_finished(&self) -> bool {
        matches!(self.state, State::Done | State::Failed | State::Rejected)
    }

    /// Short line shown under the file name.
    pub fn status_text(&self) -> String {
        match (self.state, self.incoming) {
            (State::Offered, true) => tr("Wants to send you this file"),
            (State::Offered, false) => tr("Waiting for them to accept"),
            (State::Active, true) => match self.queued {
                Some(0) => tr("Waiting for a free slot (you are next)"),
                Some(n) => tr_args("Waiting for a free slot ({} ahead)", &[&n.to_string()]),
                None => tr_args("Receiving {}%", &[&self.percent().to_string()]),
            },
            (State::Active, false) => tr_args("Sending {}%", &[&self.percent().to_string()]),
            (State::Done, true) => match &self.path {
                Some(p) => tr_args("Saved to {}", &[&p.display().to_string()]),
                None => tr("Received"),
            },
            (State::Done, false) => tr("Sent"),
            (State::Failed, _) => tr_args("Failed: {}", &[self.reason.as_deref().unwrap_or("unknown error")]),
            (State::Rejected, true) => tr("Declined"),
            (State::Rejected, false) => tr("Declined by them"),
        }
    }
}

/// The size on a file card, formatted like in the history page.
pub use lancer_core::history::format_size;

type Key = (UserId, Uuid);

/// Ticks of an outgoing file card (12.5): the offer left (first tick); the second tick means the offer
/// reached the other side (`offer_acked`, or they already answered it). What they do with it (accept, decline,
/// cancel, a transfer that fails later) does not matter. A red cross only for an offer that never got there.
/// With several receivers (a group chat) one such failure shows and every receiver must have got it.
pub fn offer_ticks(items: impl IntoIterator<Item = (State, bool)>) -> Ticks {
    let items: Vec<(State, bool)> = items.into_iter().collect();
    if items.is_empty() {
        return Ticks::default();
    }
    let reached = |&(state, offer_acked): &(State, bool)| offer_acked || matches!(state, State::Active | State::Done | State::Rejected);
    let delivered = if items.iter().any(|i| !reached(i) && i.0 == State::Failed) {
        Tick::Cross
    } else if items.iter().all(reached) {
        Tick::Ok
    } else {
        Tick::Pending
    };
    Ticks { sent: Tick::Ok, delivered }
}

/// All transfers of this run, in the order they appeared.
#[derive(Default)]
pub struct Transfers {
    items: HashMap<Key, Transfer>,
    order: Vec<Key>,
    /// Previews of files we offer that arrived (as local events) before the card was registered.
    pending_previews: HashMap<Uuid, Vec<u8>>,
}

impl Transfers {
    fn insert(&mut self, t: Transfer) {
        let key = (t.peer.clone(), t.id);
        if self.items.insert(key.clone(), t).is_none() {
            self.order.push(key);
        }
    }

    /// We offered a file (`send_file` returned `id`).
    pub fn add_outgoing(&mut self, peer: UserId, id: Uuid, name: String, size: u64, path: PathBuf) {
        let preview = self.pending_previews.remove(&id);
        self.insert(Transfer { id, peer, incoming: false, name, size, done: 0, state: State::Offered, path: Some(path), reason: None, preview, queued: None, offer_acked: false });
    }

    /// A finished transfer read back from the saved history (no file path, so no Open button). `status` is the
    /// card text that was saved (`Sent`, `Declined by them`, `Failed: ...`): it gives the state back; `ticks` tell
    /// whether the offer of a send had got there (`None` for a received file).
    pub fn add_restored(&mut self, peer: UserId, id: Uuid, name: String, size: u64, incoming: bool, preview: Option<Vec<u8>>, status: &str, ticks: Option<lancer_core::delivery::Ticks>) {
        if self.find(id).is_some() {
            return;
        }
        let (state, reason) = if let Some(why) = status.strip_prefix("Failed: ") {
            (State::Failed, Some(why.to_string()))
        } else if status.starts_with("Declined") {
            (State::Rejected, None)
        } else {
            (State::Done, None)
        };
        let offer_acked = ticks.is_none_or(|t| t.delivered != lancer_core::delivery::Tick::Cross);
        let done = if state == State::Done { size } else { 0 };
        self.insert(Transfer { id, peer, incoming, name, size, done, state, path: None, reason, preview, queued: None, offer_acked });
    }

    /// Look up by transfer id alone (ids are unique UUIDs).
    pub fn find(&self, id: Uuid) -> Option<&Transfer> {
        self.items.values().find(|t| t.id == id)
    }

    pub fn get(&self, peer: &UserId, id: Uuid) -> Option<&Transfer> {
        self.items.get(&(peer.clone(), id))
    }

    /// Transfers with one peer, oldest first.
    #[cfg(test)]
    pub fn for_peer(&self, peer: &UserId) -> Vec<&Transfer> {
        self.order.iter().filter(|(p, _)| p == peer).filter_map(|k| self.items.get(k)).collect()
    }

    fn update(&mut self, peer: &UserId, id: Uuid, f: impl FnOnce(&mut Transfer)) -> Option<UserId> {
        let t = self.items.get_mut(&(peer.clone(), id))?;
        f(t);
        Some(peer.clone())
    }

    /// The user accepted an incoming offer (the engine sends no event for that).
    pub fn mark_accepted(&mut self, peer: &UserId, id: Uuid) -> Option<UserId> {
        self.update(peer, id, |t| t.state = State::Active)
    }

    /// Something went wrong locally (e.g. the accept could not be sent).
    pub fn mark_failed(&mut self, peer: &UserId, id: Uuid, reason: String) -> Option<UserId> {
        self.update(peer, id, |t| {
            t.state = State::Failed;
            t.reason = Some(reason);
        })
    }

    /// The user declined an incoming offer.
    pub fn mark_declined(&mut self, peer: &UserId, id: Uuid) -> Option<UserId> {
        self.update(peer, id, |t| t.state = State::Rejected)
    }

    /// Apply an engine event. Returns the peer whose chat changed, or `None` for unrelated events
    /// and for transfers we do not know.
    pub fn apply(&mut self, ev: &Event) -> Option<UserId> {
        match ev {
            Event::FileOffered { from, id, name, size } => {
                self.insert(Transfer {
                    id: *id,
                    peer: from.clone(),
                    incoming: true,
                    name: name.clone(),
                    size: *size,
                    done: 0,
                    state: State::Offered,
                    path: None,
                    reason: None,
                    preview: None,
                    queued: None,
                    offer_acked: false,
                });
                Some(from.clone())
            }
            Event::FilePreview { from, id, webp } => {
                let known = self.update(from, *id, |t| t.preview = Some(webp.clone()));
                if known.is_none() {
                    // our own offer, whose card is registered a moment later (`add_outgoing`)
                    self.pending_previews.insert(*id, webp.clone());
                }
                known
            }
            Event::FileQueued { from, id, ahead } => self.update(from, *id, |t| t.queued = Some(*ahead)),
            Event::FileOfferAcked { peer, id } => self.update(peer, *id, |t| t.offer_acked = true),
            Event::FileProgress { peer, id, done, total, .. } => self.update(peer, *id, |t| {
                t.offer_acked = true;
                t.queued = None;
                t.state = State::Active;
                t.done = *done;
                t.size = *total;
            }),
            Event::FileCompleted { peer, id, path, .. } => self.update(peer, *id, |t| {
                t.offer_acked = true;
                t.state = State::Done;
                t.done = t.size;
                t.path = Some(path.clone());
            }),
            Event::FileRejected { peer, id } => self.update(peer, *id, |t| {
                t.offer_acked = true;
                t.state = State::Rejected;
            }),
            Event::FileFailed { peer, id, reason, .. } => self.update(peer, *id, |t| {
                t.state = State::Failed;
                t.reason = Some(reason.clone());
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn progress(peer: &str, n: u128, done: u64, total: u64, incoming: bool) -> Event {
        Event::FileProgress { peer: u(peer), id: id(n), done, total, incoming }
    }

    #[test]
    fn sizes_are_formatted_1024_based() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(3_355_443), "3.2 MB");
        assert_eq!(format_size(1 << 30), "1.0 GB");
        assert!(format_size(u64::MAX).ends_with("TB"));
    }

    #[test]
    fn percent_is_clamped_and_safe_for_empty_files() {
        let mut t = Transfer {
            id: id(1), peer: u("amy"), incoming: false, name: "a".into(), size: 200, done: 50,
            state: State::Active, path: None, reason: None, preview: None, queued: None, offer_acked: true,
        };
        assert_eq!(t.percent(), 25);
        t.done = 500;
        assert_eq!(t.percent(), 100);
        t.size = 0;
        t.state = State::Active;
        assert_eq!(t.percent(), 0);
        t.state = State::Done;
        assert_eq!(t.percent(), 100);
    }

    #[test]
    fn outgoing_transfer_lifecycle() {
        let mut ts = Transfers::default();
        ts.add_outgoing(u("amy"), id(1), "a.txt".into(), 1000, "/src/a.txt".into());
        let t = ts.get(&u("amy"), id(1)).unwrap();
        assert_eq!((t.state, t.incoming), (State::Offered, false));
        assert_eq!(t.status_text(), "Waiting for them to accept");

        assert_eq!(ts.apply(&progress("amy", 1, 400, 1000, false)), Some(u("amy")));
        let t = ts.find(id(1)).unwrap();
        assert_eq!((t.state, t.percent()), (State::Active, 40));
        assert_eq!(t.status_text(), "Sending 40%");

        ts.apply(&Event::FileCompleted { peer: u("amy"), id: id(1), incoming: false, path: "/src/a.txt".into() });
        let t = ts.find(id(1)).unwrap();
        assert!(t.is_finished());
        assert_eq!((t.percent(), t.status_text()), (100, "Sent".to_string()));
    }

    #[test]
    fn incoming_transfer_lifecycle() {
        let mut ts = Transfers::default();
        let offer = Event::FileOffered { from: u("bob"), id: id(2), name: "pic.png".into(), size: 2048 };
        assert_eq!(ts.apply(&offer), Some(u("bob")));
        let t = ts.find(id(2)).unwrap();
        assert!(t.incoming && t.state == State::Offered);
        assert_eq!(t.status_text(), "Wants to send you this file");

        assert_eq!(ts.mark_accepted(&u("bob"), id(2)), Some(u("bob")));
        ts.apply(&progress("bob", 2, 1024, 2048, true));
        assert_eq!(ts.find(id(2)).unwrap().status_text(), "Receiving 50%");

        ts.apply(&Event::FileCompleted { peer: u("bob"), id: id(2), incoming: true, path: "/dl/pic.png".into() });
        let t = ts.find(id(2)).unwrap();
        assert_eq!(t.state, State::Done);
        assert_eq!(t.status_text(), "Saved to /dl/pic.png");
    }

    #[test]
    fn rejection_failure_and_local_answers() {
        let mut ts = Transfers::default();
        ts.add_outgoing(u("amy"), id(1), "a".into(), 10, "/a".into());
        ts.apply(&Event::FileRejected { peer: u("amy"), id: id(1) });
        let t = ts.find(id(1)).unwrap();
        assert_eq!((t.state, t.status_text()), (State::Rejected, "Declined by them".to_string()));

        ts.apply(&Event::FileOffered { from: u("bob"), id: id(2), name: "b".into(), size: 10 });
        ts.mark_declined(&u("bob"), id(2));
        assert_eq!(ts.find(id(2)).unwrap().status_text(), "Declined");

        ts.add_outgoing(u("amy"), id(3), "c".into(), 10, "/c".into());
        ts.apply(&Event::FileFailed { peer: u("amy"), id: id(3), incoming: false, reason: "cancelled".into() });
        let t = ts.find(id(3)).unwrap();
        assert_eq!((t.state, t.status_text()), (State::Failed, "Failed: cancelled".to_string()));

        ts.add_outgoing(u("amy"), id(4), "d".into(), 10, "/d".into());
        ts.mark_failed(&u("amy"), id(4), "no route".into());
        assert_eq!(ts.find(id(4)).unwrap().status_text(), "Failed: no route");
    }

    #[test]
    fn unknown_transfers_and_other_events_are_ignored() {
        let mut ts = Transfers::default();
        assert_eq!(ts.apply(&progress("amy", 9, 1, 2, true)), None);
        assert_eq!(ts.apply(&Event::FileRejected { peer: u("amy"), id: id(9) }), None);
        assert_eq!(ts.mark_accepted(&u("amy"), id(9)), None);
        assert!(ts.find(id(9)).is_none());
    }

    #[test]
    fn for_peer_keeps_order_and_filters() {
        let mut ts = Transfers::default();
        ts.add_outgoing(u("amy"), id(1), "first".into(), 1, "/1".into());
        ts.add_outgoing(u("bob"), id(2), "other".into(), 1, "/2".into());
        ts.add_outgoing(u("amy"), id(3), "second".into(), 1, "/3".into());
        let names: Vec<&str> = ts.for_peer(&u("amy")).iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["first", "second"]);
        assert_eq!(ts.for_peer(&u("nobody")).len(), 0);
    }

    #[test]
    fn our_own_preview_reaches_the_card_whichever_comes_first() {
        let preview = |n: u128| Event::FilePreview { from: u("amy"), id: id(n), webp: vec![1, 2, 3] };
        let mut ts = Transfers::default();
        // the preview event first, then the card
        assert_eq!(ts.apply(&preview(1)), None);
        ts.add_outgoing(u("amy"), id(1), "a.png".into(), 10, "/a.png".into());
        assert_eq!(ts.get(&u("amy"), id(1)).unwrap().preview, Some(vec![1, 2, 3]));
        // the card first, then the preview event
        ts.add_outgoing(u("amy"), id(2), "b.png".into(), 10, "/b.png".into());
        assert_eq!(ts.apply(&preview(2)), Some(u("amy")));
        assert_eq!(ts.get(&u("amy"), id(2)).unwrap().preview, Some(vec![1, 2, 3]));
        // a card without any preview stays without one
        ts.add_outgoing(u("amy"), id(3), "c.txt".into(), 10, "/c.txt".into());
        assert_eq!(ts.get(&u("amy"), id(3)).unwrap().preview, None);
    }
}

#[cfg(test)]
mod offer_tick_tests {
    use super::*;

    #[test]
    fn offer_cards_show_both_ticks() {
        let t = |sent, delivered| Ticks { sent, delivered };
        assert_eq!(offer_ticks([]), Ticks::default());
        assert_eq!(offer_ticks([(State::Offered, false)]), t(Tick::Ok, Tick::Pending), "not offer_acked yet");
        assert_eq!(offer_ticks([(State::Offered, true)]), t(Tick::Ok, Tick::Ok), "offer_acked, no answer needed");
        assert_eq!(offer_ticks([(State::Active, false)]), t(Tick::Ok, Tick::Ok));
        assert_eq!(offer_ticks([(State::Done, false)]), t(Tick::Ok, Tick::Ok));
        assert_eq!(offer_ticks([(State::Rejected, false)]), t(Tick::Ok, Tick::Ok), "they answered: no");
        assert_eq!(offer_ticks([(State::Failed, true)]), t(Tick::Ok, Tick::Ok), "cancelled or failed after it got there");
        assert_eq!(offer_ticks([(State::Failed, false)]), t(Tick::Ok, Tick::Cross), "it never got there");
    }

    #[test]
    fn a_group_chat_file_needs_every_offer_to_arrive() {
        assert_eq!(offer_ticks([(State::Done, false), (State::Offered, false)]).delivered, Tick::Pending);
        assert_eq!(offer_ticks([(State::Done, false), (State::Offered, true)]).delivered, Tick::Ok);
        assert_eq!(offer_ticks([(State::Done, false), (State::Failed, true)]).delivered, Tick::Ok);
        assert_eq!(offer_ticks([(State::Done, false), (State::Failed, false)]).delivered, Tick::Cross);
    }

    #[test]
    fn a_reloaded_card_shows_what_was_saved() {
        let ok = Ticks { sent: Tick::Ok, delivered: Tick::Ok };
        let gone = Ticks { sent: Tick::Ok, delivered: Tick::Cross };
        let mut ts = Transfers::default();
        let peer = UserId("bob@t".into());
        let mut restore = |status: &str, ticks| {
            let id = Uuid::new_v4();
            ts.add_restored(peer.clone(), id, "a.zip".into(), 10, false, None, status, ticks);
            let t = ts.get(&peer, id).unwrap();
            (t.state, t.offer_acked, t.reason.clone(), offer_ticks([(t.state, t.offer_acked)]).delivered)
        };
        assert_eq!(restore("Sent", Some(ok)), (State::Done, true, None, Tick::Ok));
        assert_eq!(restore("Declined by them", Some(ok)), (State::Rejected, true, None, Tick::Ok));
        assert_eq!(restore("Failed: cancelled", Some(ok)), (State::Failed, true, Some("cancelled".into()), Tick::Ok));
        assert_eq!(restore("Failed: cancelled", Some(gone)), (State::Failed, false, Some("cancelled".into()), Tick::Cross));
    }
}
