//! Picker/group chat methods of `App`: the new group chat and invite pages and what happens when a group chat
//! was created or we invited people.

use lancer_core::{
    group_chats::GroupChat,
    identity::UserId,
    listing::GROUP_CHATS_KEY,
    model::{ChatId, Profile},
};
use slint::Model;

use crate::{
    chat_of, picker,
    view_data::{initial_for, tint_for},
    App, Pane, PickerRow,
};

/// What the picker page is for.
#[derive(Clone, PartialEq)]
pub(crate) enum PickMode {
    New,
    Invite(uuid::Uuid),
}

/// What clicking a row of the new group chat page does.
#[derive(Clone)]
pub(crate) enum PickAct {
    All,
    Role(usize),
    Peer(UserId),
}

impl App {
    /// Show the new group chat page: everyone who is online now, grouped like the sidebar.
    pub(crate) fn open_group_chat_picker(&mut self) {
        self.open_picker(PickMode::New, Vec::new(), "New group chat".into(), "Create".into(), Pane::NewGroupChat);
    }

    /// Show the invite page for the open group chat: members are listed but locked.
    pub(crate) fn open_invite_picker(&mut self) {
        let Some(ChatId::GroupChat(id)) = self.selected.clone() else { return };
        let Some(g) = self.groups.iter().find(|g| g.id == id).cloned() else { return };
        self.open_picker(PickMode::Invite(id), g.members.clone(), format!("Invite to {}", g.name), "Invite".into(), Pane::Invite);
    }

    pub(crate) fn open_picker(&mut self, mode: PickMode, locked: Vec<UserId>, title: String, action: String, pane: Pane) {
        let profiles: Vec<Profile> = self.online.values().cloned().collect();
        let roles = picker::build_roles(&profiles, |_| true, &self.me.id);
        self.picker = Some(picker::Picker::new(roles, locked));
        self.picker_mode = mode;
        self.picker_rows.set_vec(Vec::new());
        self.refresh_picker();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_picker_title(title.into());
            ui.set_picker_action(action.into());
            ui.set_pane(pane);
        }
    }

    /// Rebuild the rows of the picker page from `self.picker` (keeps the scroll position when only
    /// check states changed).
    pub(crate) fn refresh_picker(&mut self) {
        let Some(p) = self.picker.take() else { return };
        let state = |t: picker::Tri| match t {
            picker::Tri::Unchecked => 0,
            picker::Tri::Partial => 1,
            picker::Tri::Checked => 2,
        };
        let mut rows = vec![PickerRow { kind: 0, name: "Everyone".into(), state: state(p.all_state()), ..Default::default() }];
        let mut acts = vec![PickAct::All];
        for (gi, g) in p.roles().iter().enumerate() {
            rows.push(PickerRow { kind: 1, name: g.title.as_str().into(), state: state(p.role_state(gi)), ..Default::default() });
            acts.push(PickAct::Role(gi));
            for peer in &g.peers {
                let live = self.online.get(&peer.id).and_then(|x| x.avatar.as_deref());
                rows.push(PickerRow {
                    kind: 2,
                    name: peer.name.as_str().into(),
                    initial: initial_for(&peer.name).into(),
                    tint: tint_for(&peer.id.0),
                    avatar: self.avatar_of(&peer.id, live),
                    state: if p.is_checked(&peer.id) { 2 } else { 0 },
                    locked: p.is_locked(&peer.id),
                });
                acts.push(PickAct::Peer(peer.id.clone()));
            }
        }
        if self.picker_rows.row_count() == rows.len() {
            for (i, row) in rows.into_iter().enumerate() {
                self.picker_rows.set_row_data(i, row);
            }
        } else {
            self.picker_rows.set_vec(rows);
        }
        self.picker_acts = acts;
        let count = p.count() as i32;
        self.picker = Some(p);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_picker_count(count);
        }
    }

    /// A row of the picker page was clicked.
    pub(crate) fn picker_toggled(&mut self, i: usize) {
        let Some(act) = self.picker_acts.get(i).cloned() else { return };
        if let Some(p) = self.picker.as_mut() {
            match act {
                PickAct::All => p.toggle_all(),
                PickAct::Role(g) => p.toggle_role(g),
                PickAct::Peer(id) => p.toggle_peer(&id),
            }
        }
        self.refresh_picker();
    }

    /// We invited people: store the new version and go back to the chat.
    pub(crate) fn group_chat_invited(&mut self, g: GroupChat) {
        self.picker = None;
        self.groups.retain(|x| x.id != g.id);
        self.groups.push(g);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_pane(Pane::Chat);
        }
        self.rebuild();
    }

    /// We created a group chat: list it (unfolded) and open it.
    pub(crate) fn group_chat_created(&mut self, g: GroupChat) {
        let id = g.id;
        self.picker = None;
        self.groups.retain(|x| x.id != id);
        self.groups.push(g);
        self.collapsed.remove(GROUP_CHATS_KEY);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_pane(Pane::Chat);
        }
        self.rebuild();
        if let Some(i) = self.entries.iter().position(|e| chat_of(e) == Some(ChatId::GroupChat(id))) {
            self.select(i);
        }
    }
}
