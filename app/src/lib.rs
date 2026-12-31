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

mod assets;
mod avatar_images;
mod call_bar;
mod call_ring;
mod call_wire;
mod calls;
mod capture;
mod call_cues;
mod cam_settings;
mod chat_model;
mod chat_text;
mod credits;
mod emoji;
mod group_send;
mod i18n;
#[cfg(not(target_os = "android"))]
mod clipboard;
#[cfg(not(target_os = "android"))]
mod clipboard_watch;
#[cfg(not(target_os = "android"))]
mod drop;
mod app_chats;
mod app_events;
mod app_files;
mod app_notes;
mod app_nudge;
mod app_picker;
mod app_rows;
mod app_typing;
mod sending;
mod settings;
#[cfg(not(target_os = "android"))]
mod shake;
mod hotkeys;
mod file_open;
mod keybinds;
mod links;
mod log_layer;
mod mic_settings;
mod ptt;
mod mic_ui;
mod picker;
mod platform;
mod single_instance;
mod still_avatar;
mod sound;
mod startup;
mod toast;
mod toggle;
mod transfers;
#[cfg(not(target_os = "android"))]
mod tray;
mod video_view;
mod view_data;
mod wiring;

use chat_model::{format_time, merge_history, split_rules, ChatLog, Line, Part};
use group_send::GroupSend;
use transfers::{offer_ticks, format_size, State, Transfers};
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
    /// Interface language of the settings page ("" = system default).
    language: String,
    /// Desktop: where the window was last seen, saved in settings.json.
    window: Option<settings::WindowGeometry>,
    keys: keybinds::Keybinds,
    ptt: ptt::Ptt,
    me: Profile,
    /// Where identity and settings live.
    dir: PathBuf,
    /// Decoded avatars (see `avatar_of`).
    avatars: avatar_images::AvatarImages,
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
    /// Cards of files we are about to send (saving a snippet, hashing): the card's token -> file name and, when
    /// preparing failed, why. The real card replaces the line when the engine has the offer (`place_card`).
    preparing: HashMap<uuid::Uuid, (String, Option<String>)>,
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
    #[cfg_attr(target_os = "android", allow(dead_code))] // desktop only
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
    /// Counts opened pickers, so that a late check result can tell that its page is gone.
    picker_opened: u32,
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
    /// Rebuild the sidebar list from the current peers/groups/collapsed set.
    fn rebuild(&mut self) {
        self.sync_picker();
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
                row.detail = crate::i18n::tr("Offline").into();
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
            let unread: i32 = self.unread.values().sum();
            ui.set_window_title(window_title(unread).into());
            #[cfg(not(target_os = "android"))]
            tray::set_unread(unread > 0);
        }
    }

    /// Change our own profile: refresh the UI, persist, and return it for announcing to peers.
    fn update_profile(&mut self, f: impl FnOnce(&mut Profile)) -> Profile {
        let before = (self.me.shown_name().to_string(), self.me.avatar.clone());
        f(&mut self.me);
        let me = self.me.clone();
        if before.1 != me.avatar {
            self.avatars.forget(&me.id);
        }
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
            language: self.language.clone(),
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
    let _ = run(); // `run` logs its own error
}

/// The whole program (`main` on desktop, `android_main` on Android calls it too).
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    // a GUI build has no console: what stops the program goes to the debug log
    startup::start().inspect_err(|e| lancer_core::debuglog::error(format!("lancer stopped: {e}")))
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
