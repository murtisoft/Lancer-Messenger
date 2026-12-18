use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
};

use lancer_core::{
    delivery::{Delivery, Tick, Ticks},
    engine::{Engine, EngineConfig},
    group_chats::GroupChat,
    history::History,
    identity::{Identity, UserId},
    layout::{day_label, layout_rows, Row},
    listing::{build_entries, Entry},
    model::{ChatId, Profile},
    outbox::Outbox,
    trust::TrustStore,
};
use slint::{ComponentHandle, ModelRc, VecModel};

mod avatar;
mod assets;
mod calls;
mod call_cues;
mod cam_settings;
mod chat_model;
mod chat_text;
mod emoji;
#[cfg(not(target_os = "android"))]
mod clipboard;
#[cfg(not(target_os = "android"))]
mod drop;
mod app_events;
mod app_files;
mod app_notes;
mod app_nudge;
mod app_picker;
mod app_typing;
mod sending;
mod settings;
#[cfg(not(target_os = "android"))]
mod shake;
mod hotkeys;
mod file_open;
mod keybinds;
mod links;
mod mic_settings;
mod ptt;
mod mic_ui;
mod picker;
mod platform;
mod single_instance;
mod still_avatar;
mod sound;
mod sources;
mod toast;
mod toggle;
mod transfers;
#[cfg(not(target_os = "android"))]
mod tray;
mod video_view;
mod view_data;
mod wiring;

use chat_model::{format_time, merge_history, split_rules, ChatLog, Line, Part};
use transfers::{file_ticks, format_size, GroupSend, State, Transfers};
use app_picker::{PickAct, PickMode};
use sending::use_picked;
use view_data::{avatar_image, fallback_name, group_chat_detail, initial_for, status_text, tint_for, ui_status, window_title};

slint::include_modules!();

/// Newest messages loaded from history when a chat is first opened.
const HISTORY_LIMIT: usize = 200;

/// Everything the UI thread needs; lives in an `Rc<RefCell<..>>` shared by the callbacks.
struct App {
    ui: slint::Weak<MainWindow>,
    engine: Engine,
    /// None when there is no audio device.
    sound: Option<sound::Player>,
    /// Keeps bursts of file / message sounds apart (see `sound::Throttle`).
    sound_throttle: std::cell::RefCell<sound::Throttle>,
    /// Microphone and speaker for calls, opened by the first call (see `calls.rs`).
    audio: Option<(lancer_core::audio::switch::MicSwitch, lancer_core::audio::switch::SpeakerSwitch)>,
    /// Video source chosen in the settings; calls start it.
    cam_choice: lancer_core::video::devices::Choice,
    /// Microphone, camera and voice activity level chosen in the settings (saved in settings.json).
    devices: settings::DevicePrefs,
    /// The group call we are joining was started with the video button: its camera opens with it.
    video_on_join: bool,
    /// Ticks the `mm:ss` of the in-call bar once a second while a call is active.
    call_timer: slint::Timer,
    /// Camera / screen capture and picture views of the current call (see `calls.rs`).
    video: calls::VideoUi,
    /// Master sound switch and volume (0..=1), persisted in settings.json.
    sound_on: bool,
    volume: f32,
    /// Android: run the keep-alive service (setting "Keep running in background").
    keep_running: bool,
    /// Desktop: where the window was last seen, saved in settings.json.
    window: Option<settings::WindowGeometry>,
    keys: keybinds::Keybinds,
    ptt: ptt::Ptt,
    me: Profile,
    /// Where identity and settings live.
    dir: PathBuf,
    /// Every peer seen this run (names/avatars for message senders).
    known: HashMap<UserId, Profile>,
    /// Peers currently visible online.
    online: HashMap<UserId, Profile>,
    groups: Vec<GroupChat>,
    collapsed: HashSet<String>,
    /// The sidebar list as last built; row index in the UI = index here.
    entries: Vec<Entry>,
    list: Rc<VecModel<ListEntry>>,
    log: ChatLog,
    chats: HashMap<ChatId, Vec<Line>>,
    transfers: Transfers,
    /// Files sent to a whole group chat: one card each, keyed by the id of the card's line.
    group_sends: HashMap<uuid::Uuid, GroupSend>,
    /// Transfer id -> the group send it belongs to.
    transfer_batch: HashMap<uuid::Uuid, uuid::Uuid>,
    /// Group chat file card (batch id) -> the engine's share id, for "Cancel" = stop sharing.
    group_shares: HashMap<uuid::Uuid, uuid::Uuid>,
    /// Incoming file offers shared with a group chat: file id -> the chat that shows its card.
    file_chats: HashMap<uuid::Uuid, ChatId>,
    /// Delivery state of our sent messages by id (ticks).
    /// Both delivery ticks of each message we sent (12.5), by message id.
    status: HashMap<uuid::Uuid, Ticks>,
    /// Chats whose saved history has been read this run.
    loaded: HashSet<ChatId>,
    unread: HashMap<ChatId, i32>,
    /// Chats whose nudge button is locked until this time (5 s after a nudge sent or received).
    nudge_until: HashMap<ChatId, std::time::Instant>,
    /// Who is typing in each chat right now (`Event::Typing`); shown for the open chat.
    typing: HashMap<ChatId, Vec<lancer_core::identity::UserId>>,
    /// The chat the current call (ringing or active) belongs to; its call frame shows only there.
    call_chat: Option<ChatId>,
    /// People in the group calls we are not in, per group chat (`Event::GroupCallOngoing`).
    ongoing_calls: std::collections::HashMap<uuid::Uuid, usize>,
    /// When we first saw (or joined) each of those calls: the ribbon's timer.
    ongoing_since: std::collections::HashMap<uuid::Uuid, std::time::Instant>,
    /// Drives the window shake (desktop only); stopped by its own callback.
    shake_timer: Rc<slint::Timer>,
    selected: Option<ChatId>,
    /// Header row of the open chat; kept even when the peer drops out of the list.
    open_row: Option<ChatRow>,
    /// New-group dialog: rows shown, who they are (same order), and who is ticked.
    picker_rows: Rc<VecModel<PickerRow>>,
    /// Open new-group chat page state, and what each row of `picker_rows` does when clicked.
    picker: Option<picker::Picker>,
    picker_acts: Vec<PickAct>,
    picker_mode: PickMode,
}

