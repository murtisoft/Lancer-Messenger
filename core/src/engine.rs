//! `Engine`: the one object the UI talks to. Glues discovery + network + presence + messaging.
//!
//! Events go out on the channel returned by `Engine::start`. Direct text messages are
//! acknowledged automatically; the sender gets `Event::Delivered`.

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
    delivery::{Delivery, GroupChatAcks, ACK_TIMEOUT},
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
mod files;
mod group_calls;
mod typing;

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
    /// The peer acknowledged our message `id`.
    Delivered { peer: UserId, id: Uuid },
    /// Delivery state of a message we sent (ticks): sent, received, failed or unknown. It can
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

/// Bounded memory of received message ids.
#[derive(Default)]
struct Seen {
    order: VecDeque<(UserId, Uuid)>,
    set: HashSet<(UserId, Uuid)>,
}

impl Seen {
    const CAP: usize = 4096;

    /// True the first time `(from, id)` is seen.
    fn first_time(&mut self, from: &UserId, id: Uuid) -> bool {
        let key = (from.clone(), id);
        if !self.set.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        if self.order.len() > Self::CAP {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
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
    /// `Event::Delivered` fires once they acknowledge it.
    pub async fn send_text(&self, to: &UserId, text: String) -> Result<Message> {
        let id = Uuid::new_v4();
        let p = Pending { id, to: to.clone(), group: None, text: text.clone() };
        self.inner.outbox.lock().unwrap().push(p.clone())?;
        deliver_reporting(&self.inner, &p, true).await;
        let msg = Message::new(id, ChatId::Direct(to.clone()), self.inner.my_id.clone(), text);
        save_history(&self.inner, &msg, true);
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


    // ---------- groups ----------

    pub fn group_chats(&self) -> Vec<GroupChat> {
        self.inner.groups.lock().unwrap().list()
    }

    /// Create a group and tell the members. Members that are offline get the group when they
    /// next connect.
    pub async fn create_group_chat(&self, name: String, members: Vec<UserId>) -> Result<GroupChat> {
        let g = self.inner.groups.lock().unwrap().create(&self.inner.my_id, name, members)?;
        self.inner.group_hosts.lock().unwrap().insert(g.id, self.inner.my_id.clone());
        self.send_group_chat_info(&g).await;
        Ok(g)
    }

    /// The automatic name of the next group chat we create, e.g. `Amy's Group Chat 3`. The number is one more
    /// than the highest of today's group chat files hosted by us and of the group chats we host that are alive
    /// now, so it never repeats a number that is in the chat logs of the day.
    pub fn next_group_chat_name(&self) -> String {
        let host = self.inner.net.profile().shown_name().to_string();
        let mut highest = self.inner.history.as_ref().map_or(0, |h| h.max_group_number(&host, chrono::Local::now().date_naive()));
        let mine = hosted_by(&self.inner, &self.inner.my_id);
        for g in self.inner.groups.lock().unwrap().list().iter().filter(|g| mine.contains(&g.id)) {
            highest = highest.max(crate::file_names::group_number(&g.name).unwrap_or(0));
        }
        crate::group_chats::auto_name(&host, highest + 1)
    }

    pub async fn add_group_chat_members(&self, id: Uuid, new: Vec<UserId>) -> Result<GroupChat> {
        let g = self.inner.groups.lock().unwrap().add_members(&self.inner.my_id, &id, new)?;
        self.send_group_chat_info(&g).await;
        Ok(g)
    }

    pub async fn rename_group_chat(&self, id: Uuid, name: String) -> Result<GroupChat> {
        let g = self.inner.groups.lock().unwrap().rename(&self.inner.my_id, &id, name)?;
        self.send_group_chat_info(&g).await;
        Ok(g)
    }

    /// Leave a group chat on purpose (also ends our call in it). We are back only when someone invites us again.
    pub async fn leave_group_chat(&self, id: Uuid) -> Result<()> {
        if self.group_call_id() == Some(id) {
            self.leave_group_call().await;
        }
        let old = self.inner.groups.lock().unwrap().leave(&id)?.context("not in that group chat")?;
        for m in old.members.iter().filter(|m| **m != self.inner.my_id) {
            let _ = self.inner.net.send(m, Packet::GroupLeave { id }).await;
        }
        Ok(())
    }

    /// Send a message to every other member (one copy each, same message id). Group chat messages are
    /// live only: nothing is queued or saved, members that are offline right now are listed in
    /// `missed` and never get it.
    pub async fn send_group_chat_text(&self, group: Uuid, text: String) -> Result<GroupChatSent> {
        let g = self.inner.groups.lock().unwrap().get(&group).context("unknown group chat")?;
        let id = Uuid::new_v4();
        let (mut missed, mut reached) = (Vec::new(), Vec::new());
        for m in g.members.iter().filter(|m| **m != self.inner.my_id) {
            let packet = Packet::Text { id, group: Some(group), text: text.clone() };
            if self.inner.net.send(m, packet).await.is_err() {
                missed.push(m.clone());
            } else {
                reached.push(m.clone());
            }
        }
        let message = Message::new(id, ChatId::GroupChat(group), self.inner.my_id.clone(), text);
        if reached.is_empty() {
            emit_status(&self.inner, ChatId::GroupChat(group), id, Delivery::Failed).await;
        } else {
            save_history(&self.inner, &message, true);
            self.inner.group_chat_acks.lock().unwrap().insert(id, (group, GroupChatAcks::new(reached).with_missed(!missed.is_empty())));
            emit_status(&self.inner, ChatId::GroupChat(group), id, Delivery::Sent).await;
            let inner = self.inner.clone();
            tokio::spawn(async move {
                sleep(ACK_TIMEOUT).await;
                let waiting = inner.group_chat_acks.lock().unwrap().contains_key(&id);
                if waiting {
                    emit_status(&inner, ChatId::GroupChat(group), id, Delivery::Unknown).await;
                }
            });
        }
        Ok(GroupChatSent { message, missed })
    }

    /// Nudge a chat (direct: that peer; group: every connected member). Live only, never queued.
    /// `Ok(false)`: inside the 5 s cooldown, nothing was sent. Error: nobody could be reached.
    pub async fn send_nudge(&self, chat: ChatId) -> Result<bool> {
        let (targets, group) = match &chat {
            ChatId::Direct(p) => (vec![p.clone()], None),
            ChatId::GroupChat(g) => {
                let grp = self.inner.groups.lock().unwrap().get(g).context("unknown group chat")?;
                (grp.members.into_iter().filter(|m| *m != self.inner.my_id).collect(), Some(*g))
            }
        };
        let ready = self.inner.nudge_out.lock().unwrap().entry(chat.clone()).or_default().ready_at(Instant::now());
        if !ready {
            return Ok(false);
        }
        let mut reached = 0;
        for m in &targets {
            if self.inner.net.send(m, Packet::Nudge { group }).await.is_ok() {
                reached += 1;
            }
        }
        anyhow::ensure!(reached > 0, "nobody is connected");
        self.inner.nudge_out.lock().unwrap().entry(chat).or_default().try_pass(Instant::now());
        Ok(true)
    }

    async fn send_group_chat_info(&self, g: &GroupChat) {
        for m in g.members.iter().filter(|m| **m != self.inner.my_id) {
            let _ = self.inner.net.send(m, group_chat_info(g)).await;
        }
    }

    pub async fn shutdown(&self) {
        for h in self.inner.tasks.lock().unwrap().drain(..) {
            h.abort();
        }
        self.inner.net.shutdown();
        let discovery = self.inner.discovery.lock().unwrap().take();
        if let Some(d) = discovery {
            d.shutdown().await;
        }
    }
}

async fn net_loop(inner: Arc<Inner>, mut rx: mpsc::Receiver<NetEvent>) {
    while let Some(mut ev) = rx.recv().await {
        // what a peer sent as its avatar is checked and converted before anything stores or shows it
        match &mut ev {
            NetEvent::Connected(p) => sanitize_avatar(p),
            NetEvent::Packet { packet: Packet::ProfileUpdate(p), .. } => sanitize_avatar(p),
            _ => {}
        }
        match &ev {
            NetEvent::Connected(p) => peer_profile_seen(&inner, p),
            NetEvent::Packet { from, packet: Packet::ProfileUpdate(p) } if p.id == *from => peer_profile_seen(&inner, p),
            _ => {}
        }
        let presence = inner.roster.lock().unwrap().handle(&ev);
        if let Some(p) = presence {
            if let PresenceEvent::Online(profile) = &p {
                let _ = inner.notify.send(NotifyEvent::PeerOnline { peer: profile.id.clone() });
            }
            if inner.events.send(Event::Presence(p)).await.is_err() {
                return;
            }
        }
        // a stealth peer that messages us shows itself to us
        if let NetEvent::Packet { from, packet: Packet::Text { group: None, .. } } = &ev {
            let revealed = inner.roster.lock().unwrap().reveal(from);
            if let Some(p) = revealed {
                if inner.events.send(Event::Presence(p)).await.is_err() {
                    return;
                }
            }
        }
        let mut out: Vec<Event> = Vec::new();
        match ev {
            NetEvent::Connected(peer) => {
                sync_group_chats(&inner, &peer.id).await;
                for group in shared_group_chat_ids(&inner, &peer.id) {
                    out.push(Event::GroupChatMemberJoined { group, member: peer.id.clone() });
                }
                flush_peer(&inner, &peer.id).await;
            }
            NetEvent::Disconnected(id) => {
                group_chat_member_gone(&inner, &id, &mut out);
                direct_peer_gone(&inner, &id, &mut out);
                typing::peer_gone(&inner, &id, &mut out);
                // going offline removes the peer from our group chats until it is invited again
                let changed = inner.groups.lock().unwrap().remove_offline(&inner.my_id, &id);
                for g in changed {
                    out.push(Event::GroupChatMemberLeft { group: g.id, member: id.clone() });
                    for m in g.members.iter().filter(|m| **m != inner.my_id) {
                        let _ = inner.net.send(m, group_chat_info(&g)).await;
                    }
                    out.push(Event::GroupChatUpdated(g));
                }
                files::fail_peer(&inner, &id, &mut out);
                calls::peer_gone(&inner, &id, &mut out).await;
                group_calls::peer_gone(&inner, &id, &mut out).await;
                redial_if_announced(&inner, id)
            }
            NetEvent::KeyChanged(id) => out.push(Event::KeyChanged { peer: id }),
            NetEvent::Packet { from, packet } => handle_packet(&inner, from, packet, &mut out).await,
        }
        for e in out {
            if inner.events.send(e).await.is_err() {
                return;
            }
        }
    }
}

fn group_chat_info(g: &GroupChat) -> Packet {
    Packet::GroupInfo {
        id: g.id,
        name: g.name.clone(),
        version: g.version,
        members: g.members.clone(),
    }
}

/// Ids of the groups we and `peer` both belong to, in a stable order.
fn shared_group_chat_ids(inner: &Inner, peer: &UserId) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = inner.groups.lock().unwrap().shared_with(peer).into_iter().map(|g| g.id).collect();
    ids.sort();
    ids
}

/// On every (re)connect, give the peer our copy of the groups we share (newest version wins).
/// Both sides do it, so a peer that restarted and lost its in-memory groups gets them back.
async fn sync_group_chats(inner: &Arc<Inner>, peer: &UserId) {
    let (shared, dropped) = {
        let book = inner.groups.lock().unwrap();
        (book.shared_with(peer), book.dropped_for(peer))
    };
    // group chats we removed the peer from: our newer copy makes it drop its stale one
    for g in shared.into_iter().chain(dropped) {
        let _ = inner.net.send(peer, group_chat_info(&g)).await;
    }
}

async fn handle_packet(inner: &Arc<Inner>, from: UserId, packet: Packet, out: &mut Vec<Event>) {
    match packet {
        Packet::Text { id, group, text } => {
            let chat = match group {
                None => Some(ChatId::Direct(from.clone())),
                Some(g) => inner.groups.lock().unwrap().is_member(&g, &from).then_some(ChatId::GroupChat(g)),
            };
            if let Some(chat) = chat {
                // Always ack (our earlier ack may have been lost), but show it only once.
                let _ = inner.net.send(&from, Packet::Ack { id }).await;
                let fresh = inner.seen.lock().unwrap().first_time(&from, id);
                if fresh {
                    let msg = Message::new(id, chat, from, text);
                    save_history(inner, &msg, false);
                    let note = match &msg.chat {
                        ChatId::Direct(_) => NotifyEvent::MessageReceived { from: msg.from.clone() },
                        ChatId::GroupChat(g) => NotifyEvent::GroupChatMessageReceived { group: *g, from: msg.from.clone() },
                    };
                    let _ = inner.notify.send(note);
                    typing::stopped(inner, msg.chat.clone(), &msg.from, out);
                    out.push(Event::Message(msg));
                }
            }
        }
        Packet::Ack { id } => {
            let result = inner.outbox.lock().unwrap().ack(&from, &id);
            match result {
                Ok(true) => {
                    out.push(Event::MessageStatus { chat: ChatId::Direct(from.clone()), id, state: Delivery::Received });
                    out.push(Event::Delivered { peer: from, id });
                }
                // not a direct message: maybe the ack of a group message, else a duplicate
                Ok(false) => {
                    let done = {
                        let mut acks = inner.group_chat_acks.lock().unwrap();
                        acks.get_mut(&id).and_then(|(group, wait)| wait.ack(&from).map(|state| (*group, state)))
                    };
                    if let Some((group, state)) = done {
                        inner.group_chat_acks.lock().unwrap().remove(&id);
                        out.push(Event::MessageStatus { chat: ChatId::GroupChat(group), id, state });
                    }
                }
                Err(e) => crate::debuglog::warn(format!("outbox ack failed: {e:#}")),
            }
        }
        Packet::GroupInfo { id, name, version, members } => {
            let outcome =
                inner.groups.lock().unwrap().apply_info(&inner.my_id, &from, id, name, version, members);
            match outcome {
                Ok(InfoOutcome::Created(g)) => {
                    // the sender of the first info is the host
                    inner.group_hosts.lock().unwrap().insert(g.id, from.clone());
                    out.push(Event::GroupChatCreated(g));
                }
                Ok(InfoOutcome::Updated(g)) => out.push(Event::GroupChatUpdated(g)),
                Ok(InfoOutcome::Removed(id)) => {
                    inner.group_hosts.lock().unwrap().remove(&id);
                    out.push(Event::GroupChatRemoved(id));
                }
                Ok(InfoOutcome::Tombstoned) => {
                    let _ = inner.net.send(&from, Packet::GroupLeave { id }).await;
                }
                Ok(InfoOutcome::Ignored) => {}
                Err(e) => crate::debuglog::warn(format!("group info failed: {e:#}")),
            }
        }
        Packet::GroupLeave { id } => {
            let result = inner.groups.lock().unwrap().apply_leave(&from, &id);
            match result {
                Ok(Some(g)) => {
                    out.push(Event::GroupChatMemberQuit { group: id, member: from.clone() });
                    out.push(Event::GroupChatUpdated(g));
                }
                Ok(None) => {}
                Err(e) => crate::debuglog::warn(format!("group leave failed: {e:#}")),
            }
        }
        Packet::Nudge { group } => {
            let chat = match group {
                None => Some(ChatId::Direct(from.clone())),
                Some(g) => inner.groups.lock().unwrap().is_member(&g, &from).then_some(ChatId::GroupChat(g)),
            };
            if let Some(chat) = chat {
                let pass = inner.nudge_in.lock().unwrap().entry(chat.clone()).or_default().try_pass(Instant::now());
                if pass {
                    let _ = inner.notify.send(NotifyEvent::Nudge { from: from.clone() });
                    out.push(Event::Nudge { chat, from });
                }
            }
        }
        Packet::Hello { .. } | Packet::ProfileUpdate(_) => {} // presence handles these
        Packet::Typing { group, typing: on } => typing::handle(inner, from, group, on, out),
        p @ (Packet::FileOffer { .. }
        | Packet::FileResponse { .. }
        | Packet::FileChunk { .. }
        | Packet::FileDone { .. }
        | Packet::FileCancel { .. }
        | Packet::FilePreview { .. }
        | Packet::FileQueued { .. }
        | Packet::FileGroup { .. }) => files::handle(inner, from, p, out).await,
        p @ (Packet::Call { .. } | Packet::CallKeys { .. } | Packet::CallVideoPort { .. } | Packet::KeyframeRequest { .. }) => calls::handle(inner, from, p, out).await,
        p @ (Packet::GroupCall { .. } | Packet::GroupCallKeys { .. } | Packet::GroupCallVideoPort { .. }) => group_calls::handle(inner, from, p, out).await,
    }
}

fn name_of(inner: &Inner, id: &UserId) -> String {
    inner.names.lock().unwrap().get(id).cloned().unwrap_or_else(|| id.0.clone())
}

/// Keep only an avatar that decodes within the limits, as a 64x64 WebP (see `avatar::accept_received`).
fn sanitize_avatar(p: &mut Profile) {
    let Some(bytes) = p.avatar.take() else { return };
    p.avatar = crate::avatar::accept_received(&bytes);
    if p.avatar.is_none() {
        crate::debuglog::warn(format!("avatar of {} refused ({} bytes)", p.id.0, bytes.len()));
    }
}

/// Save a peer's avatar into the avatar cache when it changed (errors are logged, never fatal).
/// Returns true when the cached avatar is now different.
fn cache_avatar(inner: &Inner, p: &Profile) -> bool {
    let (Some(dir), Some(bytes)) = (&inner.avatar_dir, &p.avatar) else { return false };
    match crate::avatar_cache::store_if_changed(dir, &p.id, p.shown_name(), bytes) {
        Ok(changed) => changed,
        Err(e) => {
            crate::debuglog::warn(format!("avatar cache failed: {e:#}"));
            false
        }
    }
}

/// A peer's profile arrived: remember its name, cache its avatar and, when the name or the avatar
/// differs from before, show the new ones on its saved lines.
fn peer_profile_seen(inner: &Inner, p: &Profile) {
    let old = inner.names.lock().unwrap().insert(p.id.clone(), p.shown_name().to_string());
    let avatar_changed = cache_avatar(inner, p);
    // a first sight (no old name) leaves the saved lines as they are, unless the avatar came with it
    if old.as_deref().is_some_and(|o| o != p.shown_name()) || avatar_changed {
        update_history_sender(inner, &p.id, p.shown_name(), p.avatar.as_deref().filter(|_| avatar_changed));
    }
    // the names of the saved files follow on a change and on a first sight (it may have changed while we were closed)
    if old.as_deref() != Some(p.shown_name()) {
        if let Some(history) = &inner.history {
            history.sync_file_names(&ChatId::Direct(p.id.clone()), p.shown_name());
        }
        sync_group_file_names(inner, &p.id, p.shown_name());
    }
}

/// Rewrite the shown days of the history for a sender whose name or avatar changed (errors are logged).
fn update_history_sender(inner: &Inner, id: &UserId, name: &str, avatar: Option<&[u8]>) {
    let Some(history) = &inner.history else { return };
    if let Err(e) = history.update_sender(id, name, avatar) {
        crate::debuglog::warn(format!("updating history failed: {e:#}"));
    }
}

/// For a group chat: tell the history its current name (which names the file) and return it.
/// `None` for a direct chat or a group we do not know.
fn register_group(inner: &Inner, history: &History, chat: &ChatId) -> Option<String> {
    let ChatId::GroupChat(g) = chat else { return None };
    let name = inner.groups.lock().unwrap().get(g)?.name;
    history.set_group_name(*g, &name);
    let host = inner.group_hosts.lock().unwrap().get(g).cloned();
    if let Some(host) = host {
        let host_name = if host == inner.my_id { inner.net.profile().shown_name().to_string() } else { name_of(inner, &host) };
        history.set_group_host(*g, &host_name);
    }
    Some(name)
}

/// The group chats hosted by `host`.
fn hosted_by(inner: &Inner, host: &UserId) -> Vec<Uuid> {
    inner.group_hosts.lock().unwrap().iter().filter(|(_, h)| *h == host).map(|(g, _)| *g).collect()
}

/// The group chats hosted by `host` have a new host name: rename their saved day files (errors are logged).
fn sync_group_file_names(inner: &Inner, host: &UserId, name: &str) {
    let Some(history) = &inner.history else { return };
    for g in hosted_by(inner, host) {
        history.sync_file_names(&ChatId::GroupChat(g), name);
    }
}

/// The page title of a chat's history: the peer's name, or the group's (`None` for a group we do not know).
fn history_title(inner: &Inner, history: &History, chat: &ChatId) -> Option<String> {
    match chat {
        ChatId::Direct(id) => Some(name_of(inner, id)),
        ChatId::GroupChat(_) => register_group(inner, history, chat),
    }
}

/// Append a message to its chat's history file (errors are logged, never fatal).
/// Group chats are saved too, in a file named after the group (`DDMMYY_group_<name>.html`).
fn save_history(inner: &Inner, msg: &Message, outgoing: bool) {
    let Some(history) = &inner.history else { return };
    let Some(title) = history_title(inner, history, &msg.chat) else { return };
    let sender = if outgoing { inner.net.profile().shown_name().to_string() } else { name_of(inner, &msg.from) };
    if let Err(e) = history.append(&msg.chat, &title, msg, &sender, outgoing) {
        crate::debuglog::warn(format!("saving history failed: {e:#}"));
    }
}

/// Try to send one pending message now. True if it went out (it stays queued until acked).
async fn deliver(inner: &Arc<Inner>, p: &Pending) -> bool {
    let packet = Packet::Text { id: p.id, group: p.group, text: p.text.clone() };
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

/// Re-send messages whose ack is overdue (covers messages lost in a connection hiccup).
async fn retry_loop(inner: Arc<Inner>, retry_after: Duration) {
    let mut tick = interval((retry_after / 2).max(Duration::from_millis(50)));
    loop {
        tick.tick().await;
        let due = inner.outbox.lock().unwrap().due(Instant::now(), retry_after);
        for p in due {
            if inner.net.is_connected(&p.to) {
                deliver(&inner, &p).await;
            }
        }
    }
}

/// Once a second: end calls nobody answered (the ring timeout must not wait for the retry interval).
async fn call_tick_loop(inner: Arc<Inner>) {
    let mut tick = interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        calls::tick(&inner).await;
    }
}

/// A dropped connection to a peer that is still announcing itself gets re-dialed.
fn redial_if_announced(inner: &Arc<Inner>, id: UserId) {
    let addrs = inner.discovered.lock().unwrap().get(&id).cloned();
    if let Some(addrs) = addrs {
        let net = inner.net.clone();
        let delay = REDIAL_DELAY + dial_delay(&inner.my_id, &id);
        tokio::spawn(async move {
            sleep(delay).await;
            if !net.is_connected(&id) {
                let _ = net.connect_any(&addrs).await;
            }
        });
    }
}

async fn discovery_loop(inner: Arc<Inner>, mut rx: mpsc::Receiver<DiscoveryEvent>) {
    while let Some(ev) = rx.recv().await {
        match ev {
            DiscoveryEvent::PeerFound(info) => {
                let addrs: Vec<SocketAddr> = info.addrs.iter().map(|ip| SocketAddr::new(*ip, info.tcp_port)).collect();
                inner.discovered.lock().unwrap().insert(info.id.clone(), addrs.clone());
                if !inner.net.is_connected(&info.id) {
                    let net = inner.net.clone();
                    let delay = dial_delay(&inner.my_id, &info.id);
                    tokio::spawn(async move {
                        sleep(delay).await;
                        if net.is_connected(&info.id) {
                            return;
                        }
                        if let Err(e) = net.connect_any(&addrs).await {
                            tracing::debug!("dial {addrs:?} failed: {e:#}");
                        }
                    });
                }
            }
            DiscoveryEvent::PeerLost(id) => {
                inner.discovered.lock().unwrap().remove(&id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    mod call_flow;
    mod group_call_flow;
    mod video_toggle;
    mod typing_flow;

    fn uid(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    fn profile(n: &str) -> Profile {
        Profile { id: uid(n), name: n.into(), avatar: None, status: Status::Online, role: None, display_name: String::new() }
    }

    async fn engine(n: &str, discovery: Option<DiscoveryConfig>) -> (Engine, mpsc::Receiver<Event>) {
        engine_h(n, discovery, None).await
    }

    async fn engine_h(
        n: &str,
        discovery: Option<DiscoveryConfig>,
        history: Option<History>,
    ) -> (Engine, mpsc::Receiver<Event>) {
        let identity = Identity::generate(uid(n)).unwrap();
        let mut cfg = EngineConfig::new(identity, profile(n), TrustStore::in_memory());
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.discovery = discovery;
        cfg.retry_after = Duration::from_millis(300);
        cfg.history = history;
        Engine::start(cfg).await.unwrap()
    }

    async fn next(rx: &mut mpsc::Receiver<Event>) -> Event {
        timeout(Duration::from_secs(3), rx.recv()).await.expect("timed out").expect("closed")
    }

    async fn next_non_presence(rx: &mut mpsc::Receiver<Event>) -> Event {
        loop {
            match next(rx).await {
                Event::Presence(_) | Event::MessageStatus { .. } => continue,
                e => return e,
            }
        }
    }

    /// Wait for a `MessageStatus` of `id` with state `want` (other statuses and presence are skipped).
    async fn expect_status(rx: &mut mpsc::Receiver<Event>, id: Uuid, want: Delivery) {
        loop {
            match next(rx).await {
                Event::MessageStatus { id: i, state, .. } if i == id && state == want => return,
                Event::MessageStatus { .. } | Event::Presence(_) => continue,
                e => panic!("unexpected {e:?}"),
            }
        }
    }

    async fn expect_online(rx: &mut mpsc::Receiver<Event>, who: &UserId) {
        loop {
            if let Event::Presence(PresenceEvent::Online(p)) = next(rx).await {
                assert_eq!(&p.id, who);
                return;
            }
        }
    }

    async fn linked_pair() -> ((Engine, mpsc::Receiver<Event>), (Engine, mpsc::Receiver<Event>)) {
        let (a, mut ra) = engine("amy", None).await;
        let (b, mut rb) = engine("bob", None).await;
        a.network().connect(b.network().local_addr()).await.unwrap();
        expect_online(&mut ra, &uid("bob")).await;
        expect_online(&mut rb, &uid("amy")).await;
        ((a, ra), (b, rb))
    }

    async fn next_note(rx: &mut broadcast::Receiver<NotifyEvent>) -> NotifyEvent {
        timeout(Duration::from_secs(3), rx.recv()).await.expect("timed out").expect("closed")
    }

    #[tokio::test]
    async fn notifications_fire_for_peer_online_and_messages() {
        let (a, mut ra) = engine("amy", None).await;
        let (b, mut rb) = engine("bob", None).await;
        let mut notes = b.notifications();
        a.network().connect(b.network().local_addr()).await.unwrap();
        expect_online(&mut ra, &uid("bob")).await;
        expect_online(&mut rb, &uid("amy")).await;
        assert_eq!(next_note(&mut notes).await, NotifyEvent::PeerOnline { peer: uid("amy") });

        // direct message, delivered twice: one notification
        let dup = Packet::Text { id: Uuid::new_v4(), group: None, text: "hi".into() };
        a.network().send(&uid("bob"), dup.clone()).await.unwrap();
        a.network().send(&uid("bob"), dup).await.unwrap();
        assert_eq!(next_note(&mut notes).await, NotifyEvent::MessageReceived { from: uid("amy") });

        // group message
        let g = a.create_group_chat("crew".into(), vec![uid("bob")]).await.unwrap();
        loop {
            if let Event::GroupChatCreated(_) = next(&mut rb).await {
                break;
            }
        }
        a.send_group_chat_text(g.id, "hello all".into()).await.unwrap();
        assert_eq!(next_note(&mut notes).await, NotifyEvent::GroupChatMessageReceived { group: g.id, from: uid("amy") });
        // nothing else (in particular no second MessageReceived from the duplicate)
        assert!(notes.try_recv().is_err());
    }

    #[tokio::test]
    async fn nudge_arrives_once_per_cooldown_with_notification() {
        let ((a, _ra), (b, mut rb)) = linked_pair().await;
        let mut notes = b.notifications();
        let chat = ChatId::Direct(uid("bob"));
        assert!(a.send_nudge(chat.clone()).await.unwrap());
        match next_non_presence(&mut rb).await {
            Event::Nudge { chat, from } => {
                assert_eq!(chat, ChatId::Direct(uid("amy")));
                assert_eq!(from, uid("amy"));
            }
            e => panic!("unexpected {e:?}"),
        }
        assert_eq!(next_note(&mut notes).await, NotifyEvent::Nudge { from: uid("amy") });
        // inside the cooldown: the sender refuses, and a raw second packet is ignored by the receiver
        assert!(!a.send_nudge(chat).await.unwrap());
        a.network().send(&uid("bob"), Packet::Nudge { group: None }).await.unwrap();
        expect_no_event(&mut rb).await;
    }

    #[tokio::test]
    async fn group_nudge_needs_membership() {
        let ((a, _ra), (_b, mut rb)) = linked_pair().await;
        // not a group we share: ignored
        a.network().send(&uid("bob"), Packet::Nudge { group: Some(Uuid::new_v4()) }).await.unwrap();
        expect_no_event(&mut rb).await;
        // a shared group: delivered with the group chat
        let g = a.create_group_chat("crew".into(), vec![uid("bob")]).await.unwrap();
        loop {
            if let Event::GroupChatCreated(_) = next(&mut rb).await {
                break;
            }
        }
        assert!(a.send_nudge(ChatId::GroupChat(g.id)).await.unwrap());
        assert!(matches!(next_non_presence(&mut rb).await, Event::Nudge { chat, .. } if chat == ChatId::GroupChat(g.id)));
    }

    #[tokio::test]
    async fn text_with_delivery_ack() {
        let ((a, mut ra), (_b, mut rb)) = linked_pair().await;
        let sent = a.send_text(&uid("bob"), "hello bob".into()).await.unwrap();
        assert_eq!(sent.chat, ChatId::Direct(uid("bob")));

        match next_non_presence(&mut rb).await {
            Event::Message(m) => {
                assert_eq!(m.id, sent.id);
                assert_eq!(m.from, uid("amy"));
                assert_eq!(m.chat, ChatId::Direct(uid("amy")));
                assert_eq!(m.text, "hello bob");
            }
            e => panic!("unexpected {e:?}"),
        }
        match next_non_presence(&mut ra).await {
            Event::Delivered { peer, id } => {
                assert_eq!(peer, uid("bob"));
                assert_eq!(id, sent.id);
            }
            e => panic!("unexpected {e:?}"),
        }
    }

    #[tokio::test]
    async fn offline_message_is_queued_then_delivered_on_connect() {
        let (a, mut ra) = engine("amy", None).await;
        let (b, mut rb) = engine("bob", None).await;
        let sent = a.send_text(&uid("bob"), "while you were out".into()).await.unwrap();
        assert_eq!(a.pending_for(&uid("bob")), 1);

        a.network().connect(b.network().local_addr()).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::Message(m) if m.id == sent.id && m.text == "while you were out"));
        assert!(matches!(next_non_presence(&mut ra).await, Event::Delivered { id, .. } if id == sent.id));
        assert_eq!(a.pending_total(), 0);
    }

    #[tokio::test]
    async fn duplicate_packets_show_once() {
        let ((a, _ra), (_b, mut rb)) = linked_pair().await;
        let dup = Packet::Text { id: Uuid::new_v4(), group: None, text: "once".into() };
        a.network().send(&uid("bob"), dup.clone()).await.unwrap();
        a.network().send(&uid("bob"), dup).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::Message(m) if m.text == "once"));
        expect_no_event(&mut rb).await;
    }

    #[tokio::test]
    async fn unacked_message_is_retried_until_acked() {
        use crate::net::NetEvent as N;
        let (a, mut ra) = engine("amy", None).await;
        // A bare network node that receives but never acks on its own.
        let ident = Identity::generate(uid("raw")).unwrap();
        let (raw, mut rraw) =
            Network::start(profile("raw"), &ident, TrustStore::in_memory(), "127.0.0.1:0".parse().unwrap())
                .await
                .unwrap();
        a.network().connect(raw.local_addr()).await.unwrap();
        let sent = a.send_text(&uid("raw"), "ping".into()).await.unwrap();

        let mut copies = 0;
        while copies < 2 {
            match timeout(Duration::from_secs(3), rraw.recv()).await.expect("no retry").expect("closed") {
                N::Packet { packet: Packet::Text { id, .. }, .. } if id == sent.id => copies += 1,
                _ => {}
            }
        }
        raw.send(&uid("amy"), Packet::Ack { id: sent.id }).await.unwrap();
        assert!(matches!(next_non_presence(&mut ra).await, Event::Delivered { id, .. } if id == sent.id));
        assert_eq!(a.pending_total(), 0);

        // acked -> no more retries
        while let Ok(Some(ev)) = timeout(Duration::from_millis(700), rraw.recv()).await {
            assert!(!matches!(ev, N::Packet { packet: Packet::Text { .. }, .. }), "retried after ack");
        }
    }

    #[tokio::test]
    async fn stealth_peer_hidden_but_messages_flow() {
        let ((a, mut ra), (b, mut rb)) = linked_pair().await;
        a.set_profile(Profile { status: Status::Stealth, ..a.profile() }).await.unwrap();
        loop {
            if let Event::Presence(PresenceEvent::Offline(id)) = next(&mut rb).await {
                assert_eq!(id, uid("amy"));
                break;
            }
        }
        assert!(b.visible_peers().is_empty());

        let sent = b.send_text(&uid("amy"), "still there?".into()).await.unwrap();
        assert!(matches!(next_non_presence(&mut ra).await, Event::Message(m) if m.text == "still there?"));
        assert!(matches!(next_non_presence(&mut rb).await, Event::Delivered { id, .. } if id == sent.id));
    }

    fn free_port() -> u16 {
        std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    fn disc(n: &str, port: u16, peer_port: u16) -> DiscoveryConfig {
        let mut d = DiscoveryConfig::new(uid(n), 0);
        d.port = port;
        d.targets = vec![SocketAddr::from(([127, 0, 0, 1], peer_port))];
        d.announce_interval = Duration::from_millis(100);
        d
    }

    #[tokio::test]
    async fn discovery_auto_connects_peers() {
        let (pa, pb) = (free_port(), free_port());
        let (a, mut ra) = engine("amy", Some(disc("amy", pa, pb))).await;
        let (_b, mut rb) = engine("bob", Some(disc("bob", pb, pa))).await;
        expect_online(&mut ra, &uid("bob")).await;
        expect_online(&mut rb, &uid("amy")).await;
        assert_eq!(a.visible_peers().len(), 1);

        a.send_text(&uid("bob"), "found you".into()).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::Message(m) if m.text == "found you"));
    }

    // ---------- group tests ----------

    async fn trio() -> [(Engine, mpsc::Receiver<Event>); 3] {
        let (a, mut ra) = engine("amy", None).await;
        let (b, mut rb) = engine("bob", None).await;
        let (c, mut rc) = engine("cy", None).await;
        a.network().connect(b.network().local_addr()).await.unwrap();
        a.network().connect(c.network().local_addr()).await.unwrap();
        b.network().connect(c.network().local_addr()).await.unwrap();
        // wait until everyone sees two peers online
        for (rx, n) in [(&mut ra, 2), (&mut rb, 2), (&mut rc, 2)] {
            let mut seen = 0;
            while seen < n {
                if let Event::Presence(PresenceEvent::Online(_)) = next(rx).await {
                    seen += 1;
                }
            }
        }
        [(a, ra), (b, rb), (c, rc)]
    }

    async fn expect_message(rx: &mut mpsc::Receiver<Event>, chat: &ChatId, text: &str, from: &UserId) {
        match next_non_presence(rx).await {
            Event::Message(m) => {
                assert_eq!(&m.chat, chat);
                assert_eq!(m.text, text);
                assert_eq!(&m.from, from);
            }
            e => panic!("unexpected {e:?}"),
        }
    }

    async fn expect_no_event(rx: &mut mpsc::Receiver<Event>) {
        loop {
            match timeout(Duration::from_millis(300), rx.recv()).await {
                Err(_) => return,
                Ok(Some(Event::Presence(_) | Event::MessageStatus { .. })) => continue,
                Ok(e) => panic!("unexpected {e:?}"),
            }
        }
    }

    #[tokio::test]
    async fn group_create_message_and_leave() {
        let [(a, mut ra), (b, mut rb), (c, mut rc)] = trio().await;
        let g = a.create_group_chat("Family".into(), vec![uid("bob"), uid("cy")]).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(x) if x == g));
        assert!(matches!(next_non_presence(&mut rc).await, Event::GroupChatCreated(x) if x.id == g.id));
        assert_eq!(b.group_chats().len(), 1);

        // fan-out: both others get it and both ack
        let chat = ChatId::GroupChat(g.id);
        let sent = a.send_group_chat_text(g.id, "dinner at 7".into()).await.unwrap();
        assert!(sent.missed.is_empty());
        expect_message(&mut rb, &chat, "dinner at 7", &uid("amy")).await;
        expect_message(&mut rc, &chat, "dinner at 7", &uid("amy")).await;
        // no per-member Delivered for groups: one `Received` once everybody acked
        expect_status(&mut ra, sent.message.id, Delivery::Received).await;

        // a member replies; the third member sees it too
        b.send_group_chat_text(g.id, "ok!".into()).await.unwrap();
        expect_message(&mut ra, &chat, "ok!", &uid("bob")).await;
        expect_message(&mut rc, &chat, "ok!", &uid("bob")).await;

        // cy leaves: others see the update, and no longer send to cy
        c.leave_group_chat(g.id).await.unwrap();
        assert!(c.group_chats().is_empty());
        for rx in [&mut ra, &mut rb] {
            loop {
                if let Event::GroupChatUpdated(x) = next_non_presence(rx).await {
                    assert_eq!(x.members, vec![uid("amy"), uid("bob")]);
                    break;
                }
            }
        }
        let sent = a.send_group_chat_text(g.id, "just us".into()).await.unwrap();
        expect_message(&mut rb, &chat, "just us", &uid("amy")).await;
        // bob's ack completes it at amy, then cy must have seen nothing
        expect_status(&mut ra, sent.message.id, Delivery::Received).await;
        expect_no_event(&mut rc).await;
    }

