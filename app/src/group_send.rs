//! One file offered to several group chat members (pure): their transfers seen together as one card.

use std::path::PathBuf;

use lancer_core::identity::UserId;
use uuid::Uuid;

use crate::{
    i18n::{tr, tr_args},
    transfers::{State, Transfers},
};

/// One file offered to several group chat members: one transfer per person, shown as one card.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupSend {
    pub group: Uuid,
    pub name: String,
    pub size: u64,
    pub path: PathBuf,
    members: Vec<Member>,
    /// The finished card is in the history.
    saved: std::cell::Cell<bool>,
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
    /// The offer reached them (see `Transfer::offer_acked`).
    pub offer_acked: bool,
    pub percent: u32,
    pub text: String,
    /// The failure reason in English (empty unless failed): the saved card text is built from it, never from `text`.
    pub why: String,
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

impl GroupSummary {
    /// Status text of the finished card in the history. It stays English on purpose:
    /// `Transfers::add_restored` reads it back (`Failed: `, `Declined`).
    pub fn saved_status(&self) -> String {
        let count = |st: State| self.peers.iter().filter(|p| p.state == st).count();
        let (done, failed, declined) = (count(State::Done), count(State::Failed), count(State::Rejected));
        if done > 0 {
            let mut t = format!("Sent to {done} of {}", self.peers.len());
            if declined > 0 {
                t.push_str(&format!(", {declined} declined"));
            }
            if failed > 0 {
                t.push_str(&format!(", {failed} failed"));
            }
            t
        } else if failed > 0 {
            let why = self.peers.iter().find(|p| p.state == State::Failed).map(|p| p.why.as_str()).unwrap_or_default();
            format!("Failed: {why}")
        } else {
            "Declined by them".to_string()
        }
    }
}

impl GroupSend {
    /// `offers`: one entry per recipient, as returned by `Engine::send_file_to_many` (errors as text).
    pub fn new(group: Uuid, name: String, size: u64, path: PathBuf, offers: Vec<(UserId, Result<Uuid, String>)>) -> GroupSend {
        GroupSend { group, name, size, path, members: offers.into_iter().map(|(peer, offer)| Member { peer, offer }).collect(), saved: Default::default() }
    }

    /// `true` the first time only: the caller then saves the finished card.
    pub fn mark_saved(&self) -> bool {
        !self.saved.replace(true)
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
                Err(e) => PeerStatus { peer: m.peer.clone(), state: State::Failed, offer_acked: false, percent: 0, text: tr_args("Failed: {}", &[e.as_str()]), why: e.clone() },
                Ok(id) => match transfers.get(&m.peer, *id) {
                    Some(t) => PeerStatus { peer: m.peer.clone(), state: t.state, offer_acked: t.offer_acked, percent: t.percent(), text: t.status_text(), why: t.reason.clone().unwrap_or_default() },
                    None => PeerStatus { peer: m.peer.clone(), state: State::Failed, offer_acked: false, percent: 0, text: tr("Failed: unknown transfer"), why: "unknown transfer".into() },
                },
            })
            .collect();
        let count = |s: State| peers.iter().filter(|p| p.state == s).count();
        let (total, done, failed, declined) = (peers.len(), count(State::Done), count(State::Failed), count(State::Rejected));
        let (d, t, f, x) = (done.to_string(), total.to_string(), failed.to_string(), declined.to_string());
        let text = match (failed > 0, declined > 0) {
            (false, false) => tr_args("{} of {} done", &[&d, &t]),
            (true, false) => tr_args("{} of {} done, {} failed", &[&d, &t, &f]),
            (false, true) => tr_args("{} of {} done, {} declined", &[&d, &t, &x]),
            (true, true) => tr_args("{} of {} done, {} failed, {} declined", &[&d, &t, &f, &x]),
        };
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
    use lancer_core::engine::Event;

    fn u(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn progress(peer: &str, n: u128, done: u64, total: u64, incoming: bool) -> Event {
        Event::FileProgress { peer: u(peer), id: id(n), done, total, incoming }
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