/// Tick code for the UI (`ChatMessage.delivery`).
/// The picture of a file preview (WebP bytes from the engine) for the UI; `None` when it does not decode.
fn preview_image(webp: &[u8]) -> Option<slint::Image> {
    let picture = image::load_from_memory_with_format(webp, image::ImageFormat::WebP).ok()?;
    Some(emoji::to_slint(&picture.to_rgba8()))
}

/// `ChatMessage.delivery` code of one tick: 0 not drawn, 1 grey tick, 2 red cross, 3 yellow question mark,
/// 4 hourglass (waiting for the peer; only `set_ticks` gives it).
fn tick_code(t: Tick) -> i32 {
    match t {
        Tick::Pending => 0,
        Tick::Ok => 1,
        Tick::Cross => 2,
        Tick::Question => 3,
    }
}

fn set_ticks(msg: &mut ChatMessage, t: Ticks) {
    // A first tick that is a question mark means nothing left this computer yet (queued for an offline
    // peer, `Delivery::Unknown` before `Sent`): that is waiting, not doubt.
    msg.delivery = if t.sent == Tick::Question { 4 } else { tick_code(t.sent) };
    msg.delivery2 = tick_code(t.received);
}

/// How many view rows a layout row takes (a message with rule lines takes several).
fn row_span(lines: &[Line], row: &Row) -> usize {
    match row {
        Row::Message { index, .. } => split_rules(&lines[*index].text).len(),
        _ => 1,
    }
}

fn chat_of(e: &Entry) -> Option<ChatId> {
    match e {
        Entry::Header { .. } => None,
        Entry::Peer(p) => Some(ChatId::Direct(p.id.clone())),
        Entry::GroupChat(g) => Some(ChatId::GroupChat(g.id)),
    }
}

/// Index of the first chat row (not a header): the chat shown when nothing is open.
fn first_chat_row(entries: &[Entry]) -> Option<usize> {
    entries.iter().position(|e| chat_of(e).is_some())
}

impl App {
    /// Live avatar bytes if the peer has any, else the copy in `Avatars/` (empty image if neither).
    fn avatar_of(&self, id: &UserId, live: Option<&[u8]>) -> slint::Image {
        match live {
            Some(b) => avatar_image(Some(b)),
            None => {
                let dir = lancer_core::dirs::DataDirs::new(&self.dir).avatars();
                avatar_image(lancer_core::avatar_cache::load_cached_avatar(&dir, id).as_deref())
            }
        }
    }