    #[tokio::test]
    async fn group_text_from_non_member_is_dropped() {
        let [(a, ra), (b, mut rb), (c, _rc)] = trio().await;
        let g = a.create_group_chat("Pair".into(), vec![uid("bob")]).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(_)));

        // cy fakes a group packet for a group it is not in
        c.network()
            .send(&uid("bob"), Packet::Text { id: Uuid::new_v4(), group: Some(g.id), text: "hi".into() })
            .await
            .unwrap();
        expect_no_event(&mut rb).await;
        drop((a, b, ra));
    }

    #[tokio::test]
    async fn offline_member_never_gets_missed_group_messages() {
        let (a, _ra) = engine("amy", None).await;
        let (b, mut rb) = engine("bob", None).await;
        let g = a.create_group_chat("Late".into(), vec![uid("bob")]).await.unwrap();
        let sent = a.send_group_chat_text(g.id, "anyone?".into()).await.unwrap();
        assert_eq!(sent.missed, vec![uid("bob")]);

        a.network().connect(b.network().local_addr()).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(x) if x.id == g.id));
        // the message sent while bob was offline is gone; only new ones arrive
        a.send_group_chat_text(g.id, "now?".into()).await.unwrap();
        expect_message(&mut rb, &ChatId::GroupChat(g.id), "now?", &uid("amy")).await;
    }

    #[tokio::test]
    async fn group_member_disconnect_is_reported_and_messages_are_not_queued() {
        let [(a, mut ra), (b, mut rb), (_c, mut rc)] = trio().await;
        let g = a.create_group_chat("Trip".into(), vec![uid("bob"), uid("cy")]).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(_)));
        assert!(matches!(next_non_presence(&mut rc).await, Event::GroupChatCreated(_)));

        b.shutdown().await;
        // bob going offline removes him from the group chat for everybody (a "left" event may be
        // skipped when the other member's update arrives first)
        for rx in [&mut ra, &mut rc] {
            loop {
                if let Event::GroupChatUpdated(x) = next_non_presence(rx).await {
                    assert_eq!(x.members, vec![uid("amy"), uid("cy")]);
                    break;
                }
            }
        }
        assert_eq!(a.group_chats()[0].members, vec![uid("amy"), uid("cy")]);

        let sent = a.send_group_chat_text(g.id, "still there?".into()).await.unwrap();
        assert!(sent.missed.is_empty());
        assert_eq!(a.pending_total(), 0);
        expect_message(&mut rc, &ChatId::GroupChat(g.id), "still there?", &uid("amy")).await;
    }

    #[tokio::test]
    async fn group_member_connect_is_reported_and_misses_old_messages() {
        let (a, mut ra) = engine("amy", None).await;
        let (b, mut rb) = engine("bob", None).await;
        let g = a.create_group_chat("Late".into(), vec![uid("bob")]).await.unwrap();
        a.send_group_chat_text(g.id, "before".into()).await.unwrap();

        a.network().connect(b.network().local_addr()).await.unwrap();
        loop {
            match next_non_presence(&mut ra).await {
                Event::GroupChatMemberJoined { group, member } => {
                    assert_eq!((group, member), (g.id, uid("bob")));
                    break;
                }
                e => panic!("unexpected {e:?}"),
            }
        }
        assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(x) if x.id == g.id));
        a.send_group_chat_text(g.id, "after".into()).await.unwrap();
        expect_message(&mut rb, &ChatId::GroupChat(g.id), "after", &uid("amy")).await;
    }

    #[tokio::test]
    async fn direct_status_goes_sent_then_received() {
        let ((a, mut ra), (_b, _rb)) = linked_pair().await;
        let sent = a.send_text(&uid("bob"), "hi".into()).await.unwrap();
        expect_status(&mut ra, sent.id, Delivery::Sent).await;
        expect_status(&mut ra, sent.id, Delivery::Received).await;
    }

    #[tokio::test]
    async fn offline_direct_status_is_unknown_until_it_goes_out() {
        let (a, mut ra) = engine("amy", None).await;
        let (b, _rb) = engine("bob", None).await;
        let sent = a.send_text(&uid("bob"), "later".into()).await.unwrap();
        expect_status(&mut ra, sent.id, Delivery::Unknown).await;
        a.network().connect(b.network().local_addr()).await.unwrap();
        expect_status(&mut ra, sent.id, Delivery::Sent).await;
        expect_status(&mut ra, sent.id, Delivery::Received).await;
    }

    #[tokio::test]
    async fn group_status_sent_then_received_after_all_acks() {
        let [(a, mut ra), (_b, mut rb), (_c, mut rc)] = trio().await;
        let g = a.create_group_chat("Trip".into(), vec![uid("bob"), uid("cy")]).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(_)));
        assert!(matches!(next_non_presence(&mut rc).await, Event::GroupChatCreated(_)));
        let sent = a.send_group_chat_text(g.id, "hi".into()).await.unwrap();
        expect_status(&mut ra, sent.message.id, Delivery::Sent).await;
        expect_status(&mut ra, sent.message.id, Delivery::Received).await;
    }

    #[tokio::test]
    async fn group_status_fails_when_nobody_is_reachable() {
        let (a, mut ra) = engine("amy", None).await;
        let g = a.create_group_chat("Solo".into(), vec![uid("bob")]).await.unwrap();
        let sent = a.send_group_chat_text(g.id, "x".into()).await.unwrap();
        assert_eq!(sent.missed, vec![uid("bob")]);
        expect_status(&mut ra, sent.message.id, Delivery::Failed).await;
    }

    // ---------- history tests ----------

    fn temp_history() -> History {
        History::new(std::env::temp_dir().join(format!("lancer-eng-hist-{}", Uuid::new_v4())))
    }

    async fn linked_pair_h(
        ha: Option<History>,
        hb: Option<History>,
    ) -> ((Engine, mpsc::Receiver<Event>), (Engine, mpsc::Receiver<Event>)) {
        let (a, mut ra) = engine_h("amy", None, ha).await;
        let (b, mut rb) = engine_h("bob", None, hb).await;
        a.network().connect(b.network().local_addr()).await.unwrap();
        expect_online(&mut ra, &uid("bob")).await;
        expect_online(&mut rb, &uid("amy")).await;
        ((a, ra), (b, rb))
    }

    #[tokio::test]
    async fn direct_messages_are_saved_on_both_sides() {
        let (ha, hb) = (temp_history(), temp_history());
        let ((a, mut ra), (b, mut rb)) = linked_pair_h(Some(ha.clone()), Some(hb.clone())).await;

        let sent = a.send_text(&uid("bob"), "hi bob <3".into()).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::Message(_)));
        assert!(matches!(next_non_presence(&mut ra).await, Event::Delivered { .. }));
        b.send_text(&uid("amy"), "hi amy".into()).await.unwrap();
        assert!(matches!(next_non_presence(&mut ra).await, Event::Message(_)));
        assert!(matches!(next_non_presence(&mut rb).await, Event::Delivered { .. }));

        let at_a = a.load_history(&ChatId::Direct(uid("bob")), None).unwrap();
        assert_eq!(at_a.len(), 2);
        assert_eq!((at_a[0].id, at_a[0].outgoing, at_a[0].sender.as_str()), (sent.id, true, "amy"));
        assert_eq!(at_a[0].text, "hi bob <3");
        assert_eq!((at_a[1].outgoing, at_a[1].sender.as_str(), at_a[1].text.as_str()), (false, "bob", "hi amy"));
        let html = std::fs::read_to_string(ha.path_for(&ChatId::Direct(uid("bob")))).unwrap();
        assert!(html.contains("<title>bob</title>"));

        let at_b = b.load_history(&ChatId::Direct(uid("amy")), None).unwrap();
        assert_eq!(at_b.len(), 2);
        assert_eq!((at_b[0].outgoing, at_b[0].sender.as_str()), (false, "amy"));

        // a duplicate packet is neither shown nor saved twice
        let dup = Packet::Text { id: Uuid::new_v4(), group: None, text: "dup".into() };
        for _ in 0..2 {
            a.network().send(&uid("bob"), dup.clone()).await.unwrap();
        }
        assert!(matches!(next_non_presence(&mut rb).await, Event::Message(_)));
        expect_no_event(&mut rb).await;
        assert_eq!(b.load_history(&ChatId::Direct(uid("amy")), None).unwrap().len(), 3);

        std::fs::remove_dir_all(ha.dir()).ok();
        std::fs::remove_dir_all(hb.dir()).ok();
    }

    #[tokio::test]
    async fn group_messages_are_saved_under_the_host_the_number_and_the_id() {
        let ha = temp_history();
        let ((a, mut ra), (b, mut rb)) = linked_pair_h(Some(ha.clone()), None).await;
        let name = a.next_group_chat_name();
        assert_eq!(name, "amy's Group Chat 1");
        let g = a.create_group_chat(name, vec![uid("bob")]).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(_)));

        a.send_group_chat_text(g.id, "chapter 3?".into()).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::Message(_)));
        b.send_group_chat_text(g.id, "yes".into()).await.unwrap();
        loop {
            if let Event::Message(_) = next_non_presence(&mut ra).await {
                break;
            }
        }

        let chat = ChatId::GroupChat(g.id);
        let saved = a.load_history(&chat, None).unwrap();
        assert_eq!(saved.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["chapter 3?", "yes"]);
        let today = chrono::Local::now().date_naive().format("%Y-%m-%d");
        let file = ha.path_for(&chat);
        assert_eq!(file.file_name().unwrap().to_str().unwrap(), format!("amy_Grp1_{today}_{}.html", crate::file_names::group_id(&g.id)));
        assert!(file.exists());

        // the next group chat of the day gets the next number, in its name and in its file
        let name2 = a.next_group_chat_name();
        assert_eq!(name2, "amy's Group Chat 2");
        let g2 = a.create_group_chat(name2, vec![uid("bob")]).await.unwrap();
        loop {
            if let Event::GroupChatCreated(_) = next_non_presence(&mut rb).await {
                break;
            }
        }
        a.send_group_chat_text(g2.id, "second".into()).await.unwrap();
        loop {
            if let Event::Message(_) = next_non_presence(&mut rb).await {
                break;
            }
        }
        let second = ha.path_for(&ChatId::GroupChat(g2.id));
        assert_eq!(second.file_name().unwrap().to_str().unwrap(), format!("amy_Grp2_{today}_{}.html", crate::file_names::group_id(&g2.id)));
        assert!(second.exists());
        std::fs::remove_dir_all(ha.dir()).ok();
    }

    /// Poll `f` for up to 2 s (the engines work in the background).
    async fn wait_until(what: &str, f: impl Fn() -> bool) {
        for _ in 0..40 {
            if f() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    fn file_name_of(h: &History, chat: &ChatId) -> String {
        h.path_for(chat).file_name().unwrap().to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn a_renamed_peer_gets_its_chat_file_renamed() {
        let (ha, hb) = (temp_history(), temp_history());
        let ((a, mut ra), (b, mut rb)) = linked_pair_h(Some(ha.clone()), Some(hb.clone())).await;
        let today = chrono::Local::now().date_naive().format("%Y-%m-%d");
        let chat = ChatId::Direct(uid("bob"));

        a.send_text(&uid("bob"), "hi bob".into()).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::Message(_)));
        assert!(matches!(next_non_presence(&mut ra).await, Event::Delivered { .. }));
        assert_eq!(file_name_of(&ha, &chat), format!("bob_{today}_bob.html"));

        b.set_profile(Profile { display_name: "Robert".into(), ..b.profile() }).await.unwrap();
        let want = format!("Robert_{today}_bob.html");
        wait_until("the file follows the new name", || file_name_of(&ha, &chat) == want).await;
        let html = std::fs::read_to_string(ha.path_for(&chat)).unwrap();
        assert!(html.contains("<title>Robert</title>"));
        assert_eq!(a.load_history(&chat, None).unwrap().len(), 1, "still found by the ID");
        std::fs::remove_dir_all(ha.dir()).ok();
        std::fs::remove_dir_all(hb.dir()).ok();
    }

    #[tokio::test]
    async fn group_chat_files_follow_the_hosts_new_name_on_both_sides() {
        let (ha, hb) = (temp_history(), temp_history());
        let ((a, mut ra), (b, mut rb)) = linked_pair_h(Some(ha.clone()), Some(hb.clone())).await;
        let today = chrono::Local::now().date_naive().format("%Y-%m-%d");

        let g = a.create_group_chat(a.next_group_chat_name(), vec![uid("bob")]).await.unwrap();
        loop {
            if let Event::GroupChatCreated(_) = next_non_presence(&mut rb).await {
                break;
            }
        }
        a.send_group_chat_text(g.id, "hello".into()).await.unwrap();
        loop {
            if let Event::Message(_) = next_non_presence(&mut rb).await {
                break;
            }
        }
        let chat = ChatId::GroupChat(g.id);
        let id = crate::file_names::group_id(&g.id);
        assert_eq!(file_name_of(&ha, &chat), format!("amy_Grp1_{today}_{id}.html"));
        wait_until("the member saved it too", || file_name_of(&hb, &chat) == format!("amy_Grp1_{today}_{id}.html")).await;

        a.set_profile(Profile { display_name: "Amelia".into(), ..a.profile() }).await.unwrap();
        let want = format!("Amelia_Grp1_{today}_{id}.html");
        wait_until("the host's own file follows", || file_name_of(&ha, &chat) == want).await;
        wait_until("the member's file follows", || file_name_of(&hb, &chat) == want).await;
        assert_eq!(a.next_group_chat_name(), "Amelia's Group Chat 2", "the renamed file still counts");
        assert_eq!(b.load_history(&chat, None).unwrap().len(), 1);
        let _ = &mut ra;
        std::fs::remove_dir_all(ha.dir()).ok();
        std::fs::remove_dir_all(hb.dir()).ok();
    }

    #[tokio::test]
    async fn group_chat_numbers_count_the_live_group_chats_without_a_history() {
        let ((a, _ra), (_b, _rb)) = linked_pair_h(None, None).await;
        assert_eq!(a.next_group_chat_name(), "amy's Group Chat 1");
        a.create_group_chat(a.next_group_chat_name(), vec![uid("bob")]).await.unwrap();
        assert_eq!(a.next_group_chat_name(), "amy's Group Chat 2");
        a.create_group_chat(a.next_group_chat_name(), vec![uid("bob")]).await.unwrap();
        assert_eq!(a.next_group_chat_name(), "amy's Group Chat 3");
    }

    #[tokio::test]
    async fn history_can_be_disabled() {
        let ((a, mut ra), (_b, mut rb)) = linked_pair_h(None, None).await;
        a.send_text(&uid("bob"), "not saved".into()).await.unwrap();
        assert!(matches!(next_non_presence(&mut rb).await, Event::Message(_)));
        assert!(matches!(next_non_presence(&mut ra).await, Event::Delivered { .. }));
        assert!(a.load_history(&ChatId::Direct(uid("bob")), None).unwrap().is_empty());
    }

    // ---------- file transfer ----------

    async fn engine_cfg(n: &str, tweak: impl FnOnce(&mut EngineConfig)) -> (Engine, mpsc::Receiver<Event>) {
        let identity = Identity::generate(uid(n)).unwrap();
        let mut cfg = EngineConfig::new(identity, profile(n), TrustStore::in_memory());
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.discovery = None;
        tweak(&mut cfg);
        Engine::start(cfg).await.unwrap()
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lancer-files-{tag}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    async fn file_pair(
        download_dir: PathBuf,
        max: u64,
    ) -> ((Engine, mpsc::Receiver<Event>), (Engine, mpsc::Receiver<Event>)) {
        let (a, mut ra) = engine("amy", None).await;
        let (b, mut rb) = engine_cfg("bob", |c| {
            c.download_dir = download_dir;
            c.max_file_size = max;
        })
        .await;
        a.network().connect(b.network().local_addr()).await.unwrap();
        expect_online(&mut ra, &uid("bob")).await;
        expect_online(&mut rb, &uid("amy")).await;
        ((a, ra), (b, rb))
    }

    /// Collect progress values until the transfer ends; returns them with the final event.
    async fn until_file_end(rx: &mut mpsc::Receiver<Event>) -> (Vec<u64>, Event) {
        let mut done = Vec::new();
        loop {
            match next_non_presence(rx).await {
                Event::FileProgress { done: d, .. } => done.push(d),
                e => return (done, e),
            }
        }
    }

    #[tokio::test]
    async fn file_goes_from_amy_to_bob_intact() {
        let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
        let ((a, mut ra), (b, mut rb)) = file_pair(dl.clone(), crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
        let bytes: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let src = src_dir.join("report.bin");
        std::fs::write(&src, &bytes).unwrap();
        let mut notes = b.notifications();

        let id = a.send_file(&uid("bob"), &src).await.unwrap();
        let Event::FileOffered { from, id: offered, name, size } = next_non_presence(&mut rb).await else {
            panic!("expected an offer")
        };
        assert_eq!((from, offered, name.as_str(), size), (uid("amy"), id, "report.bin", 300_000));
        assert_eq!(next_note(&mut notes).await, NotifyEvent::FileOffer { from: uid("amy") });

        let dest = b.accept_file(&uid("amy"), id).await.unwrap();
        assert_eq!(dest, dl.join("report.bin"));
        let (progress, end) = until_file_end(&mut rb).await;
        let Event::FileCompleted { peer, incoming, path, .. } = end else { panic!("expected completion, got {end:?}") };
        assert_eq!((peer, incoming, path.as_path()), (uid("amy"), true, dest.as_path()));
        assert!(progress.windows(2).all(|w| w[0] < w[1]), "progress only goes forward");
        assert!(progress.len() <= 100, "at most one event per percent, got {}", progress.len());
        assert_eq!(std::fs::read(&dest).unwrap(), bytes);
        assert!(!dl.join("report.bin.part").exists());
        assert_eq!(next_note(&mut notes).await, NotifyEvent::FileComplete { peer: uid("amy") });

        let (_, end) = until_file_end(&mut ra).await;
        assert!(matches!(end, Event::FileCompleted { incoming: false, .. }), "sender is told too: {end:?}");

        // a second file with the same name does not overwrite the first
        let id2 = a.send_file(&uid("bob"), &src).await.unwrap();
        let _ = next_non_presence(&mut rb).await;
        let dest2 = b.accept_file(&uid("amy"), id2).await.unwrap();
        assert_eq!(dest2, dl.join("report (1).bin"));
        let (_, end) = until_file_end(&mut rb).await;
        assert!(matches!(end, Event::FileCompleted { .. }));
        assert_eq!(std::fs::read(&dest2).unwrap(), bytes);
    }

    #[tokio::test]
    async fn empty_file_transfers() {
        let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
        let ((a, _ra), (b, mut rb)) = file_pair(dl.clone(), crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
        let src = src_dir.join("empty.txt");
        std::fs::write(&src, b"").unwrap();
        let id = a.send_file(&uid("bob"), &src).await.unwrap();
        let _ = next_non_presence(&mut rb).await;
        let dest = b.accept_file(&uid("amy"), id).await.unwrap();
        let (_, end) = until_file_end(&mut rb).await;
        assert!(matches!(end, Event::FileCompleted { .. }), "{end:?}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"");
    }

    #[tokio::test]
    async fn rejected_offer_creates_nothing() {
        let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
        let ((a, mut ra), (b, mut rb)) = file_pair(dl.clone(), crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
        let src = src_dir.join("secret.txt");
        std::fs::write(&src, b"no thanks").unwrap();
        let id = a.send_file(&uid("bob"), &src).await.unwrap();
        let _ = next_non_presence(&mut rb).await;
        b.reject_file(&uid("amy"), id).await.unwrap();
        assert!(matches!(next_non_presence(&mut ra).await, Event::FileRejected { id: i, .. } if i == id));
        assert!(std::fs::read_dir(&dl).map(|mut d| d.next().is_none()).unwrap_or(true));
        assert!(b.accept_file(&uid("amy"), id).await.is_err(), "offer is gone after rejecting");
    }

    #[tokio::test]
    async fn oversize_offer_is_declined_automatically() {
        let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
        let ((a, mut ra), (_b, mut rb)) = file_pair(dl, 100).await;
        let src = src_dir.join("big.bin");
        std::fs::write(&src, vec![1u8; 1000]).unwrap();
        let id = a.send_file(&uid("bob"), &src).await.unwrap();
        assert!(matches!(next_non_presence(&mut ra).await, Event::FileRejected { id: i, .. } if i == id));
        assert!(timeout(Duration::from_millis(200), rb.recv()).await.is_err(), "bob is not even asked");
    }

    #[tokio::test]
    async fn sending_to_nobody_or_a_directory_fails() {
        let src_dir = tmp_dir("src");
        let (a, _ra) = engine("amy", None).await;
        let f = src_dir.join("x.txt");
        std::fs::write(&f, b"x").unwrap();
        assert!(a.send_file(&uid("ghost"), &f).await.is_err(), "not connected");
        let ((a, _ra), (_b, _rb)) = file_pair(tmp_dir("dl"), 1 << 20).await;
        assert!(a.send_file(&uid("bob"), &src_dir).await.is_err(), "directories are not files");
        assert!(a.send_file(&uid("bob"), &src_dir.join("missing")).await.is_err());
    }

    #[tokio::test]
    async fn receiver_cancel_removes_the_partial_file() {
        let dl = tmp_dir("dl");
        let ((a, _ra), (b, mut rb)) = file_pair(dl.clone(), crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
        // Hand-driven sender so the cancel lands mid-transfer deterministically.
        let id = Uuid::new_v4();
        let data = vec![5u8; 1000];
        a.network()
            .send(&uid("bob"), Packet::FileOffer { id, name: "half.bin".into(), size: 2000, sha256: [0; 32] })
            .await
            .unwrap();
        let _ = next_non_presence(&mut rb).await;
        b.accept_file(&uid("amy"), id).await.unwrap();
        a.network().send(&uid("bob"), Packet::FileChunk { id, seq: 0, data: data.clone() }).await.unwrap();
        let Event::FileProgress { done, total, .. } = next_non_presence(&mut rb).await else { panic!() };
        assert_eq!((done, total), (1000, 2000));
        assert!(dl.join("half.bin.part").exists());

        b.cancel_file(&uid("amy"), id).await.unwrap();
        let Event::FileFailed { reason, incoming, .. } = next_non_presence(&mut rb).await else { panic!() };
        assert_eq!((reason.as_str(), incoming), ("cancelled", true));
        assert!(!dl.join("half.bin.part").exists() && !dl.join("half.bin").exists());

        // late chunks for a cancelled transfer are ignored
        a.network().send(&uid("bob"), Packet::FileChunk { id, seq: 1, data }).await.unwrap();
        assert!(timeout(Duration::from_millis(200), rb.recv()).await.is_err());
        assert!(b.cancel_file(&uid("amy"), id).await.is_err());
    }

    #[tokio::test]
    async fn wrong_checksum_leaves_no_file() {
        let dl = tmp_dir("dl");
        let ((a, _ra), (b, mut rb)) = file_pair(dl.clone(), crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
        let id = Uuid::new_v4();
        let data = vec![9u8; 1000];
        let lie = crate::transfer::sha256(b"something else");
        a.network().send(&uid("bob"), Packet::FileOffer { id, name: "bad.bin".into(), size: 1000, sha256: lie }).await.unwrap();
        let _ = next_non_presence(&mut rb).await;
        b.accept_file(&uid("amy"), id).await.unwrap();
        a.network().send(&uid("bob"), Packet::FileChunk { id, seq: 0, data }).await.unwrap();
        a.network().send(&uid("bob"), Packet::FileDone { id }).await.unwrap();
        let (_, end) = until_file_end(&mut rb).await;
        let Event::FileFailed { reason, .. } = end else { panic!("expected failure, got {end:?}") };
        assert_eq!(reason, "checksum mismatch");
        assert!(std::fs::read_dir(&dl).unwrap().next().is_none(), "neither .part nor final file remains");
    }

    #[tokio::test]
    async fn losing_the_connection_fails_the_transfer() {
        let src_dir = tmp_dir("src");
        let ((a, mut ra), (b, mut rb)) = file_pair(tmp_dir("dl"), crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
        let src = src_dir.join("x.bin");
        std::fs::write(&src, vec![3u8; 5000]).unwrap();
        let id = a.send_file(&uid("bob"), &src).await.unwrap();
        let _ = next_non_presence(&mut rb).await; // offered, not answered
        b.shutdown().await;
        let end = loop {
            match next_non_presence(&mut ra).await {
                e @ Event::FileFailed { .. } => break e,
                _ => continue,
            }
        };
        let Event::FileFailed { id: failed, incoming, reason, .. } = end else { unreachable!() };
        assert_eq!((failed, incoming, reason.as_str()), (id, false, "connection lost"));
    }
}

#[cfg(test)]
mod avatar_tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};

    fn profile(avatar: Option<Vec<u8>>) -> Profile {
        Profile { id: UserId("amy@t".into()), name: "amy".into(), avatar, status: Status::Online, role: None, display_name: String::new() }
    }

    fn png(side: u32) -> Vec<u8> {
        let mut out = Vec::new();
        RgbaImage::from_pixel(side, side, Rgba([1, 2, 3, 255])).write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn no_avatar_stays_none() {
        let mut p = profile(None);
        sanitize_avatar(&mut p);
        assert_eq!(p.avatar, None);
    }

    #[test]
    fn a_big_png_becomes_a_64_webp_and_a_64_webp_is_kept() {
        let mut p = profile(Some(png(128)));
        sanitize_avatar(&mut p);
        let webp = p.avatar.clone().expect("converted");
        assert_eq!(image::guess_format(&webp).unwrap(), ImageFormat::WebP);
        assert_eq!(image::load_from_memory(&webp).unwrap().width(), 64);
        sanitize_avatar(&mut p);
        assert_eq!(p.avatar, Some(webp), "already a 64x64 WebP: unchanged");
    }

    #[test]
    fn garbage_is_dropped() {
        let mut p = profile(Some(vec![0xde, 0xad, 0xbe, 0xef]));
        sanitize_avatar(&mut p);
        assert_eq!(p.avatar, None);
    }
}
