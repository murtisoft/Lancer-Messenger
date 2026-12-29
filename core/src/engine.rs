//! `Engine`: the one object the UI talks to. Glues discovery + network + presence + messaging.
//!
//! Events go out on the channel returned by `Engine::start`. Direct text messages are
//! acknowledged automatically; the sender gets `Event::MessageStatus`.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use tokio::{sync::{broadcast, mpsc}, task::AbortHandle, time::{interval, sleep}};
use uuid::Uuid;

use crate::{
    call::{CallMachine, EndReason},
    delivery::{Delivery, GroupChatAcks, Ticks, ACK_TIMEOUT},
    discovery::{Discovery, DiscoveryConfig, DiscoveryEvent},
    group_chats::{GroupChat, GroupChatBook, InfoOutcome},
    history::{History, StoredMessage},
    identity::{Identity, UserId},
    model::{ChatId, Message, Profile, Status},
    net::{NetEvent, Network},
    notify::{NotifyEvent, NudgeGate},
    outbox::{Outbox, Pending},
    presence::{PresenceEvent, Roster},
    protocol::Packet,
    video::slot::FrameSlot,
    trust::TrustStore,
};

mod calls;
mod chat_log;
mod dispatch;
mod files;
mod group_calls;
mod groups;
mod loops;
mod mesh;
mod seen;
mod typing;

use chat_log::{history_title, hosted_by, name_of, peer_profile_seen, register_group, sanitize_avatar, save_history, sync_group_file_names, update_history_sender};
use dispatch::{group_chat_info, net_loop};
use loops::{call_tick_loop, discovery_loop, redial_if_announced, retry_loop};
use seen::Seen;

const REDIAL_DELAY: Duration = Duration::from_secs(1);
/// The peer with the larger id waits this long before dialing, so normally only the smaller
/// id dials and no duplicate connections (and no lost in-flight messages) happen.
const DIAL_GRACE: Duration = Duration::from_secs(1);

fn dial_delay(my_id: &UserId, peer: &UserId) -> Duration {
    if my_id < peer {
        Duration::ZERO
    } else {
        DIAL_GRACE
    }
}

