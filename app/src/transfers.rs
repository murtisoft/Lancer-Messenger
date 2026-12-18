//! Pure model of file transfers for the UI: what each transfer looks like right now.
//! Fed from `Event::File*` and from the user's own actions (accept / decline); no UI and no I/O here.

use std::{collections::HashMap, path::PathBuf};

use lancer_core::{
    delivery::{Tick, Ticks},
    engine::Event,
    identity::UserId,
};
use uuid::Uuid;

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
            (State::Offered, true) => "Wants to send you this file".into(),
            (State::Offered, false) => "Waiting for them to accept".into(),
            (State::Active, true) => match self.queued {
                Some(0) => "Waiting for a free slot (you are next)".into(),
                Some(n) => format!("Waiting for a free slot ({n} ahead)"),
                None => format!("Receiving {}%", self.percent()),
            },
            (State::Active, false) => format!("Sending {}%", self.percent()),
            (State::Done, true) => match &self.path {
                Some(p) => format!("Saved to {}", p.display()),
                None => "Received".into(),
            },
            (State::Done, false) => "Sent".into(),
            (State::Failed, _) => format!("Failed: {}", self.reason.as_deref().unwrap_or("unknown error")),
            (State::Rejected, true) => "Declined".into(),
            (State::Rejected, false) => "Declined by them".into(),
        }
    }
}

/// 1024-based, one decimal from KB up: `0 B`, `512 B`, `1.5 KB`, `3.2 MB`, `1.0 GB`.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

type Key = (UserId, Uuid);

/// Ticks of an outgoing file card (12.5): the offer left (first tick); the second tick means the other side
/// answered it (accepted, running, done or declined). A failed transfer is a red cross; with several
/// receivers (a group chat) one failure shows and every receiver must have answered for the second tick.
pub fn file_ticks(states: impl IntoIterator<Item = State>) -> Ticks {
    let states: Vec<State> = states.into_iter().collect();
    if states.is_empty() {
        return Ticks::default();
    }
    let received = if states.contains(&State::Failed) {
        Tick::Cross
    } else if states.iter().all(|s| matches!(s, State::Active | State::Done | State::Rejected)) {
        Tick::Ok
    } else {
        Tick::Pending
    };
    Ticks { sent: Tick::Ok, received }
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
        self.insert(Transfer { id, peer, incoming: false, name, size, done: 0, state: State::Offered, path: Some(path), reason: None, preview, queued: None });
    }

    /// A finished transfer read back from the saved history (no file path, so no Open button).
    pub fn add_restored(&mut self, peer: UserId, id: Uuid, name: String, size: u64, incoming: bool, preview: Option<Vec<u8>>) {
        if self.find(id).is_none() {
            self.insert(Transfer { id, peer, incoming, name, size, done: size, state: State::Done, path: None, reason: None, preview, queued: None });
        }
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
            Event::FileProgress { peer, id, done, total, .. } => self.update(peer, *id, |t| {
                t.queued = None;
                t.state = State::Active;
                t.done = *done;
                t.size = *total;
            }),
            Event::FileCompleted { peer, id, path, .. } => self.update(peer, *id, |t| {
                t.state = State::Done;
                t.done = t.size;
                t.path = Some(path.clone());
            }),
            Event::FileRejected { peer, id } => self.update(peer, *id, |t| t.state = State::Rejected),
            Event::FileFailed { peer, id, reason, .. } => self.update(peer, *id, |t| {
                t.state = State::Failed;
                t.reason = Some(reason.clone());
            }),
            _ => None,
        }
    }
}

/// One file offered to several group chat members: one transfer per person, shown as one card.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupSend {
    pub group: Uuid,
    pub name: String,
    pub size: u64,
    pub path: PathBuf,
    members: Vec<Member>,
}

#[derive(Clone, Debug, PartialEq)]
struct Member {
    peer: UserId,
    /// The transfer id, or why no offer could be made.
    offer: Result<Uuid, String>,
}

/// What one person is doing in a `GroupSend`.
#[derive(Clone, Debug, PartialEq)]
pub struct PeerStatus {
    pub peer: UserId,
    pub state: State,
    pub percent: u32,
    pub text: String,
}

