//! Group chat picker state (pure, no UI): the peer hierarchy (roles, then "Others") with a selection,
//! tri-state checkboxes per role and for everyone. The UI only displays this.
//! Locked peers (already members when inviting) are shown checked but cannot be changed and are not
//! counted by the role / everyone boxes.

use std::collections::{BTreeMap, BTreeSet};

use lancer_core::{identity::UserId, listing::OTHERS_TITLE, model::Profile};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickPeer {
    pub id: UserId,
    pub name: String,
}

/// One role of the hierarchy ("Family", ..., "Others").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickRole {
    pub title: String,
    pub peers: Vec<PickPeer>,
}

/// State of a checkbox that stands for several peers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tri {
    Unchecked,
    Partial,
    Checked,
}

fn by_name(mut v: Vec<PickPeer>) -> Vec<PickPeer> {
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    v
}

/// The hierarchy offered by the picker: named roles A to Z, then "Others" (people without a
/// role). Ourselves and peers for whom `online` is false are left out; empty roles do not appear.
pub fn build_roles(profiles: &[Profile], online: impl Fn(&UserId) -> bool, me: &UserId) -> Vec<PickRole> {
    let mut named: BTreeMap<String, Vec<PickPeer>> = BTreeMap::new();
    let mut others: Vec<PickPeer> = Vec::new();
    for p in profiles {
        if &p.id == me || !online(&p.id) {
            continue;
        }
        let peer = PickPeer { id: p.id.clone(), name: p.shown_name().to_string() };
        match p.role.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            Some(g) => named.entry(g.to_string()).or_default().push(peer),
            None => others.push(peer),
        }
    }
    let mut out: Vec<PickRole> = named.into_iter().map(|(title, peers)| PickRole { title, peers: by_name(peers) }).collect();
    out.sort_by_key(|g| g.title.to_lowercase());
    if !others.is_empty() {
        out.push(PickRole { title: OTHERS_TITLE.to_string(), peers: by_name(others) });
    }
    out
}

pub struct Picker {
    roles: Vec<PickRole>,
    selected: BTreeSet<UserId>,
    locked: BTreeSet<UserId>,
}

impl Picker {
    pub fn new(roles: Vec<PickRole>, locked: impl IntoIterator<Item = UserId>) -> Self {
        Picker { roles, selected: BTreeSet::new(), locked: locked.into_iter().collect() }
    }

    /// Replace the hierarchy. The checks of people no longer in it are kept, unused until they are back.
    /// `false` when nothing changed.
    pub fn set_roles(&mut self, roles: Vec<PickRole>) -> bool {
        if roles == self.roles {
            return false;
        }
        self.roles = roles;
        true
    }

    pub fn roles(&self) -> &[PickRole] {
        &self.roles
    }

    pub fn is_locked(&self, id: &UserId) -> bool {
        self.locked.contains(id)
    }

    /// Checked in the list: chosen by the user, or locked (already a member).
    pub fn is_checked(&self, id: &UserId) -> bool {
        self.selected.contains(id) || self.locked.contains(id)
    }

    pub fn toggle_peer(&mut self, id: &UserId) {
        if self.locked.contains(id) {
            return;
        }
        if !self.selected.remove(id) {
            self.selected.insert(id.clone());
        }
    }

    /// Peers of `roles[i]` (or of all roles when `None`) that can still be chosen.
    fn free_ids(&self, role: Option<usize>) -> Vec<UserId> {
        let pick = |g: &PickRole| g.peers.iter().filter(|p| !self.locked.contains(&p.id)).map(|p| p.id.clone()).collect::<Vec<_>>();
        match role {
            Some(i) => self.roles.get(i).map(pick).unwrap_or_default(),
            None => self.roles.iter().flat_map(pick).collect(),
        }
    }

    fn state_of(&self, ids: &[UserId]) -> Tri {
        let chosen = ids.iter().filter(|id| self.selected.contains(*id)).count();
        if chosen == 0 {
            Tri::Unchecked
        } else if chosen == ids.len() {
            Tri::Checked
        } else {
            Tri::Partial
        }
    }

    /// Box of one role. A role with nothing left to choose reads `Unchecked`.
    pub fn role_state(&self, i: usize) -> Tri {
        self.state_of(&self.free_ids(Some(i)))
    }

    /// Everything chosen -> clear the role; otherwise choose all of it.
    pub fn toggle_role(&mut self, i: usize) {
        let ids = self.free_ids(Some(i));
        self.set_all(&ids, self.state_of(&ids) != Tri::Checked);
    }

