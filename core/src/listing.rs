//! Builds the flat, categorized list for the sidebar (pure logic, no UI types).
//!
//! Layout: one category per user-chosen role name (alphabetical, case-insensitive), then
//! "Others" for people without a role, then "Group chats". Collapsed categories keep their
//! header (with the full count) but hide their members.

use std::{
    collections::{BTreeMap, HashSet},
    cmp::Ordering,
};

use crate::{group_chats::GroupChat, model::Profile};

pub const OTHERS_KEY: &str = "#others";
pub const OTHERS_TITLE: &str = "Others";
pub const GROUP_CHATS_KEY: &str = "#group-chats";
pub const GROUP_CHATS_TITLE: &str = "Group chats";

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Header { key: String, title: String, count: usize, collapsed: bool },
    Peer(Profile),
    GroupChat(GroupChat),
}

fn by_name(a: &Profile, b: &Profile) -> Ordering {
    a.shown_name().to_lowercase().cmp(&b.shown_name().to_lowercase()).then_with(|| a.id.cmp(&b.id))
}

/// `collapsed` holds category keys (`Entry::Header::key`) the user has folded.
pub fn build_entries(peers: &[Profile], groups: &[GroupChat], collapsed: &HashSet<String>) -> Vec<Entry> {
    let mut sorted: Vec<&Profile> = peers.iter().collect();
    sorted.sort_by(|a, b| by_name(a, b));

    // lowercase role name -> (display title: the smallest spelling, members)
    let mut named: BTreeMap<String, (String, Vec<&Profile>)> = BTreeMap::new();
    let mut others: Vec<&Profile> = Vec::new();
    for p in sorted {
        match p.role.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            // a role literally called "Others" is the built-in category
            Some(g) if g.to_lowercase() == OTHERS_TITLE.to_lowercase() => others.push(p),
            Some(g) => {
                let entry = named.entry(format!("r:{}", g.to_lowercase())).or_insert_with(|| (g.to_string(), Vec::new()));
                if g < entry.0.as_str() {
                    entry.0 = g.to_string(); // not dependent on member order
                }
                entry.1.push(p);
            }
            None => others.push(p),
        }
    }

    let mut out = Vec::new();
    let mut section = |key: String, title: String, members: Vec<Entry>| {
        let is_collapsed = collapsed.contains(&key);
        out.push(Entry::Header { key, title, count: members.len(), collapsed: is_collapsed });
        if !is_collapsed {
            out.extend(members);
        }
    };

    for (key, (title, members)) in named {
        section(key, title, members.into_iter().map(|p| Entry::Peer(p.clone())).collect());
    }
    if !others.is_empty() {
        section(OTHERS_KEY.into(), OTHERS_TITLE.into(), others.into_iter().map(|p| Entry::Peer(p.clone())).collect());
    }
    if !groups.is_empty() {
        let mut gs: Vec<&GroupChat> = groups.iter().collect();
        gs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
        section(GROUP_CHATS_KEY.into(), GROUP_CHATS_TITLE.into(), gs.into_iter().map(|g| Entry::GroupChat(g.clone())).collect());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{identity::UserId, model::Status};
    use uuid::Uuid;

    fn p(name: &str, role: Option<&str>) -> Profile {
        Profile {
            id: UserId(format!("{name}@t")),
            name: name.into(),
            avatar: None,
            status: Status::Online,
            role: role.map(String::from),
            display_name: String::new(),
        }
    }

    fn grp(name: &str) -> GroupChat {
        GroupChat { id: Uuid::new_v4(), name: name.into(), version: 1, members: vec![] }
    }

    /// Compact view: "[title:count]" for headers, names for members.
    fn shape(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| match e {
                Entry::Header { title, count, collapsed, .. } => format!("[{title}:{count}{}]", if *collapsed { ":folded" } else { "" }),
                Entry::Peer(p) => p.name.clone(),
                Entry::GroupChat(g) => format!("#{}", g.name),
            })
            .collect()
    }

    #[test]
    fn empty_input_gives_empty_list() {
        assert!(build_entries(&[], &[], &HashSet::new()).is_empty());
    }

    #[test]
    fn roles_people_sorted_with_others_and_group_chats_last() {
        let peers = [
            p("zoe", Some("Work")),
            p("amy", Some("Family")),
            p("dana", None),
            p("bob", Some("Family")),
            p("cy", Some("Work")),
        ];
        let entries = build_entries(&peers, &[grp("Book Club"), grp("alpha")], &HashSet::new());
        assert_eq!(
            shape(&entries),
            ["[Family:2]", "amy", "bob", "[Work:2]", "cy", "zoe", "[Others:1]", "dana", "[Group chats:2]", "#alpha", "#Book Club"]
        );
    }

    #[test]
    fn role_names_merge_case_insensitively_and_blank_means_others() {
        let peers = [p("a", Some("family")), p("b", Some("  Family ")), p("c", Some("   ")), p("d", Some(""))];
        let entries = build_entries(&peers, &[], &HashSet::new());
        assert_eq!(shape(&entries), ["[Family:2]", "a", "b", "[Others:2]", "c", "d"]);
    }

    #[test]
    fn collapsed_categories_keep_count_but_hide_members() {
        let peers = [p("amy", Some("Family")), p("bob", Some("Family")), p("cy", None)];
        let mut folded = HashSet::new();
        folded.insert("r:family".to_string());
        folded.insert(GROUP_CHATS_KEY.to_string());
        let entries = build_entries(&peers, &[grp("Club")], &folded);
        assert_eq!(shape(&entries), ["[Family:2:folded]", "[Others:1]", "cy", "[Group chats:1:folded]"]);
        match &entries[0] {
            Entry::Header { key, collapsed, .. } => assert_eq!((key.as_str(), *collapsed), ("r:family", true)),
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn only_group_chats() {
        let entries = build_entries(&[], &[grp("Club")], &HashSet::new());
        assert_eq!(shape(&entries), ["[Group chats:1]", "#Club"]);
    }

    #[test]
    fn a_role_called_others_is_the_built_in_one_and_titles_ignore_member_order() {
        let peers = [p("a", Some("others")), p("b", None), p("c", Some("family")), p("d", Some("Family"))];
        let entries = build_entries(&peers, &[], &HashSet::new());
        assert_eq!(shape(&entries), ["[Family:2]", "c", "d", "[Others:2]", "a", "b"]);
    }

    #[test]
    fn header_keys_carry_the_kind_prefix_and_group_chats_stay_last() {
        let peers = [p("amy", Some("Family")), p("bob", Some("Book Club")), p("cy", None)];
        let entries = build_entries(&peers, &[grp("Club")], &HashSet::new());
        let keys: Vec<&str> = entries
            .iter()
            .filter_map(|e| match e {
                Entry::Header { key, .. } => Some(key.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(keys, ["r:book club", "r:family", OTHERS_KEY, GROUP_CHATS_KEY]);
    }
}