#[derive(Debug)]
pub enum Event {
    Presence(PresenceEvent),
    /// A message from someone else (already stamped with our local receive time).
    Message(Message),
    /// Delivery state of a message we sent (ticks): sent, delivered, failed or unknown. It can
    /// arrive before the caller of `send_*` has shown the message, so remember it by `id`.
    MessageStatus { chat: ChatId, id: Uuid, state: Delivery },
    /// We were added to a group.
    GroupChatCreated(GroupChat),
    /// Group chat name/members changed (including a member leaving).
    GroupChatUpdated(GroupChat),
    /// We were removed from a group (local copy deleted).
    GroupChatRemoved(Uuid),
    /// A member of a group we share just connected (again): they receive group messages now.
    GroupChatMemberJoined { group: Uuid, member: UserId },
    /// A member of a group we share disconnected: they get no group messages until they are back.
    GroupChatMemberLeft { group: Uuid, member: UserId },
    /// A member left the group chat on purpose (it is already removed from the members).
    GroupChatMemberQuit { group: Uuid, member: UserId },
    /// A peer offers us a file (`name` is already made safe). Answer with `accept_file` / `reject_file`.
    FileOffered { from: UserId, id: Uuid, name: String, size: u64 },
    /// The preview picture (WebP, already checked) of the offered file `id`; arrives right after `FileOffered`.
    /// For a file we offer ourselves it is our own preview, with the recipient as `from`.
    FilePreview { from: UserId, id: Uuid, webp: Vec<u8> },
    /// The sender accepted our request but is busy serving others: `ahead` transfers wait before ours.
    /// Data starts later on its own (first `FileProgress`); show "waiting" until then.
    FileQueued { from: UserId, id: Uuid, ahead: u32 },
    /// The next `FileOffered` `id` from `from` was shared with group chat `group` (arrives right before it;
    /// the sender is NOT checked to be a member here).
    FileGroup { from: UserId, id: Uuid, group: Uuid },
    /// Transfer progress, at most once per whole percent. `incoming`: we are receiving.
    FileProgress { peer: UserId, id: Uuid, done: u64, total: u64, incoming: bool },
    /// Transfer finished. `path`: where the received file was saved, or the file we sent.
    FileCompleted { peer: UserId, id: Uuid, incoming: bool, path: PathBuf },
    /// The peer declined our offer.
    FileRejected { peer: UserId, id: Uuid },
    /// The peer got our offer `id` and shows it: the offer is delivered, whatever they answer later.
    FileOfferAcked { peer: UserId, id: Uuid },
    /// Transfer ended without success (cancelled, checksum, connection lost, disk error...).
    FileFailed { peer: UserId, id: Uuid, incoming: bool, reason: String },
    /// Someone nudged us (direct chat, or a group we share). Already limited to one per chat per 5 s.
    Nudge { chat: ChatId, from: UserId },
    /// Who is typing in `chat` right now (not us); sent only when the list changes, an empty list = nobody.
    Typing { chat: ChatId, peers: Vec<UserId> },
    /// Someone is calling us; answer with `accept_call` / `reject_call`.
    CallIncoming { from: UserId, call_id: Uuid, video: bool },
    /// Something happened in a call that belongs in the chat log of `chat` (see `call_event`). Comes in
    /// addition to the call events below, which drive the call UI.
    CallEvent { chat: ChatId, event: crate::call_event::CallEvent },
    /// A call became active (voice session starts).
    CallStarted { peer: UserId, call_id: Uuid, video: bool },
    /// A call is over (hangup, reject, timeout, connection lost...).
    CallEnded { peer: UserId, call_id: Uuid, reason: EndReason },
    /// The peer turned their video on or off during the active call (`on` = it is on now).
    CallPeerVideo { peer: UserId, call_id: Uuid, on: bool },
    /// The peer lost a frame of our video in call `call_id` and wants a keyframe next. The engine already asked the video session for one; this is informational.
    KeyframeRequested { peer: UserId, call_id: Uuid },
    /// We are in the group call of `group` now.
    GroupCallStarted { group: Uuid },
    /// `peer` is in our group call (joined, or answered our join).
    GroupCallPeerJoined { group: Uuid, peer: UserId },
    /// `peer` left our group call (or lost connection).
    GroupCallPeerLeft { group: Uuid, peer: UserId },
    /// A participant of the group call turned their video on or off.
    GroupCallPeerVideo { group: Uuid, peer: UserId, on: bool },
    /// We left the group call.
    GroupCallEnded { group: Uuid },
    /// People are in the group call of `group` and we are not (12.4.3): `count` of them, 0 = it is over.
    /// Only sent for calls we are not in; the ribbon of that group chat shows `count` / 8.
    GroupCallOngoing { group: Uuid, count: usize },
    /// A known peer's security key changed (e.g. it reinstalled). The new key is already accepted and
    /// pinned and the peer is connected; show it as a chat event. Follows that peer's `Presence(Online)`.
    KeyChanged { peer: UserId },
}

pub struct EngineConfig {
    pub identity: Identity,
    pub profile: Profile,
    pub trust: TrustStore,
    pub groups: GroupChatBook,
    pub outbox: Outbox,
    /// Save every message (sent and received) as HTML history. `None` disables saving.
    pub history: Option<History>,
    /// Cache received peer avatars as `<UserId>.webp` here. `None` disables caching.
    pub avatar_dir: Option<PathBuf>,
    /// Re-send an unacknowledged message to a connected peer after this long.
    pub retry_after: Duration,
    pub listen: SocketAddr,
    /// `None` disables discovery (tests, manual connect). `id`/`tcp_port` are filled in by the engine.
    pub discovery: Option<DiscoveryConfig>,
    /// Where accepted files are saved (created on demand).
    pub download_dir: PathBuf,
    /// Larger offered files are declined automatically.
    pub max_file_size: u64,
}

impl EngineConfig {
    pub fn new(identity: Identity, profile: Profile, trust: TrustStore) -> Self {
        let discovery = Some(DiscoveryConfig::new(identity.id.clone(), 0));
        EngineConfig { identity, profile, trust, groups: GroupChatBook::in_memory(), outbox: Outbox::in_memory(), history: None, avatar_dir: None, retry_after: Duration::from_secs(5), listen: ([0, 0, 0, 0], 0).into(), discovery, download_dir: std::env::temp_dir().join("lancer-downloads"), max_file_size: crate::transfer::DEFAULT_MAX_FILE_SIZE }
    }
}