    /// The "Everyone" box.
    pub fn all_state(&self) -> Tri {
        self.state_of(&self.free_ids(None))
    }

    pub fn toggle_all(&mut self) {
        let ids = self.free_ids(None);
        if self.state_of(&ids) == Tri::Checked {
            self.selected.clear(); // also those who are away just now
        } else {
            self.set_all(&ids, true);
        }
    }

    fn set_all(&mut self, ids: &[UserId], on: bool) {
        for id in ids {
            if on {
                self.selected.insert(id.clone());
            } else {
                self.selected.remove(id);
            }
        }
    }

    /// Chosen peers in display order (locked ones are not included).
    pub fn selected(&self) -> Vec<UserId> {
        self.roles.iter().flat_map(|g| g.peers.iter()).filter(|p| self.selected.contains(&p.id)).map(|p| p.id.clone()).collect()
    }

    pub fn count(&self) -> usize {
        self.selected().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lancer_core::model::Status;

    fn uid(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    fn prof(n: &str, role: Option<&str>) -> Profile {
        Profile { id: uid(n), name: n.to_string(), avatar: None, status: Status::Online, role: role.map(String::from), display_name: String::new() }
    }

    /// Family: amy, bob (and "off", offline) / Work: cy / Others: zed. "me" is left out.
    fn sample() -> Vec<PickRole> {
        let all = [prof("bob", Some("Family")), prof("amy", Some("Family")), prof("zed", None), prof("cy", Some("Work")), prof("me", None), prof("off", Some("Family"))];
        build_roles(&all, |id| id.0 != "off@t", &uid("me"))
    }

    #[test]
    fn hierarchy_is_sorted_and_leaves_out_me_and_offline_peers() {
        let g = sample();
        let titles: Vec<&str> = g.iter().map(|x| x.title.as_str()).collect();
        assert_eq!(titles, vec!["Family", "Work", OTHERS_TITLE]);
        let family: Vec<&str> = g[0].peers.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(family, vec!["amy", "bob"]);
        assert_eq!(g[2].peers.len(), 1);
    }

    #[test]
    fn role_and_everyone_boxes_follow_the_peers() {
        let mut p = Picker::new(sample(), []);
        assert_eq!((p.role_state(0), p.all_state()), (Tri::Unchecked, Tri::Unchecked));
        p.toggle_peer(&uid("amy"));
        assert_eq!((p.role_state(0), p.all_state()), (Tri::Partial, Tri::Partial));
        p.toggle_peer(&uid("bob"));
        assert_eq!((p.role_state(0), p.role_state(1), p.all_state()), (Tri::Checked, Tri::Unchecked, Tri::Partial));
        p.toggle_role(0); // everything chosen -> clears the role
        assert_eq!(p.role_state(0), Tri::Unchecked);
        p.toggle_peer(&uid("amy"));
        p.toggle_role(0); // partial -> chooses all of it
        assert_eq!(p.role_state(0), Tri::Checked);
        assert_eq!(p.count(), 2);
    }

    #[test]
    fn everyone_box_selects_and_clears_all() {
        let mut p = Picker::new(sample(), []);
        p.toggle_all();
        assert_eq!((p.all_state(), p.count()), (Tri::Checked, 4));
        p.toggle_all();
        assert_eq!((p.all_state(), p.count()), (Tri::Unchecked, 0));
    }

    #[test]
    fn selection_is_returned_in_display_order() {
        let mut p = Picker::new(sample(), []);
        for n in ["zed", "cy", "amy"] {
            p.toggle_peer(&uid(n));
        }
        assert_eq!(p.selected(), vec![uid("amy"), uid("cy"), uid("zed")]);
    }

    #[test]
    fn locked_members_are_checked_but_cannot_change() {
        let mut p = Picker::new(sample(), [uid("bob")]);
        assert!(p.is_checked(&uid("bob")) && p.is_locked(&uid("bob")));
        p.toggle_peer(&uid("bob"));
        assert!(p.selected().is_empty());
        p.toggle_role(0); // only amy is still free
        assert_eq!(p.role_state(0), Tri::Checked);
        assert_eq!(p.selected(), vec![uid("amy")]);
        assert_eq!(p.all_state(), Tri::Partial);
    }

    #[test]
    fn empty_picker_does_nothing() {
        let mut p = Picker::new(Vec::new(), []);
        p.toggle_all();
        p.toggle_role(3);
        assert_eq!((p.all_state(), p.count()), (Tri::Unchecked, 0));
    }
}