    fn to_row(&self, e: &Entry) -> ListEntry {
        match e {
            Entry::Header { key, title, count, collapsed } => ListEntry {
                is_header: true,
                key: key.as_str().into(),
                header: title.as_str().into(),
                collapsed: *collapsed,
                count: *count as i32,
                row: Default::default(),
            },
            Entry::Peer(p) => ListEntry {
                row: ChatRow {
                    name: p.shown_name().into(),
                    initial: initial_for(p.shown_name()).into(),
                    tint: tint_for(&p.id.0),
                    avatar: self.avatar_of(&p.id, p.avatar.as_deref()),
                    detail: status_text(p.status).into(),
                    status: ui_status(p.status),
                    is_group_chat: false,
                    unread: self.unread.get(&ChatId::Direct(p.id.clone())).copied().unwrap_or(0),
                },
                ..Default::default()
            },
            Entry::GroupChat(g) => ListEntry {
                row: ChatRow {
                    name: g.name.as_str().into(),
                    initial: initial_for(&g.name).into(),
                    tint: tint_for(&g.id.to_string()),
                    avatar: Default::default(),
                    detail: group_chat_detail(g, &self.me.id, |id| fallback_name(self.known.get(id), &id.0)).into(),
                    status: UserStatus::Online,
                    is_group_chat: true,
                    unread: self.unread.get(&ChatId::GroupChat(g.id)).copied().unwrap_or(0),
                },
                ..Default::default()
            },
        }
    }

    /// Rebuild the sidebar list from the current peers/groups/collapsed set.
    fn rebuild(&mut self) {
        let peers: Vec<Profile> = self.online.values().cloned().collect();
        self.entries = build_entries(&peers, &self.groups, &self.collapsed);
        // Nothing open: show the first chat in the list instead of an empty chat column.
        if self.selected.is_none() {
            if let Some(i) = first_chat_row(&self.entries) {
                self.select(i); // rebuilds the list itself
                return;
            }
        }
        let rows: Vec<ListEntry> = self.entries.iter().map(|e| self.to_row(e)).collect();
        self.list.set_vec(rows);
        // Keep the open chat highlighted; -1 when it is not in the list (peer went offline, folded).
        let idx = self
            .selected
            .as_ref()
            .and_then(|s| self.entries.iter().position(|e| chat_of(e).as_ref() == Some(s)))
            .map_or(-1, |i| i as i32);
        // Header of the open chat: fresh data when it is in the list, "Offline" when its peer left,
        // unchanged when it is merely folded away.
        let found = self.selected.as_ref().and_then(|s| self.entries.iter().find(|e| chat_of(e).as_ref() == Some(s)));
        if let Some(e) = found {
            self.open_row = Some(self.to_row(e).row);
        } else if let (Some(ChatId::Direct(id)), Some(row)) = (&self.selected, &mut self.open_row) {
            if !self.online.contains_key(id) {
                row.detail = "Offline".into();
                row.status = UserStatus::Stealth;
            }
        }
        if self.selected.is_none() {
            self.open_row = None;
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_chat_open(self.selected.is_some());
            ui.set_open_chat(self.open_row.clone().unwrap_or_default());
            ui.set_selected(idx);
            ui.set_window_title(window_title(self.unread.values().sum()).into());
        }
    }

    fn bubble(&self, l: &Line) -> ChatMessage {
        if l.system {
            return ChatMessage { text: l.text.as_str().into(), time: l.time.as_str().into(), is_system: true, ..Default::default() };
        }
        let profile = if l.from == self.me.id { Some(&self.me) } else { self.known.get(&l.from) };
        let name = match (profile, &l.name) {
            (None, Some(saved)) => saved.clone(),
            _ => fallback_name(profile, &l.from.0),
        };
        let mut msg = ChatMessage {
            initial: initial_for(&name).into(),
            tint: tint_for(&l.from.0),
            avatar: self.avatar_of(&l.from, profile.and_then(|p| p.avatar.as_deref())),
            sender: name.into(),
            text: l.text.as_str().into(),
            time: l.time.as_str().into(),
            outgoing: l.outgoing,
            ..Default::default()
        };
        if l.file.is_none() {
            let (texts, targets): (Vec<slint::SharedString>, Vec<slint::SharedString>) = links::parse(&l.text)
                .into_iter()
                .filter_map(|p| match p {
                    links::Piece::Link { text, target, .. } => Some((text.into(), target.into())),
                    links::Piece::Text(_) => None,
                })
                .unzip();
            msg.link_texts = slint::ModelRc::new(slint::VecModel::from(texts));
            msg.link_targets = slint::ModelRc::new(slint::VecModel::from(targets));
        }
        if let Some(g) = l.file.and_then(|id| self.group_sends.get(&id)) {
            let s = g.summary(&self.transfers);
            msg.is_file = true;
            msg.file_name = g.name.as_str().into();
            msg.file_size = format_size(g.size).into();
            msg.file_percent = if s.finished { -1 } else { s.percent as i32 };
            msg.file_status = s.text.as_str().into();
            msg.file_failed = s.finished && s.peers.iter().any(|p| matches!(p.state, State::Failed | State::Rejected));
            let lines: Vec<String> = s.peers.iter().map(|p| format!("{}: {}", self.display_name(&p.peer), p.text)).collect();
            msg.file_details = lines.join("\n").into();
            // Cancel on a group chat card stops the whole share (every waiting or running transfer)
            msg.file_cancel = !s.finished && l.file.is_some_and(|b| self.group_shares.contains_key(&b));
            msg.file_id = l.file.map(|b| b.to_string()).unwrap_or_default().into();
            msg.file_done = l.outgoing && s.finished; // Open / Show in folder: our own source file
            if l.outgoing {
                set_ticks(&mut msg, file_ticks(s.peers.iter().map(|p| p.state)));
            }
            if let Some(picture) = g.preview(&self.transfers).as_deref().and_then(preview_image) {
                msg.file_preview = picture;
            }
        } else if let Some(t) = l.file.and_then(|id| self.transfers.find(id)) {
            msg.is_file = true;
            msg.file_name = t.name.as_str().into();
            msg.file_size = format_size(t.size).into();
            msg.file_percent = if t.state == State::Active { t.percent() as i32 } else { -1 };
            msg.file_status = t.status_text().into();
            msg.file_failed = matches!(t.state, State::Failed | State::Rejected);
            msg.file_offer = t.incoming && t.state == State::Offered;
            msg.file_cancel = t.state == State::Active || (!t.incoming && t.state == State::Offered);
            msg.file_id = t.id.to_string().into();
            msg.file_done = t.state == State::Done && t.path.is_some();
            if !t.incoming {
                set_ticks(&mut msg, file_ticks([t.state]));
            }
            if let Some(picture) = t.preview.as_deref().and_then(preview_image) {
                msg.file_preview = picture;
            }
        }
        if l.outgoing && l.file.is_none() {
            set_ticks(&mut msg, self.status.get(&l.id).copied().unwrap_or_default());
        }
        msg
    }

