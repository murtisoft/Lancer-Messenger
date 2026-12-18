//! Who is visibly online. Turns raw `NetEvent`s into UI-level presence events.
//!
//! Rule: a peer is shown as online while it is connected AND its status is not `Stealth`.
//! (Stealth peers stay connected so messages still work, but look offline to everyone.)
//!
//! One exception: a stealth peer that messages us is *revealed* to us, listed with the status `Stealth`,
//! so its thread can be answered. That lasts until its status changes, or the program restarts.
//!
//! When the user picks a status, the app should call both
//! `Network::set_profile(..)` and `Discovery::set_stealth(status == Stealth)`.

use std::collections::{HashMap, HashSet};

use crate::{
    identity::UserId,
    model::{Profile, Status},
    net::NetEvent,
    protocol::Packet,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresenceEvent {
    /// Peer became visible (connected, or left stealth).
    Online(Profile),
    /// Visible peer changed name/avatar/status/role.
    Updated(Profile),
    /// Peer disconnected or went stealth.
    Offline(UserId),
}

#[derive(Default)]
pub struct Roster {
    known: HashMap<UserId, Profile>,
    shown: HashSet<UserId>,
    /// Stealth peers listed only because they messaged us (a subset of `shown`).
    revealed: HashSet<UserId>,
}

impl Roster {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed every `NetEvent`; returns a presence change if there is one.
    /// Non-presence packets are ignored (`None`), so the caller still handles them.
    pub fn handle(&mut self, ev: &NetEvent) -> Option<PresenceEvent> {
        match ev {
            NetEvent::Connected(p) => self.upsert(p.clone()),
            NetEvent::Disconnected(id) => {
                self.known.remove(id);
                self.revealed.remove(id);
                self.shown.remove(id).then(|| PresenceEvent::Offline(id.clone()))
            }
            NetEvent::Packet { from, packet: Packet::ProfileUpdate(p) }
                if p.id == *from && self.known.contains_key(from) =>
            {
                self.upsert(p.clone())
            }
            _ => None,
        }
    }

    /// A stealth peer just messaged us: list it, with its stealth status, if it is not listed already.
    pub fn reveal(&mut self, id: &UserId) -> Option<PresenceEvent> {
        let p = self.known.get(id).filter(|p| p.status == Status::Stealth)?;
        if !self.shown.insert(id.clone()) {
            return None;
        }
        self.revealed.insert(id.clone());
        Some(PresenceEvent::Online(p.clone()))
    }

    /// Currently visible peers, sorted by name.
    pub fn visible(&self) -> Vec<Profile> {
        let mut v: Vec<Profile> =
            self.shown.iter().filter_map(|id| self.known.get(id).cloned()).collect();
        v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        v
    }

    fn upsert(&mut self, p: Profile) -> Option<PresenceEvent> {
        if self.known.get(&p.id) == Some(&p) {
            return None; // nothing changed (e.g. repeated Connected)
        }
        let visible = p.status != Status::Stealth;
        let was_shown = self.shown.contains(&p.id);
        let old_status = self.known.get(&p.id).map(|o| o.status);
        self.known.insert(p.id.clone(), p.clone());
        if self.revealed.contains(&p.id) {
            if old_status == Some(p.status) {
                return Some(PresenceEvent::Updated(p)); // still stealth: stays revealed
            }
            self.revealed.remove(&p.id); // its status changed: the usual rules apply again
        }
        match (visible, was_shown) {
            (true, true) => Some(PresenceEvent::Updated(p)),
            (true, false) => {
                self.shown.insert(p.id.clone());
                Some(PresenceEvent::Online(p))
            }
            (false, true) => {
                self.shown.remove(&p.id);
                Some(PresenceEvent::Offline(p.id))
            }
            (false, false) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{identity::Identity, net::Network, trust::TrustStore};
    use std::time::Duration;
    use tokio::{sync::mpsc, time::timeout};
    use uuid::Uuid;

    fn prof(name: &str, status: Status) -> Profile {
        Profile { id: UserId(format!("{name}@t")), name: name.into(), avatar: None, status, role: None, display_name: String::new() }
    }

    fn id(name: &str) -> UserId {
        UserId(format!("{name}@t"))
    }

    fn update(p: &Profile) -> NetEvent {
        NetEvent::Packet { from: p.id.clone(), packet: Packet::ProfileUpdate(p.clone()) }
    }

    #[test]
    fn online_update_offline() {
        let mut r = Roster::new();
        let bob = prof("bob", Status::Online);
        assert_eq!(r.handle(&NetEvent::Connected(bob.clone())), Some(PresenceEvent::Online(bob.clone())));
        assert_eq!(r.handle(&NetEvent::Connected(bob.clone())), None, "repeat is a no-op");

        let busy = prof("bob", Status::Busy);
        assert_eq!(r.handle(&update(&busy)), Some(PresenceEvent::Updated(busy)));
        assert_eq!(r.handle(&NetEvent::Disconnected(id("bob"))), Some(PresenceEvent::Offline(id("bob"))));
        assert!(r.visible().is_empty());
        assert_eq!(r.handle(&NetEvent::Disconnected(id("bob"))), None);
    }

    #[test]
    fn stealth_looks_offline_but_stays_known() {
        let mut r = Roster::new();
        r.handle(&NetEvent::Connected(prof("bob", Status::Online)));
        let stealth = prof("bob", Status::Stealth);
        assert_eq!(r.handle(&update(&stealth)), Some(PresenceEvent::Offline(id("bob"))));
        assert!(r.visible().is_empty());
        // changes while hidden stay hidden
        assert_eq!(r.handle(&update(&prof("bobby", Status::Stealth))), None);
        // leaving stealth shows the latest profile
        let back = prof("bob", Status::Away);
        assert_eq!(r.handle(&update(&back)), Some(PresenceEvent::Online(back)));
        assert_eq!(r.visible().len(), 1);
    }

    #[test]
    fn connecting_while_stealth_stays_hidden() {
        let mut r = Roster::new();
        assert_eq!(r.handle(&NetEvent::Connected(prof("bob", Status::Stealth))), None);
        assert!(r.visible().is_empty());
        assert_eq!(r.handle(&NetEvent::Disconnected(id("bob"))), None);
    }

    #[test]
    fn spoofed_and_unknown_updates_ignored() {
        let mut r = Roster::new();
        r.handle(&NetEvent::Connected(prof("bob", Status::Online)));
        let spoof = NetEvent::Packet {
            from: id("bob"),
            packet: Packet::ProfileUpdate(prof("eve", Status::Online)),
        };
        assert_eq!(r.handle(&spoof), None);
        assert_eq!(r.handle(&update(&prof("zed", Status::Online))), None, "never connected");
        assert_eq!(r.visible().len(), 1);
    }

    #[test]
    fn visible_sorted_by_name() {
        let mut r = Roster::new();
        for n in ["carl", "Amy", "bob"] {
            r.handle(&NetEvent::Connected(prof(n, Status::Online)));
        }
        let names: Vec<_> = r.visible().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["Amy", "bob", "carl"]);
    }

    async fn next_presence(rx: &mut mpsc::Receiver<NetEvent>, r: &mut Roster) -> PresenceEvent {
        loop {
            let ev = timeout(Duration::from_secs(3), rx.recv()).await.expect("timed out").expect("closed");
            if let Some(p) = r.handle(&ev) {
                return p;
            }
        }
    }

    async fn node(p: Profile) -> (Network, mpsc::Receiver<NetEvent>) {
        let identity = Identity::generate(p.id.clone()).unwrap();
        Network::start(p, &identity, TrustStore::in_memory(), "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn status_changes_propagate_over_network() {
        let amy = prof("amy", Status::Online);
        let (a, _ra) = node(amy.clone()).await;
        let (b, mut rb) = node(prof("bob", Status::Online)).await;
        let mut roster = Roster::new();

        a.connect(b.local_addr()).await.unwrap();
        assert_eq!(next_presence(&mut rb, &mut roster).await, PresenceEvent::Online(amy.clone()));

        a.set_profile(Profile { status: Status::Stealth, ..amy.clone() }).await.unwrap();
        assert_eq!(next_presence(&mut rb, &mut roster).await, PresenceEvent::Offline(id("amy")));

        let renamed = Profile { name: "Amy B".into(), role: Some("Family".into()), ..amy.clone() };
        a.set_profile(renamed.clone()).await.unwrap();
        assert_eq!(next_presence(&mut rb, &mut roster).await, PresenceEvent::Online(renamed.clone()));

        let busy = Profile { status: Status::Busy, ..renamed };
        a.set_profile(busy.clone()).await.unwrap();
        assert_eq!(next_presence(&mut rb, &mut roster).await, PresenceEvent::Updated(busy));

        // Stealth peers still receive packets normally.
        a.set_profile(Profile { status: Status::Stealth, ..amy.clone() }).await.unwrap();
        b.send(&id("amy"), Packet::Ack { id: Uuid::new_v4() }).await.unwrap();

        assert!(a.set_profile(prof("mallory", Status::Online)).await.is_err(), "id is fixed");
        a.shutdown();
    }
}