/// The combined picture of a `GroupSend`.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupSummary {
    /// Card line: `5 of 7 done`, plus `, 1 failed` / `, 1 declined` when there are such.
    pub text: String,
    /// Average progress of the members still in play (not declined, not failed), 0..=100.
    pub percent: u32,
    /// Nothing more will happen to any of the transfers.
    pub finished: bool,
    pub peers: Vec<PeerStatus>,
}

impl GroupSend {
    /// `offers`: one entry per recipient, as returned by `Engine::send_file_to_many` (errors as text).
    pub fn new(group: Uuid, name: String, size: u64, path: PathBuf, offers: Vec<(UserId, Result<Uuid, String>)>) -> GroupSend {
        GroupSend { group, name, size, path, members: offers.into_iter().map(|(peer, offer)| Member { peer, offer }).collect() }
    }

    /// The transfers that were really offered, for registering them in `Transfers`.
    pub fn offered(&self) -> Vec<(UserId, Uuid)> {
        self.members.iter().filter_map(|m| m.offer.as_ref().ok().map(|id| (m.peer.clone(), *id))).collect()
    }

    /// The picture of the file for the group card: the first recipient's preview (all get the same one).
    pub fn preview(&self, transfers: &Transfers) -> Option<Vec<u8>> {
        self.members.iter().find_map(|m| m.offer.as_ref().ok().and_then(|id| transfers.get(&m.peer, *id)).and_then(|t| t.preview.clone()))
    }