    /// The chat view rows for `lines[skip..]`, given the lines before them: day rules and
    /// stacked messages come from `layout_rows`, rule lines (`--`) split a message into rows.
    fn rows_for(&self, lines: &[Line], skip: usize) -> Vec<ChatMessage> {
        let slots: Vec<_> = lines.iter().map(Line::slot).collect();
        let done = layout_rows(&slots[..skip]).len();
        layout_rows(&slots).into_iter().skip(done).flat_map(|r| self.row_messages(lines, r)).collect()
    }

    /// The view rows of one layout row (a message with rule lines becomes several).
    fn row_messages(&self, lines: &[Line], row: Row) -> Vec<ChatMessage> {
        match row {
            Row::DayRule(day) => vec![ChatMessage { text: day_label(day).into(), is_day: true, ..Default::default() }],
            Row::System { index } => vec![self.bubble(&lines[index])],
            Row::Message { index, header } => {
                let line = &lines[index];
                let base = self.bubble(line);
                split_rules(&line.text)
                    .into_iter()
                    .enumerate()
                    .map(|(k, part)| {
                        let mut m = base.clone();
                        m.stacked = !header || k > 0;
                        if k > 0 {
                            m.delivery = 0; // ticks only on a message's first row
                            m.delivery2 = 0;
                        }
                        match part {
                            Part::Text(s) => m.text = s.into(),
                            Part::Rule => {
                                m.is_rule = true;
                                m.text = "".into();
                            }
                        }
                        m
                    })
                    .collect()
            }
        }
    }

    /// Delivery state of a sent message changed: remember it and redraw the row if visible.
    fn set_status(&mut self, chat: ChatId, id: uuid::Uuid, state: Delivery) {
        // `Ticks::apply` keeps a received message received, also when the ack overtook the engine's own
        // `Sent` / `Unknown` report (fast network), and lets late acks turn crosses and question marks grey.
        let ticks = self.status.get(&id).copied().unwrap_or_default().apply(state);
        self.status.insert(id, ticks);
        self.refresh_line(&chat, |l| l.id == id && l.file.is_none());
    }

    /// Redraw the first view row of the first line matching `pred`, if that chat is open.
    fn refresh_line(&self, chat: &ChatId, pred: impl Fn(&Line) -> bool) {
        if self.selected.as_ref() != Some(chat) {
            return;
        }
        let Some(lines) = self.chats.get(chat) else { return };
        if let Some(i) = lines.iter().position(|l| pred(l)) {
            let slots: Vec<_> = lines.iter().map(Line::slot).collect();
            let rows = layout_rows(&slots);
            if let Some(pos) = rows.iter().position(|r| matches!(r, Row::Message { index, .. } if *index == i)) {
                // earlier messages may span several view rows
                let first: usize = rows[..pos].iter().map(|r| row_span(lines, r)).sum();
                if let Some(card) = self.row_messages(lines, rows[pos].clone()).into_iter().next() {
                    self.log.set(first, card);
                }
            }
        }
    }

