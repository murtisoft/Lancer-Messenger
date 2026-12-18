//! Serverless group chats, kept in memory only (a group chat lives until the app closes): every member
//! keeps its own copy of the group, kept in sync by `GroupInfo` packets (versioned, newest wins)
//! and `GroupLeave`.
//!
//! Rules: only current members may change a group; a version must be strictly newer than
//! ours to be accepted. A member that goes offline is removed for good (`remove_offline`) and is
//! back only when invited again (`add_members`). A group we left is remembered with the version we
//! left at (tombstone): stale packets cannot pull us back in (the engine answers them with
//! `GroupLeave`), but an invite (a newer version that lists us) can.

use std::collections::{HashMap, HashSet};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::identity::UserId;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupChat {
    pub id: Uuid,
    pub name: String,
    /// Bumped on every change; higher wins.
    pub version: u64,
    /// Sorted, unique, includes ourselves.
    pub members: Vec<UserId>,
}

impl GroupChat {
    pub fn has_member(&self, id: &UserId) -> bool {
        self.members.binary_search(id).is_ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfoOutcome {
    Created(GroupChat),
    Updated(GroupChat),
    /// We are no longer listed; local copy deleted.
    Removed(Uuid),
    /// We left this group earlier; tell the sender (`GroupLeave`).
    Tombstoned,
    Ignored,
}

#[derive(Default)]
pub struct GroupChatBook {
    groups: HashMap<Uuid, GroupChat>,
    /// Group chats we left, with the version they had when we left.
    left: HashMap<Uuid, u64>,
    /// Members we removed because they went offline (to tell them when they come back).
    removed: HashMap<Uuid, HashSet<UserId>>,
}

fn normalize(mut members: Vec<UserId>) -> Vec<UserId> {
    members.sort();
    members.dedup();
    members
}

/// Live-only group rule: who joined and who left, comparing the members that were `present`
/// with the members that are `connected` now. `members` is the group's member list WITHOUT
/// ourselves; both results are in `members` order. Peers that are not members are ignored.
pub fn reconcile(members: &[UserId], present: &[UserId], connected: &[UserId]) -> (Vec<UserId>, Vec<UserId>) {
    let present: HashSet<&UserId> = present.iter().collect();
    let connected: HashSet<&UserId> = connected.iter().collect();
    let mut seen = HashSet::new();
    let (mut joined, mut left) = (Vec::new(), Vec::new());
    for m in members.iter().filter(|m| seen.insert(*m)) {
        match (present.contains(m), connected.contains(m)) {
            (false, true) => joined.push(m.clone()),
            (true, false) => left.push(m.clone()),
            _ => {}
        }
    }
    (joined, left)
}

/// Longest group name kept, in characters (names from other peers are cut to this).
const MAX_NAME_CHARS: usize = 100;

/// `name` trimmed and cut to `MAX_NAME_CHARS`; empty when it is blank.
fn clean_name(name: &str) -> String {
    name.trim().chars().take(MAX_NAME_CHARS).collect::<String>().trim_end().to_string()
}

/// Automatic group chat name from the host's name and a per-session counter (`n` starts at 1):
/// `A's Group Chat 1`, `A's Group Chat 2`, ...
pub fn auto_name(host: &str, n: u32) -> String {
    format!("{host}'s Group Chat {n}")
}

impl GroupChatBook {
    pub fn in_memory() -> Self {
        Self::default()
    }

    pub fn get(&self, id: &Uuid) -> Option<GroupChat> {
        self.groups.get(id).cloned()
    }

    /// All groups, sorted by name.
    pub fn list(&self) -> Vec<GroupChat> {
        let mut v: Vec<GroupChat> = self.groups.values().cloned().collect();
        v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
        v
    }

    pub fn is_member(&self, group: &Uuid, user: &UserId) -> bool {
        self.groups.get(group).is_some_and(|g| g.has_member(user))
    }

    /// Groups that both we and `peer` belong to.
    pub fn shared_with(&self, peer: &UserId) -> Vec<GroupChat> {
        self.groups.values().filter(|g| g.has_member(peer)).cloned().collect()
    }

    pub fn create(&mut self, me: &UserId, name: String, others: Vec<UserId>) -> Result<GroupChat> {
        let mut members = others;
        members.push(me.clone());
        let members = normalize(members);
        if members.len() < 2 {
            bail!("a group chat needs at least one other member");
        }
        let name = clean_name(&name);
        if name.is_empty() {
            bail!("a group chat needs a name");
        }
        let group = GroupChat { id: Uuid::new_v4(), name, version: 1, members };
        self.groups.insert(group.id, group.clone());
        Ok(group)
    }

    /// Invite: add `new` members (also people who went offline earlier or left on purpose).
    pub fn add_members(&mut self, me: &UserId, id: &Uuid, new: Vec<UserId>) -> Result<GroupChat> {
        let g = self.member_group_chat(me, id)?;
        let mut members = g.members.clone();
        members.extend(new.iter().cloned());
        let members = normalize(members);
        let g = self.update(id, |g| {
            if g.members != members {
                g.members = members;
                g.version += 1;
            }
        })?;
        if let Some(gone) = self.removed.get_mut(id) {
            gone.retain(|u| !g.has_member(u));
        }
        Ok(g)
    }

    /// `peer` went offline: remove it from every group chat we share with it (version +1, so the
    /// others can be told). Returns the changed group chats. It stays out until invited again.
    pub fn remove_offline(&mut self, me: &UserId, peer: &UserId) -> Vec<GroupChat> {
        if peer == me {
            return Vec::new();
        }
        let mut ids: Vec<Uuid> = self.groups.values().filter(|g| g.has_member(me) && g.has_member(peer)).map(|g| g.id).collect();
        ids.sort();
        let mut changed = Vec::new();
        for id in ids {
            let gone = peer.clone();
            if let Ok(g) = self.update(&id, move |g| {
                g.members.retain(|m| *m != gone);
                g.version += 1;
            }) {
                self.removed.entry(id).or_default().insert(peer.clone());
                changed.push(g);
            }
        }
        changed
    }

    /// Group chats we removed `peer` from while it was offline: send them to the peer when it
    /// reconnects, so it drops its stale copy.
    pub fn dropped_for(&self, peer: &UserId) -> Vec<GroupChat> {
        let mut v: Vec<GroupChat> = self
            .groups
            .values()
            .filter(|g| !g.has_member(peer) && self.removed.get(&g.id).is_some_and(|s| s.contains(peer)))
            .cloned()
            .collect();
        v.sort_by_key(|g| g.id);
        v
    }

    pub fn rename(&mut self, me: &UserId, id: &Uuid, name: String) -> Result<GroupChat> {
        self.member_group_chat(me, id)?;
        let name = clean_name(&name);
        if name.is_empty() {
            bail!("a group chat needs a name");
        }
        self.update(id, |g| {
            if g.name != name {
                g.name = name;
                g.version += 1;
            }
        })
    }

    /// We leave: delete locally and remember it. Returns the group as it was (to notify members).
    pub fn leave(&mut self, id: &Uuid) -> Result<Option<GroupChat>> {
        let old = self.groups.remove(id);
        if let Some(g) = &old {
            self.left.insert(*id, g.version);
            self.removed.remove(id);
        }
        Ok(old)
    }

    /// Apply a `GroupInfo` received from `from`.
    pub fn apply_info(
        &mut self,
        me: &UserId,
        from: &UserId,
        id: Uuid,
        name: String,
        version: u64,
        members: Vec<UserId>,
    ) -> Result<InfoOutcome> {
        let members = normalize(members);
        let name = Some(clean_name(&name)).filter(|n| !n.is_empty()).unwrap_or_else(|| "Group chat".into());
        if let Some(&left_at) = self.left.get(&id) {
            // We left. Only an invite brings us back: a newer version, from a listed member, that lists us.
            if !members.contains(me) {
                return Ok(InfoOutcome::Ignored);
            }
            if version <= left_at || !members.contains(from) {
                return Ok(InfoOutcome::Tombstoned);
            }
            self.left.remove(&id);
        }
        let outcome = match self.groups.get(&id) {
            None => {
                if !members.contains(me) || !members.contains(from) || version == 0 {
                    return Ok(InfoOutcome::Ignored);
                }
                let g = GroupChat { id, name, version, members };
                self.groups.insert(id, g.clone());
                InfoOutcome::Created(g)
            }
            Some(old) => {
                // same version, other content (two changes at once): the larger (name, members) wins everywhere
                let wins = version > old.version || (version == old.version && (&name, &members) > (&old.name, &old.members));
                if !old.has_member(from) || !wins {
                    return Ok(InfoOutcome::Ignored);
                }
                if !members.contains(me) {
                    self.groups.remove(&id);
                    InfoOutcome::Removed(id)
                } else {
                    let g = GroupChat { id, name, version, members };
                    self.groups.insert(id, g.clone());
                    if let Some(gone) = self.removed.get_mut(&id) {
                        gone.retain(|u| !g.has_member(u));
                    }
                    InfoOutcome::Updated(g)
                }
            }
        };
        Ok(outcome)
    }

    /// `from` left the group. Returns the updated group if it changed.
    pub fn apply_leave(&mut self, from: &UserId, id: &Uuid) -> Result<Option<GroupChat>> {
        match self.groups.get(id) {
            Some(g) if g.has_member(from) => {}
            _ => return Ok(None),
        }
        let from = from.clone();
        let g = self.update(id, move |g| {
            g.members.retain(|m| *m != from);
            g.version += 1;
        })?;
        Ok(Some(g))
    }

    fn member_group_chat(&self, me: &UserId, id: &Uuid) -> Result<&GroupChat> {
        match self.groups.get(id) {
            Some(g) if g.has_member(me) => Ok(g),
            _ => bail!("not a member of that group chat"),
        }
    }

    fn update(&mut self, id: &Uuid, f: impl FnOnce(&mut GroupChat)) -> Result<GroupChat> {
        let g = self.groups.get_mut(id).context("unknown group chat")?;
        f(g);
        Ok(g.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    #[test]
    fn create_normalizes_and_needs_two() {
        let mut b = GroupChatBook::in_memory();
        assert!(b.create(&u("me"), "solo".into(), vec![u("me")]).is_err());
        let g = b.create(&u("me"), "Fam".into(), vec![u("zed"), u("amy"), u("amy")]).unwrap();
        assert_eq!(g.members, vec![u("amy"), u("me"), u("zed")]);
        assert_eq!(g.version, 1);
        assert!(b.is_member(&g.id, &u("zed")));
        assert_eq!(b.shared_with(&u("amy")).len(), 1);
        assert!(b.shared_with(&u("nobody")).is_empty());
    }

    #[test]
    fn info_creates_then_only_newer_member_updates_win() {
        let mut b = GroupChatBook::in_memory();
        let (me, amy, id) = (u("me"), u("amy"), Uuid::new_v4());
        let mem = vec![me.clone(), amy.clone()];

        // sender not listed / we not listed -> ignored
        assert_eq!(b.apply_info(&me, &u("eve"), id, "G".into(), 1, mem.clone()).unwrap(), InfoOutcome::Ignored);
        assert_eq!(b.apply_info(&me, &amy, id, "G".into(), 1, vec![amy.clone()]).unwrap(), InfoOutcome::Ignored);

        assert!(matches!(b.apply_info(&me, &amy, id, "G".into(), 2, mem.clone()).unwrap(), InfoOutcome::Created(_)));
        // same (and smaller-named) / older version ignored
        assert_eq!(b.apply_info(&me, &amy, id, "A".into(), 2, mem.clone()).unwrap(), InfoOutcome::Ignored);
        assert_eq!(b.apply_info(&me, &amy, id, "X".into(), 1, mem.clone()).unwrap(), InfoOutcome::Ignored);
        // non-member cannot update
        assert_eq!(b.apply_info(&me, &u("eve"), id, "X".into(), 9, mem.clone()).unwrap(), InfoOutcome::Ignored);
        // newer from member wins
        let mut more = mem.clone();
        more.push(u("cy"));
        match b.apply_info(&me, &amy, id, "G2".into(), 3, more).unwrap() {
            InfoOutcome::Updated(g) => {
                assert_eq!(g.name, "G2");
                assert_eq!(g.members.len(), 3);
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn removed_when_unlisted() {
        let mut b = GroupChatBook::in_memory();
        let (me, amy) = (u("me"), u("amy"));
        let g = b.create(&me, "G".into(), vec![amy.clone()]).unwrap();
        let out = b.apply_info(&me, &amy, g.id, "G".into(), 5, vec![amy.clone(), u("cy")]).unwrap();
        assert_eq!(out, InfoOutcome::Removed(g.id));
        assert!(b.get(&g.id).is_none());
    }

    #[test]
    fn leave_tombstone_blocks_stale_packets_but_not_an_invite() {
        let mut b = GroupChatBook::in_memory();
        let (me, amy) = (u("me"), u("amy"));
        let g = b.create(&me, "G".into(), vec![amy.clone()]).unwrap();
        let old = b.leave(&g.id).unwrap().unwrap();
        assert_eq!(old.members.len(), 2);
        assert!(b.leave(&g.id).unwrap().is_none());
        // same version as when we left: stale, answered with a leave
        let out = b.apply_info(&me, &amy, g.id, "G".into(), g.version, old.members.clone()).unwrap();
        assert_eq!(out, InfoOutcome::Tombstoned);
        assert!(b.get(&g.id).is_none());
        // a newer version that no longer lists us: ignored
        assert_eq!(b.apply_info(&me, &amy, g.id, "G".into(), 5, vec![amy.clone(), u("cy")]).unwrap(), InfoOutcome::Ignored);
        // an invite: newer, lists us and the sender
        assert!(matches!(b.apply_info(&me, &amy, g.id, "G".into(), 6, old.members).unwrap(), InfoOutcome::Created(_)));
        assert!(b.get(&g.id).is_some());
    }

    #[test]
    fn offline_member_is_removed_until_invited_again() {
        let mut b = GroupChatBook::in_memory();
        let (me, amy, cy) = (u("me"), u("amy"), u("cy"));
        let g = b.create(&me, "G".into(), vec![amy.clone(), cy.clone()]).unwrap();
        assert!(b.remove_offline(&me, &u("nobody")).is_empty());
        let changed = b.remove_offline(&me, &cy);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].members, vec![amy.clone(), me.clone()]);
        assert_eq!(changed[0].version, g.version + 1);
        // nothing more to remove, and cy is remembered for its return
        assert!(b.remove_offline(&me, &cy).is_empty());
        assert_eq!(b.dropped_for(&cy).len(), 1);
        assert!(b.dropped_for(&amy).is_empty());
        // an invite brings cy back and clears the memory
        let back = b.add_members(&me, &g.id, vec![cy.clone()]).unwrap();
        assert!(back.has_member(&cy));
        assert!(b.dropped_for(&cy).is_empty());
    }

    #[test]
    fn an_update_must_be_strictly_newer() {
        let mut b = GroupChatBook::in_memory();
        let (me, amy) = (u("me"), u("amy"));
        let g = b.create(&me, "G".into(), vec![amy.clone()]).unwrap();
        // same version, different members: ignored (two members changing at once keep their own copy)
        let out = b.apply_info(&me, &amy, g.id, "G".into(), g.version, vec![me.clone(), amy.clone(), u("cy")]).unwrap();
        assert_eq!(out, InfoOutcome::Ignored);
        assert_eq!(b.get(&g.id).unwrap().members.len(), 2);
        let newer = b.apply_info(&me, &amy, g.id, "G".into(), g.version + 1, vec![me.clone(), amy.clone(), u("cy")]).unwrap();
        assert!(matches!(newer, InfoOutcome::Updated(_)));
    }

    #[test]
    fn someone_elses_invite_clears_the_offline_memory() {
        let mut b = GroupChatBook::in_memory();
        let (me, amy, cy) = (u("me"), u("amy"), u("cy"));
        let g = b.create(&me, "G".into(), vec![amy.clone(), cy.clone()]).unwrap();
        let after = b.remove_offline(&me, &cy).remove(0);
        assert_eq!(b.dropped_for(&cy).len(), 1);
        // amy invites cy again (newer version that lists cy)
        let out = b.apply_info(&me, &amy, g.id, "G".into(), after.version + 1, vec![me.clone(), amy.clone(), cy.clone()]).unwrap();
        assert!(matches!(out, InfoOutcome::Updated(_)));
        assert!(b.dropped_for(&cy).is_empty());
    }

    #[test]
    fn apply_leave_removes_member_and_bumps_version() {
        let mut b = GroupChatBook::in_memory();
        let (me, amy, cy) = (u("me"), u("amy"), u("cy"));
        let g = b.create(&me, "G".into(), vec![amy.clone(), cy.clone()]).unwrap();
        assert!(b.apply_leave(&u("eve"), &g.id).unwrap().is_none());
        let after = b.apply_leave(&cy, &g.id).unwrap().unwrap();
        assert_eq!(after.members, vec![amy, me]);
        assert_eq!(after.version, g.version + 1);
        assert!(b.apply_leave(&cy, &g.id).unwrap().is_none());
    }

    #[test]
    fn add_members_and_rename_bump_version_only_on_change() {
        let mut b = GroupChatBook::in_memory();
        let (me, amy) = (u("me"), u("amy"));
        let g = b.create(&me, "G".into(), vec![amy.clone()]).unwrap();
        assert_eq!(b.add_members(&me, &g.id, vec![amy.clone()]).unwrap().version, 1);
        assert_eq!(b.add_members(&me, &g.id, vec![u("cy")]).unwrap().version, 2);
        assert_eq!(b.rename(&me, &g.id, "G".into()).unwrap().version, 2);
        assert_eq!(b.rename(&me, &g.id, "New".into()).unwrap().version, 3);
        assert!(b.add_members(&u("eve"), &g.id, vec![]).is_err());
    }

    #[test]
    fn reconcile_reports_joins_and_leaves() {
        let members = [u("amy"), u("bob"), u("cy")];
        let (joined, left) = reconcile(&members, &[u("amy"), u("bob")], &[u("bob"), u("cy")]);
        assert_eq!(joined, vec![u("cy")]);
        assert_eq!(left, vec![u("amy")]);
        // unchanged -> nothing; non-members ignored; duplicates reported once
        assert_eq!(reconcile(&members, &[u("bob")], &[u("bob")]), (vec![], vec![]));
        let (joined, left) = reconcile(&[u("amy"), u("amy")], &[], &[u("amy"), u("zed")]);
        assert_eq!(joined, vec![u("amy")]);
        assert!(left.is_empty());
    }

    #[test]
    fn auto_names_count_up() {
        assert_eq!(auto_name("Amy", 1), "Amy's Group Chat 1");
        assert_eq!(auto_name("Amy", 12), "Amy's Group Chat 12");
    }

    #[test]
    fn same_version_other_content_is_decided_by_the_larger_name_then_members() {
        let mut b = GroupChatBook::in_memory();
        let (me, amy, zed, id) = (u("me"), u("amy"), u("zed"), Uuid::new_v4());
        let mem = vec![amy.clone(), me.clone()];
        b.apply_info(&me, &amy, id, "G".into(), 2, mem.clone()).unwrap();
        assert!(matches!(b.apply_info(&me, &amy, id, "X".into(), 2, mem.clone()).unwrap(), InfoOutcome::Updated(g) if g.name == "X"));
        assert_eq!(b.apply_info(&me, &amy, id, "G".into(), 2, mem.clone()).unwrap(), InfoOutcome::Ignored, "smaller loses");
        assert_eq!(b.apply_info(&me, &amy, id, "X".into(), 2, mem.clone()).unwrap(), InfoOutcome::Ignored, "identical");
        let mut more = mem.clone();
        more.push(zed); // sorts last, so the list is larger
        assert!(matches!(b.apply_info(&me, &amy, id, "X".into(), 2, more).unwrap(), InfoOutcome::Updated(g) if g.members.len() == 3));
    }

    #[test]
    fn names_are_trimmed_cut_and_never_blank() {
        let mut b = GroupChatBook::in_memory();
        let (me, amy) = (u("me"), u("amy"));
        assert!(b.create(&me, "   ".into(), vec![amy.clone()]).is_err());
        let g = b.create(&me, "  Fam  ".into(), vec![amy.clone()]).unwrap();
        assert_eq!(g.name, "Fam");
        assert!(b.rename(&me, &g.id, " ".into()).is_err());
        assert_eq!(b.rename(&me, &g.id, " New ".into()).unwrap().name, "New");
        let id = Uuid::new_v4();
        let mem = vec![amy.clone(), me.clone()];
        match b.apply_info(&me, &amy, id, "x".repeat(300), 1, mem.clone()).unwrap() {
            InfoOutcome::Created(g) => assert_eq!(g.name.chars().count(), 100),
            o => panic!("{o:?}"),
        }
        let id2 = Uuid::new_v4();
        match b.apply_info(&me, &amy, id2, "  ".into(), 1, mem).unwrap() {
            InfoOutcome::Created(g) => assert_eq!(g.name, "Group chat"),
            o => panic!("{o:?}"),
        }
    }
}