struct Inner {
    net: Network,
    my_id: UserId,
    discovery: Mutex<Option<Discovery>>,
    roster: Mutex<Roster>,
    groups: Mutex<GroupChatBook>,
    /// Group chat -> who hosts it: us when we created it, else whoever sent us its first info (this run only).
    /// The host's name is the name part of the group chat's history files.
    group_hosts: Mutex<HashMap<Uuid, UserId>>,
    outbox: Mutex<Outbox>,
    /// Group chat messages still waiting for acks: id -> (group, who is left, did anyone ack yet).
    group_chat_acks: Mutex<HashMap<Uuid, (Uuid, GroupChatAcks)>>,
    /// Nudge cooldowns per chat: ones we sent / ones we accepted.
    nudge_out: Mutex<HashMap<ChatId, NudgeGate>>,
    nudge_in: Mutex<HashMap<ChatId, NudgeGate>>,
    /// Who is typing per chat (what we received) / throttle of our own typing signal per chat.
    typing_in: Mutex<HashMap<ChatId, typing::Room>>,
    typing_out: Mutex<HashMap<ChatId, crate::typing::TypingSender>>,
    history: Option<History>,
    avatar_dir: Option<PathBuf>,
    /// Display names of every peer seen this run (for history titles).
    names: Mutex<HashMap<UserId, String>>,
    /// Recently received message ids, to drop duplicates caused by retries.
    seen: Mutex<Seen>,
    /// Peers currently announcing themselves, with their dial address.
    discovered: Mutex<HashMap<UserId, Vec<SocketAddr>>>,
    /// Group mesh checks waiting for their members' reports, by probe id (see `engine/mesh.rs`).
    mesh_waits: Mutex<HashMap<Uuid, mesh::Reports>>,
    tasks: Mutex<Vec<AbortHandle>>,
    events: mpsc::Sender<Event>,
    /// Hook points for sound/toast/badge; nobody listening is fine.
    notify: broadcast::Sender<NotifyEvent>,
    files: Mutex<files::Files>,
    /// The one direct call (ringing or active) we can be in; see `engine/calls.rs`.
    call_machine: Mutex<CallMachine>,
    call_rt: Mutex<calls::CallRt>,
    /// Pictures we send in a call (the app's camera / screen capture writes here) and the peer's
    /// picture to show. Both live as long as the engine; the call's video session connects them.
    video_out: FrameSlot,
    video_in: FrameSlot,
    /// Our group chat call, if any (signaling; its audio and video live in `group_rt`, see `engine/group_calls.rs`).
    group_call: Mutex<crate::group_call::GroupCallMachine>,
    group_rt: Mutex<group_calls::GroupRt>,
    download_dir: PathBuf,
    max_file_size: u64,
}

/// Result of a group send: members that could not be reached; they never get this message.
#[derive(Debug)]
pub struct GroupChatSent {
    pub message: Message,
    pub missed: Vec<UserId>,
}