    fn select(&mut self, i: usize) {
        let Some(chat) = self.entries.get(i).and_then(chat_of) else { return };
        if self.window_visible() {
            self.unread.remove(&chat); // an automatic selection while hidden must not mark messages read
        }
        if self.loaded.insert(chat.clone()) {
            self.read_history(&chat);
        }
        let msgs: Vec<ChatMessage> = self.chats.get(&chat).map(|ls| self.rows_for(ls, 0)).unwrap_or_default();
        self.log.replace(msgs);
        self.selected = Some(chat);
        self.rebuild();
        self.refresh_nudge_button();
        self.refresh_call_here();
        self.refresh_typing();
    }

    /// A tapped notification (Android): show the page of the chat it was about. A chat that is not listed
    /// (peer gone, group chat left) is ignored.
    fn open_target(&mut self, key: &str) {
        let Some(chat) = toast::parse_target(key) else { return };
        let Some(i) = self.entries.iter().position(|e| chat_of(e) == Some(chat.clone())) else { return };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_pane(Pane::Chat);
            ui.set_show_chat(true);
        }
        self.select(i);
    }

    /// Open the chat of the current call (accepting a call from another chat switches to it).
    pub(crate) fn open_call_chat(&mut self) {
        let Some(chat) = self.call_chat.clone() else { return };
        let Some(i) = self.entries.iter().position(|e| chat_of(e) == Some(chat.clone())) else { return };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_pane(Pane::Chat);
            ui.set_show_chat(true);
        }
        self.select(i);
    }

    /// First time a chat is opened: read its saved messages and merge in this session's.
    fn read_history(&mut self, chat: &ChatId) {
        match self.engine.load_history(chat, Some(HISTORY_LIMIT)) {
            Ok(stored) => {
                let mut saved = Vec::new();
                for m in stored {
                    let mut file = None;
                    let mut text = m.text;
                    if let (Some(f), ChatId::Direct(peer)) = (m.file, chat) {
                        self.transfers.add_restored(peer.clone(), m.id, f.name, f.size, !m.outgoing, f.picture);
                        file = Some(m.id);
                        text = String::new();
                    }
                    saved.push(Line { id: m.id, from: m.from, name: Some(m.sender), text, time: format_time(m.time), day: m.time.date_naive(), outgoing: m.outgoing, file, system: false });
                }
                let session = self.chats.remove(chat).unwrap_or_default();
                self.chats.insert(chat.clone(), merge_history(saved, session));
            }
            Err(e) => tracing::warn!("could not read history: {e:#}"),
        }
    }

    fn window_visible(&self) -> bool {
        self.ui.upgrade().is_some_and(|ui| ui.window().is_visible())
    }

    /// The file of transfer `id` (its text form): received = the saved copy, sent = the source file.
    fn transfer_path(&self, id: &str) -> Option<PathBuf> {
        let id = uuid::Uuid::parse_str(id).ok()?;
        if let Some(g) = self.group_sends.get(&id) {
            return Some(g.path.clone()); // a group card: the file we sent
        }
        self.transfers.find(id)?.path.clone()
    }

    /// The open chat can be seen: the window is not hidden to the tray and the chat page is showing.
    fn chat_on_screen(&self) -> bool {
        self.ui.upgrade().is_some_and(|ui| ui.window().is_visible() && ui.get_pane() == Pane::Chat)
    }

    fn add_line(&mut self, chat: ChatId, line: Line) {
        if line.system {
            self.engine.save_event(&chat, &line.text); // events are in the history page too
        }
        self.push_line(chat, line);
    }

    /// A note for the person in `chat` that is not saved to the history (a send that failed).
    pub(crate) fn note_local(&mut self, chat: ChatId, text: String) {
        self.push_line(chat, Line::system_note(text, format_time(chrono::Local::now())));
    }

    fn push_line(&mut self, chat: ChatId, line: Line) {
        let is_open = self.selected.as_ref() == Some(&chat);
        let incoming = !line.outgoing && !line.system;
        self.chats.entry(chat.clone()).or_default().push(line);
        if is_open {
            let lines = &self.chats[&chat];
            for m in self.rows_for(lines, lines.len() - 1) {
                self.log.push(m);
            }
        }
        if incoming {
            self.mark_unread(&chat);
        }
    }

    /// Count one more unread item in `chat` unless it is open AND on screen (not hidden to the tray, not
    /// covered by the settings page); the sidebar badge, the window title and the tray follow `unread`.
    fn mark_unread(&mut self, chat: &ChatId) {
        if chat_model::read_on_arrival(self.selected.as_ref(), chat, self.chat_on_screen()) {
            return;
        }
        *self.unread.entry(chat.clone()).or_insert(0) += 1;
        self.rebuild();
    }

    /// Periodic: once the open chat can be seen again (window back, settings closed), it counts as read.
    fn tick(&mut self) {
        self.close_left_chat();
        self.refresh_nudge_button();
        self.refresh_ongoing();
        if !self.chat_on_screen() {
            return;
        }
        if let Some(open) = self.selected.clone() {
            if self.unread.remove(&open).is_some() {
                self.rebuild();
            }
        }
    }

    /// The open chat (direct or group chat) shows lines of `who`: draw them again with the current name and avatar.
    fn redraw_open_for(&self, who: &UserId) {
        let Some(chat) = &self.selected else { return };
        let Some(lines) = self.chats.get(chat).filter(|ls| ls.iter().any(|l| l.from == *who)) else { return };
        self.log.replace(self.rows_for(lines, 0));
    }

    /// Change our own profile: refresh the UI, persist, and return it for announcing to peers.
    fn update_profile(&mut self, f: impl FnOnce(&mut Profile)) -> Profile {
        let before = (self.me.shown_name().to_string(), self.me.avatar.clone());
        f(&mut self.me);
        let me = self.me.clone();
        if before != (me.shown_name().to_string(), me.avatar.clone()) {
            self.redraw_open_for(&me.id);
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_my_avatar(avatar_image(me.avatar.as_deref()));
            ui.set_my_status(ui_status(me.status));
            ui.set_my_name(me.shown_name().into());
            ui.set_my_initial(initial_for(me.shown_name()).into());
        }
        self.persist();
        me
    }

    /// Write status/role/avatar and the sound options to disk.
    fn persist(&self) {
        let saved = settings::Settings {
            status: self.me.status,
            role: self.me.role.clone(),
            display_name: self.me.display_name.clone(),
            sound: self.sound_on,
            volume: self.volume,
            keys: self.keys.clone(),
            mic_mode: self.ptt.mode().index(),
            devices: self.devices.clone(),
            keep_running: self.keep_running,
            window: self.window,
        };
        if let Err(e) = settings::save(&self.dir, &self.me.id, self.me.shown_name(), &saved, self.me.avatar.as_deref()) {
            tracing::warn!("could not save settings: {e:#}");
        }
    }
}