    /// Look at the transfers and say how the whole send is going.
    pub fn summary(&self, transfers: &Transfers) -> GroupSummary {
        let peers: Vec<PeerStatus> = self
            .members
            .iter()
            .map(|m| match &m.offer {
                Err(e) => PeerStatus { peer: m.peer.clone(), state: State::Failed, percent: 0, text: format!("Failed: {e}") },
                Ok(id) => match transfers.get(&m.peer, *id) {
                    Some(t) => PeerStatus { peer: m.peer.clone(), state: t.state, percent: t.percent(), text: t.status_text() },
                    None => PeerStatus { peer: m.peer.clone(), state: State::Failed, percent: 0, text: "Failed: unknown transfer".into() },
                },
            })
            .collect();
        let count = |s: State| peers.iter().filter(|p| p.state == s).count();
        let (total, done, failed, declined) = (peers.len(), count(State::Done), count(State::Failed), count(State::Rejected));
        let mut text = format!("{done} of {total} done");
        if failed > 0 {
            text.push_str(&format!(", {failed} failed"));
        }
        if declined > 0 {
            text.push_str(&format!(", {declined} declined"));
        }
        // declined and failed members no longer move: only those still in play count for the progress
        let live: Vec<usize> = peers.iter().filter(|p| matches!(p.state, State::Offered | State::Active | State::Done)).map(|p| p.percent as usize).collect();
        let percent = if live.is_empty() { 0 } else { (live.iter().sum::<usize>() / live.len()) as u32 };
        let finished = peers.iter().all(|p| matches!(p.state, State::Done | State::Failed | State::Rejected));
        GroupSummary { text, percent, finished, peers }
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
            state: State::Active, path: None, reason: None, preview: None, queued: None,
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

    fn group_of(names: &[&str]) -> (Transfers, GroupSend) {
        let mut ts = Transfers::default();
        let offers: Vec<_> = names.iter().enumerate().map(|(i, n)| (u(n), Ok(id(10 + i as u128)))).collect();
        let g = GroupSend::new(id(99), "f.bin".into(), 200, "/src/f.bin".into(), offers);
        for (peer, tid) in g.offered() {
            ts.add_outgoing(peer, tid, "f.bin".into(), 200, "/src/f.bin".into());
        }
        (ts, g)
    }

    fn completed(peer: &str, n: u128) -> Event {
        Event::FileCompleted { peer: u(peer), id: id(n), incoming: false, path: "/x".into() }
    }

    #[test]
    fn group_summary_counts_done_and_averages_progress() {
        let (mut ts, g) = group_of(&["amy", "bob", "cy", "dan"]);
        let s = g.summary(&ts);
        assert_eq!((s.text.as_str(), s.percent, s.finished), ("0 of 4 done", 0, false));
        ts.apply(&completed("amy", 10));
        ts.apply(&progress("bob", 11, 100, 200, false));
        let s = g.summary(&ts);
        assert_eq!((s.text.as_str(), s.percent, s.finished), ("1 of 4 done", 37, false)); // (100 + 50) / 4
        assert_eq!(s.peers.len(), 4);
        assert_eq!(s.peers[0].state, State::Done);
    }

    #[test]
    fn group_percent_counts_only_members_still_in_play() {
        let (mut ts, g) = group_of(&["amy", "bob", "cy"]);
        ts.apply(&completed("amy", 10));
        ts.apply(&Event::FileRejected { peer: u("bob"), id: id(11) });
        ts.apply(&progress("cy", 12, 100, 200, false));
        assert_eq!(g.summary(&ts).percent, 75, "amy 100 and cy 50; bob declined does not pull it down");
        let (mut ts, g) = group_of(&["amy", "bob"]);
        ts.apply(&Event::FileRejected { peer: u("amy"), id: id(10) });
        ts.apply(&Event::FileFailed { peer: u("bob"), id: id(11), incoming: false, reason: "x".into() });
        let s = g.summary(&ts);
        assert_eq!((s.percent, s.finished), (0, true), "nobody in play is 0, not 100");
    }

    #[test]
    fn a_group_card_takes_the_preview_of_any_recipient() {
        let (mut ts, g) = group_of(&["amy", "bob"]);
        assert_eq!(g.preview(&ts), None);
        let ev = Event::FilePreview { from: u("bob"), id: id(11), webp: vec![1, 2] };
        assert_eq!(ts.apply(&ev), Some(u("bob")), "the card is redrawn");
        assert_eq!(g.preview(&ts), Some(vec![1, 2]));
    }

    #[test]
    fn group_summary_reports_failures_declines_and_when_it_is_over() {
        let (mut ts, g) = group_of(&["amy", "bob", "cy"]);
        ts.apply(&completed("amy", 10));
        ts.apply(&Event::FileRejected { peer: u("bob"), id: id(11) });
        assert!(!g.summary(&ts).finished, "cy has not answered yet");
        ts.apply(&Event::FileFailed { peer: u("cy"), id: id(12), incoming: false, reason: "connection lost".into() });
        let s = g.summary(&ts);
        assert_eq!(s.text, "1 of 3 done, 1 failed, 1 declined");
        assert!(s.finished);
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

    #[test]
    fn group_offers_that_never_went_out_count_as_failed() {
        let offers = vec![(u("amy"), Ok(id(10))), (u("bob"), Err("not connected to bob@t".to_string()))];
        let g = GroupSend::new(id(99), "f".into(), 10, "/f".into(), offers);
        assert_eq!(g.offered(), vec![(u("amy"), id(10))], "only real offers are registered");
        let mut ts = Transfers::default();
        ts.add_outgoing(u("amy"), id(10), "f".into(), 10, "/f".into());
        ts.apply(&Event::FileCompleted { peer: u("amy"), id: id(10), incoming: false, path: "/x".into() });
        let s = g.summary(&ts);
        assert_eq!(s.text, "1 of 2 done, 1 failed");
        assert!(s.finished);
        assert!(s.peers[1].text.contains("not connected"));
    }
}

#[cfg(test)]
mod file_tick_tests {
    use super::*;

    #[test]
    fn file_cards_show_both_ticks() {
        let t = |sent, received| Ticks { sent, received };
        assert_eq!(file_ticks([]), Ticks::default());
        assert_eq!(file_ticks([State::Offered]), t(Tick::Ok, Tick::Pending), "waiting for their answer");
        assert_eq!(file_ticks([State::Active]), t(Tick::Ok, Tick::Ok));
        assert_eq!(file_ticks([State::Done]), t(Tick::Ok, Tick::Ok));
        assert_eq!(file_ticks([State::Rejected]), t(Tick::Ok, Tick::Ok), "they answered: no");
        assert_eq!(file_ticks([State::Failed]), t(Tick::Ok, Tick::Cross));
    }

    #[test]
    fn a_group_chat_file_needs_every_answer() {
        assert_eq!(file_ticks([State::Done, State::Offered]).received, Tick::Pending);
        assert_eq!(file_ticks([State::Done, State::Active]).received, Tick::Ok);
        assert_eq!(file_ticks([State::Done, State::Failed]).received, Tick::Cross);
    }
}