/// Cheap to clone.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    pub async fn start(cfg: EngineConfig) -> Result<(Engine, mpsc::Receiver<Event>)> {
        let stealth = cfg.profile.status == Status::Stealth;
        let (net, net_rx) = Network::start(cfg.profile, &cfg.identity, cfg.trust, cfg.listen).await?;

        let (discovery, disc_rx) = match cfg.discovery {
            Some(mut d) => {
                d.id = cfg.identity.id.clone();
                d.tcp_port = net.local_port();
                match Discovery::start(d).await {
                    Ok((disc, rx)) => {
                        disc.set_stealth(stealth);
                        (Some(disc), Some(rx))
                    }
                    Err(e) => {
                        net.shutdown();
                        return Err(e);
                    }
                }
            }
            None => (None, None),
        };

        let (events, rx) = mpsc::channel(256);
        let inner = Arc::new(Inner {
            net,
            group_call: Mutex::new(crate::group_call::GroupCallMachine::new(cfg.identity.id.clone())),
            group_rt: Mutex::new(group_calls::GroupRt::default()),
            my_id: cfg.identity.id,
            discovery: Mutex::new(discovery),
            roster: Mutex::new(Roster::new()),
            groups: Mutex::new(cfg.groups),
            group_hosts: Mutex::new(HashMap::new()),
            outbox: Mutex::new(cfg.outbox),
            group_chat_acks: Mutex::new(HashMap::new()),
            nudge_out: Mutex::new(HashMap::new()),
            nudge_in: Mutex::new(HashMap::new()),
            typing_in: Mutex::new(HashMap::new()),
            typing_out: Mutex::new(HashMap::new()),
            history: cfg.history,
            avatar_dir: cfg.avatar_dir,
            names: Mutex::new(HashMap::new()),
            seen: Mutex::new(Seen::default()),
            discovered: Mutex::new(HashMap::new()),
            mesh_waits: Mutex::new(HashMap::new()),
            tasks: Mutex::new(Vec::new()),
            events,
            notify: broadcast::channel(64).0,
            files: Mutex::new(files::Files::default()),
            call_machine: Mutex::new(CallMachine::new()),
            call_rt: Mutex::new(calls::CallRt::default()),
            video_out: FrameSlot::new(),
            video_in: FrameSlot::new(),
            download_dir: cfg.download_dir,
            max_file_size: cfg.max_file_size,
        });

        let mut handles = vec![
            tokio::spawn(net_loop(inner.clone(), net_rx)).abort_handle(),
            tokio::spawn(retry_loop(inner.clone(), cfg.retry_after)).abort_handle(),
            tokio::spawn(call_tick_loop(inner.clone())).abort_handle(),
        ];
        if let Some(rx) = disc_rx {
            handles.push(tokio::spawn(discovery_loop(inner.clone(), rx)).abort_handle());
        }
        *inner.tasks.lock().unwrap() = handles;
        Ok((Engine { inner }, rx))
    }

    /// Subscribe to user-facing notifications (see `notify`). Subscribe before the events you want.
    pub fn notifications(&self) -> broadcast::Receiver<NotifyEvent> {
        self.inner.notify.subscribe()
    }

    pub fn network(&self) -> &Network {
        &self.inner.net
    }

    pub fn my_id(&self) -> &UserId {
        &self.inner.my_id
    }

    pub fn profile(&self) -> Profile {
        self.inner.net.profile()
    }

    /// Peers currently shown as online (connected and not stealth), sorted by name.
    pub fn visible_peers(&self) -> Vec<Profile> {
        self.inner.roster.lock().unwrap().visible()
    }

    /// Is there a live connection to `id`? True for stealth peers, who only look offline.
    pub fn is_connected(&self, id: &UserId) -> bool {
        self.inner.net.is_connected(id)
    }

    /// Send a direct text message. Returns the message as it should appear in our own chat.
    /// If the peer is offline the message is queued and sent when they reconnect;
    /// Its `MessageStatus` becomes `Delivered` once they acknowledge it.
    pub async fn send_text(&self, to: &UserId, text: String) -> Result<Message> {
        crate::protocol::check_text(&text)?;
        let id = Uuid::new_v4();
        let p = Pending { id, to: to.clone(), text: text.clone() };
        self.inner.outbox.lock().unwrap().push(p.clone())?;
        let msg = Message::new(id, ChatId::Direct(to.clone()), self.inner.my_id.clone(), text);
        // saved before it is sent, so the line exists when the first tick update arrives
        save_history(&self.inner, &msg, true);
        deliver_reporting(&self.inner, &p, true).await;
        Ok(msg)
    }

    /// Saved messages of a chat, oldest first (`limit` = newest N). Empty if history is disabled.
    pub fn load_history(&self, chat: &ChatId, limit: Option<usize>) -> Result<Vec<StoredMessage>> {
        match &self.inner.history {
            Some(h) => {
                register_group(&self.inner, h, chat);
                h.load(chat, limit)
            }
            None => Ok(Vec::new()),
        }
    }

    /// Save a note of the chat log (a call event, somebody joined, a nudge) as a centered line in the
    /// chat's history (errors are logged, never fatal).
    pub fn save_event(&self, chat: &ChatId, text: &str) {
        let Some(history) = &self.inner.history else { return };
        let Some(title) = history_title(&self.inner, history, chat) else { return };
        if let Err(e) = history.append_event(chat, &title, chrono::Local::now(), text) {
            crate::debuglog::warn(format!("saving history failed: {e:#}"));
        }
    }

    /// Show `ticks` on our saved line `id` of `chat` (sent on `day`) in the chat's history page; errors are
    /// logged, never fatal.
    pub fn save_ticks(&self, chat: &ChatId, day: chrono::NaiveDate, id: Uuid, ticks: Ticks) {
        let Some(history) = &self.inner.history else { return };
        if let Err(e) = history.update_ticks(chat, day, id, ticks) {
            crate::debuglog::warn(format!("saving ticks failed: {e:#}"));
        }
    }

    /// Number of unacknowledged messages (all peers).
    pub fn pending_total(&self) -> usize {
        self.inner.outbox.lock().unwrap().len()
    }

    /// Number of unacknowledged messages for one peer.
    pub fn pending_for(&self, peer: &UserId) -> usize {
        self.inner.outbox.lock().unwrap().len_for(peer)
    }

    /// Change our profile/status. Stealth also stops discovery announcements.
    pub async fn set_profile(&self, profile: Profile) -> Result<()> {
        let stealth = profile.status == Status::Stealth;
        let old = self.inner.net.profile();
        if old.shown_name() != profile.shown_name() || old.avatar != profile.avatar {
            let avatar = profile.avatar.as_deref().filter(|_| old.avatar != profile.avatar);
            update_history_sender(&self.inner, &profile.id, profile.shown_name(), avatar);
        }
        if old.shown_name() != profile.shown_name() {
            sync_group_file_names(&self.inner, &self.inner.my_id, profile.shown_name());
        }
        self.inner.net.set_profile(profile).await?;
        if let Some(d) = self.inner.discovery.lock().unwrap().as_ref() {
            d.set_stealth(stealth);
        }
        Ok(())
    }
}