/// Name shown to others: the OS account on desktop, `android-xxxx` on Android (no account name there).
fn profile_name(id: &UserId) -> String {
    #[cfg(target_os = "android")]
    {
        lancer_core::identity::android_name(id)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = id;
        whoami::username()
    }
}

fn config_dir() -> anyhow::Result<PathBuf> {
    match std::env::var_os("LANCER_DIR") {
        Some(d) => Ok(d.into()),
        None => Identity::default_dir(),
    }
}

/// Android entry point: the activity glue calls it instead of `main`.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    // the app's private files directory holds identity, history and downloads
    if let Some(dir) = app.internal_data_path() {
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("LANCER_DIR", dir);
        }
    }
    slint::android::init(app).expect("cannot start the Android backend");
    if let Err(e) = run() {
        tracing::error!("lancer stopped: {e}");
    }
}

/// The whole program (`main` on desktop, `android_main` on Android calls it too).
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    platform::raise_timer_resolution(); // Windows: 20 ms audio ticks need finer timers than the 15.6 ms default

    // The network runs on tokio worker threads; the UI futures below are polled by Slint's loop,
    // so enter the runtime for this thread (tokio::spawn / timers inside engine calls need it).
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let _guard = rt.enter();

    // LANCER_DIR / LANCER_ID let two instances run on one machine for testing.
    let dir = config_dir()?;
    // One instance per data directory (two would fight over ports and make the list flicker).
    let _instance_lock = match single_instance::acquire(&dir)? {
        Some(lock) => lock,
        None => {
            // No message box: ask the running instance to show its window, then leave quietly.
            let shown = single_instance::ask_to_show(&dir);
            tracing::info!("Lancer is already running (window shown: {shown})");
            return Ok(());
        }
    };
    let dirs = lancer_core::dirs::DataDirs::new(&dir);
    if let Err(e) = dirs.ensure() {
        tracing::warn!("cannot create data folders: {e}");
    }
    #[cfg(not(target_os = "android"))]
    clipboard::prune_cache(&dirs.cache(), std::time::Duration::from_secs(7 * 24 * 3600));
    lancer_core::debuglog::init(dirs.debug_logs());
    lancer_core::debuglog::install_panic_hook();
    lancer_core::debuglog::info(format!("start: Lancer {}, {} {}, data folder {}", view_data::VERSION, std::env::consts::OS, std::env::consts::ARCH, dir.display()));
    let identity = Identity::load_or_create_with(&dir, || {
        std::env::var("LANCER_ID").map(UserId).unwrap_or_else(|_| UserId::detect())
    })?;
    let (saved, avatar) = settings::load(&dir, &identity.id);
    let profile = Profile { id: identity.id.clone(), name: profile_name(&identity.id), avatar, status: saved.status, role: saved.role.clone(), display_name: saved.display_name.clone() };
    let mut cfg = EngineConfig::new(identity, profile, TrustStore::load(&dir)?);
    cfg.outbox = Outbox::load(&dir)?;
    cfg.history = Some(History::new(dirs.chat_logs()));
    cfg.avatar_dir = Some(dirs.avatars());
    cfg.download_dir = platform::downloads_dir().unwrap_or_else(|| dir.join("downloads"));
    let (engine, mut events) = rt.block_on(Engine::start(cfg))?;
    // Once per calendar day (own thread, never the UI's): old chat logs go into the yearly archive, and old
    // debug logs and cache files are deleted. The thread wakes at least hourly and compares the date, because
    // a long sleep does not count the time a computer spent hibernating: the app can stay open for months.
    let logs = dirs.chat_logs();
    #[cfg(not(target_os = "android"))]
    let cache = dirs.cache();
    std::thread::spawn(move || {
        let mut last_day = None;
        loop {
            let now = chrono::Local::now();
            if last_day != Some(now.date_naive()) {
                last_day = Some(now.date_naive());
                let moved = lancer_core::archive::roll_over(&logs, now.date_naive());
                if moved > 0 {
                    tracing::info!("archived {moved} old chat log files");
                }
                lancer_core::debuglog::prune_now();
                #[cfg(not(target_os = "android"))]
                clipboard::prune_cache(&cache, std::time::Duration::from_secs(7 * 24 * 3600));
            }
            std::thread::sleep(lancer_core::archive::until_next_day(now.naive_local()).min(std::time::Duration::from_secs(3600)));
        }
    });

    let ui = MainWindow::new()?;
    platform::request_permission(platform::Permission::Notifications); // Android 13+ asks once; no-op elsewhere
    platform::acquire_multicast_lock(); // Android: otherwise discovery broadcasts are dropped
    platform::set_keep_alive(saved.keep_running, false); // Android: keep running with the screen off
    assets::install(&ui);
    emoji::picker::wire(&ui);
    let _emoji_timer = emoji::bridge::wire(&ui); // keep alive until the window closes
    let list = Rc::new(VecModel::default());
    let log = ChatLog::new();
    ui.set_entries(ModelRc::from(list.clone()));
    ui.set_messages(log.model());
    chat_text::bridge::wire(&ui, &log);
    let picker_rows = Rc::new(VecModel::default());
    ui.set_picker_rows(ModelRc::from(picker_rows.clone()));

    let me = engine.profile();
    ui.set_my_name(me.shown_name().into());
    ui.set_my_initial(initial_for(me.shown_name()).into());
    ui.set_my_tint(tint_for(&me.id.0));
    ui.set_my_account_name(me.name.clone().into()); // fixed; the display name never changes it
    ui.set_my_avatar(avatar_image(me.avatar.as_deref()));
    ui.set_my_status(ui_status(me.status));

    let online: HashMap<UserId, Profile> = engine.visible_peers().into_iter().map(|p| (p.id.clone(), p)).collect();
    let app = Rc::new(RefCell::new(App {
        ui: ui.as_weak(),
        engine: engine.clone(),
        sound_throttle: Default::default(),
        sound: sound::Player::open().map(|mut p| {
            p.volume = saved.volume;
            p
        }),
        audio: None,
        cam_choice: lancer_core::video::devices::Choice::from_key(&saved.devices.cam_device).unwrap_or(lancer_core::video::devices::Choice::Still),
        devices: saved.devices.clone(),
        video_on_join: false,
        call_timer: slint::Timer::default(),
        video: calls::VideoUi::default(),
        sound_on: saved.sound,
        volume: saved.volume,
        keep_running: saved.keep_running,
        window: saved.window,
        keys: saved.keys.clone(),
        ptt: ptt::Ptt::new(mic_ui::Activation::from_index(saved.mic_mode)),
        me,
        dir: dir.clone(),
        known: online.clone(),
        online,
        groups: engine.group_chats(),
        collapsed: HashSet::new(),
        entries: Vec::new(),
        list,
        log,
        chats: HashMap::new(),
        transfers: Transfers::default(),
        group_sends: HashMap::new(),
        transfer_batch: HashMap::new(),
        group_shares: HashMap::new(),
        file_chats: HashMap::new(),
        loaded: HashSet::new(),
        unread: HashMap::new(),
        nudge_until: HashMap::new(),
        typing: HashMap::new(),
        call_chat: None,
        ongoing_calls: Default::default(),
        ongoing_since: Default::default(),
        shake_timer: Rc::new(slint::Timer::default()),
        selected: None,
        open_row: None,
        picker_rows,
        picker: None,
        picker_acts: Vec::new(),
        picker_mode: PickMode::New,
        status: HashMap::new(),
    }));
    app.borrow_mut().rebuild();

    ui.on_category_toggled({
        let app = app.clone();
        move |key| {
            let mut a = app.borrow_mut();
            let key = key.to_string();
            if !a.collapsed.remove(&key) {
                a.collapsed.insert(key);
            }
            a.rebuild();
        }
    });
    ui.on_chat_selected({
        let app = app.clone();
        move |i| {
            if i >= 0 {
                app.borrow_mut().select(i as usize);
            }
        }
    });
    let _tick = slint::Timer::default();
    _tick.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), {
        let (app, engine, ui) = (app.clone(), engine.clone(), ui.as_weak());
        #[cfg(not(target_os = "android"))]
        let mut seen = None;
        move || {
            app.borrow_mut().tick();
            if let Some(key) = platform::take_open_target() {
                app.borrow_mut().open_target(&key); // Android: a notification was tapped
            }
            if let Some((image, path)) = platform::take_picked() {
                use_picked(&app, &engine, image, path); // Android: the picker answers later
            }
            if let Some(ui) = ui.upgrade() {
                // Android: keep the layout clear of the system bars (physical px to logical px)
                let (top, bottom) = platform::safe_insets();
                let scale = ui.window().scale_factor().max(0.1);
                ui.set_safe_top(top as f32 / scale);
                ui.set_safe_bottom(bottom as f32 / scale);
                // Desktop: save the window's place once it has held still for a tick
                #[cfg(not(target_os = "android"))]
                {
                    let mut a = app.borrow_mut();
                    let now = platform::window_geometry(&ui, a.window);
                    if now.is_some() && now == seen && now != a.window {
                        a.window = now;
                        a.persist();
                    }
                    seen = now;
                }
            }
        }
    });

    let _ = slint::spawn_local({
        let (app, mut notes) = (app.clone(), engine.notifications());
        async move {
            loop {
                match notes.recv().await {
                    Ok(ev) => app.borrow().on_notify(&ev),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        }
    });

    wiring::wire_group_chats(&ui, &app, &engine);
    wiring::wire_sound(&ui, &app, &saved);
    wiring::wire_files(&ui, &app, &engine);
    wiring::wire_settings(&ui, &app, &engine);
    let _talk_timer = calls::wire(&ui, &app, &engine); // keep alive until the window closes
    let _mic_timer = mic_settings::wire(&ui, &app, &engine);
    let _cam_timer = cam_settings::wire(&ui, &app, &engine);
    let _hotkey_timer = hotkeys::wire(&ui, &app);
    wiring::wire_chat(&ui, &app, &engine);

    let _ = slint::spawn_local({
        let app = app.clone();
        async move {
            while let Some(ev) = events.recv().await {
                app.borrow_mut().on_event(ev);
            }
        }
    });

    // Desktop: closing/minimizing hides to the tray. Without a tray (or on Android) closing quits.
    #[cfg(not(target_os = "android"))]
    let _tray = match tray::install(&ui) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!("no tray icon, closing the window will quit: {e:#}");
            None
        }
    };
    #[cfg(not(target_os = "android"))]
    let has_tray = _tray.is_some();
    #[cfg(target_os = "android")]
    let has_tray = false;
    if !has_tray {
        ui.window().on_close_requested(|| {
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        });
    }
    // A second launch asks us to show the window instead of showing a message box.
    #[cfg(not(target_os = "android"))]
    {
        let weak = ui.as_weak();
        let served = single_instance::serve(&dir, move || {
            let _ = weak.upgrade_in_event_loop(|ui| tray::show_window(&ui));
        });
        if let Err(e) = served {
            tracing::warn!("a second launch will not be able to show this window: {e}");
        }
    }
    ui.show()?;
    platform::set_window_icon(&ui);
    #[cfg(not(target_os = "android"))]
    platform::set_dialog_parent(&ui);
    #[cfg(not(target_os = "android"))]
    if let Some(g) = saved.window {
        platform::restore_window(&ui, g);
    }
    slint::run_event_loop_until_quit()?;
    rt.block_on(engine.shutdown());
    Ok(())
}

#[cfg(test)]
mod first_chat_tests {
    use super::*;
    use lancer_core::model::{Profile, Status};

    fn header() -> Entry {
        Entry::Header { key: "k".into(), title: "Others".into(), count: 1, collapsed: false }
    }

    fn peer(id: &str) -> Entry {
        Entry::Peer(Profile { id: UserId(id.into()), name: id.into(), avatar: None, status: Status::Online, role: None, display_name: String::new() })
    }

    #[test]
    fn the_first_chat_row_skips_headers() {
        assert_eq!(first_chat_row(&[]), None);
        assert_eq!(first_chat_row(&[header()]), None);
        assert_eq!(first_chat_row(&[header(), peer("a@t"), peer("b@t")]), Some(1));
        assert_eq!(first_chat_row(&[peer("a@t")]), Some(0));
    }
}
