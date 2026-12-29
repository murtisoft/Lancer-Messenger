//! Picker/group chat methods of `App`: the new group chat and invite pages and what happens when a group chat
//! was created or we invited people.

use lancer_core::{
    group_chats::GroupChat,
    identity::UserId,
    listing::GROUP_CHATS_KEY,
    mesh::Dropped,
    model::{ChatId, Profile},
};
use slint::Model;

use crate::{
    chat_model::{format_time, left_out_note, Line},
    chat_of,
    i18n::{tr, tr_args},
    picker,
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
        self.open_picker(PickMode::New, Vec::new(), tr("New group chat"), tr("Create"), Pane::NewGroupChat);
    }

    /// Show the invite page for the open group chat: members are listed but locked.
    pub(crate) fn open_invite_picker(&mut self) {
        let Some(ChatId::GroupChat(id)) = self.selected.clone() else { return };
        let Some(g) = self.groups.iter().find(|g| g.id == id).cloned() else { return };
        self.open_picker(PickMode::Invite(id), g.members.clone(), tr_args("Invite to {}", &[&g.name]), tr("Invite"), Pane::Invite);
    }

    pub(crate) fn open_picker(&mut self, mode: PickMode, locked: Vec<UserId>, title: String, action: String, pane: Pane) {
        self.picker = Some(picker::Picker::new(self.online_roles(), locked));
        self.picker_opened = self.picker_opened.wrapping_add(1);
        self.picker_mode = mode;
        self.picker_rows.set_vec(Vec::new());
        self.refresh_picker();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_picker_title(title.into());
            ui.set_picker_action(action.into());
            ui.set_pane(pane);
        }
    }

    fn online_roles(&self) -> Vec<picker::PickRole> {
        let profiles: Vec<Profile> = self.online.values().cloned().collect();
        picker::build_roles(&profiles, |_| true, &self.me.id)
    }

    /// Peers came, went or changed: the open picker follows (checks of those still there are kept).
    pub(crate) fn sync_picker(&mut self) {
        if self.picker.is_none() {
            return;
        }
        let roles = self.online_roles();
        if self.picker.as_mut().is_some_and(|p| p.set_roles(roles)) {
            self.refresh_picker();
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
        let mut rows = vec![PickerRow { kind: 0, name: tr("Everyone").into(), state: state(p.all_state()), ..Default::default() }];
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

    /// Create/Invite was pressed: take the picker (a second click finds none) and show the waiting label.
    /// `None` when nothing is picked.
    pub(crate) fn begin_check(&mut self) -> Option<(PickMode, Vec<UserId>, picker::Picker, u32)> {
        let members = self.picker.as_ref().map(|p| p.selected()).filter(|m| !m.is_empty())?;
        let p = self.picker.take()?;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_picker_action(tr("Checking connections...").into());
        }
        Some((self.picker_mode.clone(), members, p, self.picker_opened))
    }

    /// The check failed: give the picker back with its normal button label, unless a newer one was opened.
    pub(crate) fn check_failed(&mut self, p: picker::Picker, mode: &PickMode, ticket: u32) {
        if ticket != self.picker_opened {
            return;
        }
        self.picker = Some(p);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_picker_action(tr(if *mode == PickMode::New { "Create" } else { "Invite" }).into());
        }
        self.sync_picker();
    }

    /// Whether the page that started check `ticket` is still the one on screen.
    fn awaits_check(&self, ticket: u32) -> bool {
        ticket == self.picker_opened && self.ui.upgrade().is_some_and(|ui| matches!(ui.get_pane(), Pane::NewGroupChat | Pane::Invite))
    }

    /// The check finished: list the group chat (if one was made) and note every member left out in it. The user
    /// is only taken to it while still waiting on the page. Nobody reachable: the page says so.
    pub(crate) fn group_chat_checked(&mut self, mode: &PickMode, ticket: u32, p: picker::Picker, group: Option<GroupChat>, dropped: Vec<Dropped>) {
        let waiting = self.awaits_check(ticket);
        let Some(g) = group else {
            tracing::warn!("group chat not created: nobody could be reached");
            self.check_failed(p, mode, ticket);
            if waiting {
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_picker_title(tr("Nobody could be reached").into());
                }
            }
            return;
        };
        let id = g.id;
        self.groups.retain(|x| x.id != id);
        self.groups.push(g);
        if *mode == PickMode::New {
            self.collapsed.remove(GROUP_CHATS_KEY); // list it unfolded
        }
        if waiting {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_pane(Pane::Chat);
            }
        }
        self.rebuild();
        if waiting && *mode == PickMode::New {
            if let Some(i) = self.entries.iter().position(|e| chat_of(e) == Some(ChatId::GroupChat(id))) {
                self.select(i);
            }
        }
        for d in dropped {
            let name = self.display_name(&d.who);
            let cannot: Vec<String> = d.cannot_reach.iter().map(|u| self.display_name(u)).collect();
            let line = Line::system_note(left_out_note(&name, &cannot), format_time(chrono::Local::now()));
            self.add_line(ChatId::GroupChat(id), line);
        }
    }
}