/// Try to send one pending message now. True if it went out (it stays queued until acked).
async fn deliver(inner: &Arc<Inner>, p: &Pending) -> bool {
    let packet = Packet::Text { id: p.id, group: None, text: p.text.clone() };
    let ok = inner.net.send(&p.to, packet).await.is_ok();
    if ok {
        inner.outbox.lock().unwrap().mark_sent(&p.to, &p.id, Instant::now());
    }
    ok
}

/// Tell the UI how a message is doing.
async fn emit_status(inner: &Inner, chat: ChatId, id: Uuid, state: Delivery) {
    let _ = inner.events.send(Event::MessageStatus { chat, id, state }).await;
}

/// Deliver a queued direct message and report it: `Sent` (and a timer that turns it into
/// `Unknown` if no ack comes) when it went out; `Unknown` if it did not and `report_miss` is set.
async fn deliver_reporting(inner: &Arc<Inner>, p: &Pending, report_miss: bool) -> bool {
    let ok = deliver(inner, p).await;
    if ok {
        emit_status(inner, ChatId::Direct(p.to.clone()), p.id, Delivery::Sent).await;
        let inner = inner.clone();
        let (to, id) = (p.to.clone(), p.id);
        tokio::spawn(async move {
            sleep(ACK_TIMEOUT).await;
            let unacked = inner.outbox.lock().unwrap().for_peer(&to).iter().any(|q| q.id == id);
            if unacked {
                emit_status(&inner, ChatId::Direct(to), id, Delivery::Unknown).await;
            }
        });
    } else if report_miss {
        emit_status(inner, ChatId::Direct(p.to.clone()), p.id, Delivery::Unknown).await;
    }
    ok
}

/// A peer disconnected: stop waiting for its acks on group messages. A member that left without
/// acking means the message was not received by everybody: once nobody else is awaited either, it ends
/// as `Failed` (red cross), or `Received` when it was only the last ones that all acked in time.
fn group_chat_member_gone(inner: &Inner, who: &UserId, out: &mut Vec<Event>) {
    let mut acks = inner.group_chat_acks.lock().unwrap();
    let mut finished = Vec::new();
    for (id, (group, wait)) in acks.iter_mut() {
        if let Some(state) = wait.drop_member(who) {
            finished.push((*id, *group, state));
        }
    }
    for (id, group, state) in finished {
        acks.remove(&id);
        out.push(Event::MessageStatus { chat: ChatId::GroupChat(group), id, state });
    }
}

/// A peer disconnected: direct messages that went out but were never acked are a known failure now
/// (red cross on the second tick). They are sent again when the peer is back and then update their ticks.
fn direct_peer_gone(inner: &Inner, who: &UserId, out: &mut Vec<Event>) {
    let outbox = inner.outbox.lock().unwrap();
    for p in outbox.for_peer(who).into_iter().filter(|p| outbox.was_sent(&p.to, &p.id)) {
        out.push(Event::MessageStatus { chat: ChatId::Direct(who.clone()), id: p.id, state: Delivery::Failed });
    }
}

/// Peer (re)connected: send everything still unacknowledged, oldest first.
async fn flush_peer(inner: &Arc<Inner>, peer: &UserId) {
    let items = inner.outbox.lock().unwrap().for_peer(peer);
    for p in items {
        if !deliver_reporting(inner, &p, false).await {
            break;
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod avatar_tests;
