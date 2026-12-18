//! Group call glue for the engine: runs the `GroupCallMachine` actions (signals, events), routes
//! `Packet::GroupCall` / `GroupCallKeys` and runs the audio: one UDP socket + `GroupVoice` per call.
//! For each pair the smaller `UserId` (the link's initiator) sends `GroupCallKeys { secret: Some }`
//! with its port; the other side answers with its own port and `None`; both then `add_link` with
//! `VoiceKeys::derive(secret, is_initiator)`. Without audio handles (`Engine::set_audio`) a group
//! call only signals.

use tokio::net::UdpSocket;

use super::*;
use crate::{
    audio::{
        crypto::{new_secret, VoiceKeys, SECRET_LEN},
        group_voice::GroupVoice,
    },
    call::CallState,
    call_event::CallEvent,
    group_call::GroupCallAction,
    video::{group::GroupVideo, session::VideoKeys, slot::FrameSlot},
};

/// Audio side of the current group call (the call itself lives in `GroupCallMachine`).
#[derive(Default)]
pub(super) struct GroupRt {
    voice: Option<GroupVoice>,
    /// Secrets of links we initiated, until the other side answers.
    pending: HashMap<UserId, [u8; SECRET_LEN]>,
    /// UDP address of each linked peer (to remove the link again).
    addrs: HashMap<UserId, SocketAddr>,
    muted: bool,
    deafened: bool,
    /// A mic test is running: silent in the group call whatever `muted` says.
    testing: bool,
    /// Push to talk with the key up: silent too.
    gated: bool,
    /// Voice activity threshold (`None` = send always).
    vad: Option<f32>,
    /// Group video (needs the audio link secrets, so it only runs when the voice runs).
    video: Option<GroupVideo>,
    /// Our camera feed of the call (written by `group_video_feed`'s users).
    out_slot: Option<FrameSlot>,
    /// Pictures of each remote participant.
    incoming: HashMap<UserId, FrameSlot>,
    /// For the chat log: when we joined, everybody who took part (us first), and who is in the call now.
    started_at: Option<Instant>,
    seen: Vec<UserId>,
    present: Vec<UserId>,
    /// Per peer: link secret and whether we are the caller side; kept while the video link is set up.
    secrets: HashMap<UserId, ([u8; SECRET_LEN], bool)>,
    /// Our video socket for a peer and the peer's video port; the link starts when both are known.
    vsock: HashMap<UserId, UdpSocket>,
    vport: HashMap<UserId, u16>,
    /// Who is in the calls of other group chats (we are not in them).
    board: crate::call_board::CallBoard,
}

impl std::fmt::Debug for GroupRt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GroupRt")
    }
}

impl GroupRt {
    /// Back to idle after our call ends. The board of the OTHER group chats' calls stays: they go on.
    fn reset(&mut self) {
        let board = std::mem::take(&mut self.board);
        *self = GroupRt { board, ..GroupRt::default() };
    }
}

impl Engine {
    /// Join (or start) the group call of `group`: tells every connected member. Fails if the group is
    /// unknown, or we are already in a call.
    pub async fn join_group_call(&self, group: Uuid) -> Result<()> {
        let inner = &self.inner;
        let grp = inner.groups.lock().unwrap().get(&group).context("unknown group chat")?;
        anyhow::ensure!(matches!(inner.call_machine.lock().unwrap().state(), CallState::Idle), "already in a call");
        let online: Vec<UserId> = grp.members.into_iter().filter(|m| *m != inner.my_id && inner.net.is_connected(m)).collect();
        let actions = inner
            .group_call
            .lock()
            .unwrap()
            .join(group, &online)
            .map_err(|_| anyhow::anyhow!("already in a group call"))?;
        let mut out = Vec::new();
        run_actions(inner, actions, &mut out).await;
        flush(inner, out).await;
        Ok(())
    }

    /// Leave the group call (no-op when not in one).
    pub async fn leave_group_call(&self) {
        // the others may go on talking: remember them, so the group chat shows its ongoing call
        let (group, rest) = {
            let machine = self.inner.group_call.lock().unwrap();
            let rest: Vec<UserId> = machine.plan().map(|p| p.participants().iter().filter(|u| **u != self.inner.my_id).cloned().collect()).unwrap_or_default();
            (machine.group(), rest)
        };
        // the machine tells the people in the call; the other members must hear it too (their ribbon and chat line)
        let bystanders: Vec<UserId> = group
            .and_then(|g| self.inner.groups.lock().unwrap().get(&g))
            .map(|grp| bystanders(&grp.members, &self.inner.my_id, &rest, |m| self.inner.net.is_connected(m)))
            .unwrap_or_default();
        let actions = self.inner.group_call.lock().unwrap().leave();
        let mut out = Vec::new();
        run_actions(&self.inner, actions, &mut out).await;
        if let Some(group) = group {
            for to in bystanders {
                let _ = self.inner.net.send(&to, Packet::GroupCall { group, signal: crate::protocol::GroupCallSignal::Leave }).await;
            }
            let count = rest.len();
            self.inner.group_rt.lock().unwrap().board.set(group, rest);
            out.push(Event::GroupCallOngoing { group, count });
        }
        flush(&self.inner, out).await;
    }

    /// The group we are in a call with, if any.
    pub fn group_call_id(&self) -> Option<Uuid> {
        self.inner.group_call.lock().unwrap().group()
    }

    /// Our camera feed of the group call: put pictures here and they go to everyone. `None` outside a call
    /// (or without audio handles: group video rides on the voice link).
    pub fn group_video_feed(&self) -> Option<FrameSlot> {
        self.inner.group_rt.lock().unwrap().out_slot.clone()
    }

    /// The pictures `peer` sends in our group call (the slot exists from the first ask, so a tile can be
    /// built before the first picture arrives). `None` outside a group call.
    pub fn group_peer_video(&self, peer: &UserId) -> Option<FrameSlot> {
        let mut rt = self.inner.group_rt.lock().unwrap();
        rt.video.as_ref()?;
        Some(rt.incoming.entry(peer.clone()).or_default().clone())
    }

    /// Camera on / off in the group call: tells the others and starts or stops sending. Remembered for
    /// the next call.
    pub async fn set_group_video(&self, on: bool) {
        let actions = self.inner.group_call.lock().unwrap().set_video(on);
        if let Some(v) = &self.inner.group_rt.lock().unwrap().video {
            v.set_sending(on);
        }
        let mut out = Vec::new();
        run_actions(&self.inner, actions, &mut out).await;
        flush(&self.inner, out).await;
    }

    /// Everyone in our group call with their video flag (us included), in join order.
    pub fn group_call_members(&self) -> Vec<crate::group_call::Participant> {
        self.inner.group_call.lock().unwrap().plan().map(|p| p.members()).unwrap_or_default()
    }

    /// Everyone in our group call (us included), in join order; empty when not in one.
    pub fn group_call_participants(&self) -> Vec<UserId> {
        self.inner.group_call.lock().unwrap().plan().map(|p| p.participants().to_vec()).unwrap_or_default()
    }
}

/// Members who are online but not in the call: they get our Leave signal too.
fn bystanders(members: &[UserId], me: &UserId, in_call: &[UserId], connected: impl Fn(&UserId) -> bool) -> Vec<UserId> {
    members.iter().filter(|m| *m != me && !in_call.contains(m) && connected(m)).cloned().collect()
}

async fn flush(inner: &Inner, out: Vec<Event>) {
    for e in out {
        let _ = inner.events.send(e).await;
    }
}

/// `Packet::GroupCall` / `Packet::GroupCallKeys` from `from`.
pub(super) async fn handle(inner: &Arc<Inner>, from: UserId, packet: Packet, out: &mut Vec<Event>) {
    // strangers cannot join or disturb a group call
    let group = match &packet {
        Packet::GroupCall { group, .. } | Packet::GroupCallKeys { group, .. } | Packet::GroupCallVideoPort { group, .. } => *group,
        _ => return,
    };
    if !inner.groups.lock().unwrap().is_member(&group, &from) {
        return;
    }
    match packet {
        Packet::GroupCall { signal, .. } => {
            if inner.group_call.lock().unwrap().group() == Some(group) {
                let actions = inner.group_call.lock().unwrap().on_signal(&from, group, signal);
                run_actions(inner, actions, out).await;
            } else {
                observe(inner, &from, group, signal, out); // a call we are not in: everybody in the group chat sees it
            }
        }
        Packet::GroupCallKeys { udp_port, secret, .. } if inner.group_call.lock().unwrap().group() == Some(group) => {
            on_keys(inner, &from, group, udp_port, secret).await;
        }
        Packet::GroupCallVideoPort { udp_port, .. } if inner.group_call.lock().unwrap().group() == Some(group) => {
            inner.group_rt.lock().unwrap().vport.insert(from.clone(), udp_port);
            try_link_video(inner, &from);
        }
        _ => {}
    }
}

/// A join / leave signal of a group call we are not in (12.4.2): a chat line for it, and the new size of
/// the call for the ribbon (12.4.3).
fn observe(inner: &Inner, from: &UserId, group: Uuid, signal: crate::protocol::GroupCallSignal, out: &mut Vec<Event>) {
    use crate::protocol::GroupCallSignal as Signal;
    let chat = ChatId::GroupChat(group);
    let mut rt = inner.group_rt.lock().unwrap();
    let changed = match signal {
        Signal::Join => {
            let news = rt.board.joined(group, from.clone());
            if news {
                out.push(Event::CallEvent { chat, event: CallEvent::Joined { who: from.clone() } });
            }
            news
        }
        Signal::Here => rt.board.joined(group, from.clone()),
        Signal::Leave => {
            let news = rt.board.left(group, from);
            if news {
                out.push(Event::CallEvent { chat, event: CallEvent::Left { who: from.clone() } });
            }
            news
        }
        Signal::Video { .. } => false,
    };
    if changed {
        out.push(Event::GroupCallOngoing { group, count: rt.board.count(group) });
    }
}

/// Our picture source changed: the next picture of the group video is a keyframe.
pub(super) fn request_video_keyframe(inner: &Inner) {
    if let Some(v) = &inner.group_rt.lock().unwrap().video {
        v.request_keyframe();
    }
}

/// A peer lost a frame of our group video and wants a keyframe (`call_id` was the group).
pub(super) fn on_keyframe_request(inner: &Inner, from: &UserId) {
    let Some(group) = inner.group_call.lock().unwrap().group() else { return };
    if inner.groups.lock().unwrap().is_member(&group, from) {
        if let Some(v) = &inner.group_rt.lock().unwrap().video {
            v.request_keyframe();
        }
    }
}

/// Mute / deafen / level of the group call (remembered before the voice starts).
pub(super) fn set_muted(inner: &Inner, on: bool) {
    let mut rt = inner.group_rt.lock().unwrap();
    rt.muted = on;
    if let Some(v) = &rt.voice {
        v.set_muted(on || rt.testing || rt.gated);
    }
}

pub(super) fn set_gated(inner: &Inner, closed: bool) {
    let mut rt = inner.group_rt.lock().unwrap();
    rt.gated = closed;
    if let Some(v) = &rt.voice {
        v.set_muted(rt.muted || rt.testing || closed);
    }
}

pub(super) fn set_testing(inner: &Inner, on: bool) {
    let mut rt = inner.group_rt.lock().unwrap();
    rt.testing = on;
    if let Some(v) = &rt.voice {
        v.set_muted(rt.muted || on || rt.gated);
    }
}

pub(super) fn set_vad(inner: &Inner, threshold: Option<f32>) {
    let mut rt = inner.group_rt.lock().unwrap();
    rt.vad = threshold;
    if let Some(v) = &rt.voice {
        v.set_vad(threshold);
    }
}

pub(super) fn set_deafened(inner: &Inner, on: bool) {
    let mut rt = inner.group_rt.lock().unwrap();
    rt.deafened = on;
    if let Some(v) = &rt.voice {
        v.set_deafened(on);
    }
}

pub(super) fn mic_level(inner: &Inner) -> f32 {
    inner.group_rt.lock().unwrap().voice.as_ref().map_or(0.0, |v| v.level())
}

/// The connection to `peer` dropped.
pub(super) async fn peer_gone(inner: &Arc<Inner>, peer: &UserId, out: &mut Vec<Event>) {
    let actions = inner.group_call.lock().unwrap().peer_disconnected(peer);
    run_actions(inner, actions, out).await;
    let changed = inner.group_rt.lock().unwrap().board.gone(peer);
    for (group, count) in changed {
        out.push(Event::GroupCallOngoing { group, count });
    }
}

async fn run_actions(inner: &Arc<Inner>, actions: Vec<GroupCallAction>, out: &mut Vec<Event>) {
    for action in actions {
        match action {
            GroupCallAction::Send { to, group, signal } => {
                let _ = inner.net.send(&to, Packet::GroupCall { group, signal }).await;
            }
            GroupCallAction::Started { group } => {
                start_voice(inner).await;
                start_video(inner, group);
                {
                    let mut rt = inner.group_rt.lock().unwrap();
                    rt.started_at = Some(Instant::now());
                    rt.seen = vec![inner.my_id.clone()];
                    rt.present.clear();
                    rt.board.clear(group); // the machine tracks this call now
                }
                out.push(Event::CallEvent { chat: ChatId::GroupChat(group), event: CallEvent::Joined { who: inner.my_id.clone() } });
                out.push(Event::GroupCallStarted { group });
            }
            GroupCallAction::PeerJoined { group, peer } => {
                offer_keys(inner, group, &peer).await;
                {
                    let mut rt = inner.group_rt.lock().unwrap();
                    if !rt.seen.contains(&peer) {
                        rt.seen.push(peer.clone());
                    }
                    if !rt.present.contains(&peer) {
                        rt.present.push(peer.clone());
                    }
                }
                out.push(Event::CallEvent { chat: ChatId::GroupChat(group), event: CallEvent::Joined { who: peer.clone() } });
                out.push(Event::GroupCallPeerJoined { group, peer });
            }
            GroupCallAction::PeerLeft { group, peer } => {
                drop_link(inner, &peer);
                inner.group_rt.lock().unwrap().present.retain(|p| *p != peer);
                out.push(Event::CallEvent { chat: ChatId::GroupChat(group), event: CallEvent::Left { who: peer.clone() } });
                out.push(Event::GroupCallPeerLeft { group, peer });
            }
            GroupCallAction::PeerVideo { group, peer, on } => {
                if !on {
                    // their last picture must not stay on screen (as in a 1:1 call)
                    if let Some(slot) = inner.group_rt.lock().unwrap().incoming.get(&peer) {
                        slot.clear();
                    }
                }
                out.push(Event::GroupCallPeerVideo { group, peer, on });
            }
            GroupCallAction::Ended { group } => {
                {
                    // We leave: the call goes on for the others, or it is over (who took part, how long)
                    let rt = inner.group_rt.lock().unwrap();
                    if let Some(started) = rt.started_at {
                        let event = if rt.present.is_empty() {
                            CallEvent::Ended { between: rt.seen.clone(), secs: started.elapsed().as_secs() }
                        } else {
                            CallEvent::Left { who: inner.my_id.clone() }
                        };
                        out.push(Event::CallEvent { chat: ChatId::GroupChat(group), event });
                    }
                }
                inner.group_rt.lock().unwrap().reset(); // drops the voice: stops its tasks
                out.push(Event::GroupCallEnded { group });
            }
        }
    }
}

/// Open our UDP port and start the voice (needs the audio handles; otherwise signaling only).
async fn start_voice(inner: &Arc<Inner>) {
    let audio = inner.call_rt.lock().unwrap().audio.clone();
    let Some((mic, speaker)) = audio else { return };
    let socket = match UdpSocket::bind(("0.0.0.0", 0)).await {
        Ok(s) => s,
        Err(e) => return crate::debuglog::warn(format!("group voice port failed: {e:#}")),
    };
    match GroupVoice::start(socket, mic, speaker) {
        Ok(voice) => {
            let mut rt = inner.group_rt.lock().unwrap();
            voice.set_muted(rt.muted || rt.testing || rt.gated);
            voice.set_deafened(rt.deafened);
            voice.set_vad(rt.vad);
            rt.voice = Some(voice);
        }
        Err(e) => crate::debuglog::warn(format!("group voice failed: {e:#}")),
    }
}

/// `peer` is in the call: if we are the link's initiator, send our port and a fresh secret.
async fn offer_keys(inner: &Arc<Inner>, group: Uuid, peer: &UserId) {
    if inner.my_id > *peer {
        return; // they start this link
    }
    let secret = new_secret();
    let udp_port = {
        let mut rt = inner.group_rt.lock().unwrap();
        let port = match &rt.voice {
            Some(v) => v.local_port(),
            None => return,
        };
        rt.pending.insert(peer.clone(), secret);
        port
    };
    let _ = inner.net.send(peer, Packet::GroupCallKeys { group, udp_port, secret: Some(secret) }).await;
}

/// Keys from a member of our group call: either the initiator's offer (`Some`) or the answer to ours.
async fn on_keys(inner: &Arc<Inner>, from: &UserId, group: Uuid, udp_port: u16, secret: Option<[u8; SECRET_LEN]>) {
    let Some(ip) = inner.net.peer_ip(from) else { return };
    let addr = SocketAddr::new(ip, udp_port);
    let (peer_starts, reply_port, secret) = {
        let mut rt = inner.group_rt.lock().unwrap();
        let (peer_starts, secret) = match secret {
            Some(s) if *from < inner.my_id => (true, s), // only the smaller id may start a link
            Some(_) => return,
            None => match rt.pending.remove(from) {
                Some(s) => (false, s),
                None => return, // nobody asked
            },
        };
        let keys = Arc::new(VoiceKeys::derive(&secret, !peer_starts));
        let port = match &rt.voice {
            Some(v) => {
                if let Err(e) = v.add_link(addr, keys) {
                    return crate::debuglog::warn(format!("group chat link failed: {e:#}"));
                }
                v.local_port()
            }
            None => return,
        };
        rt.addrs.insert(from.clone(), addr);
        (peer_starts, port, secret)
    };
    if peer_starts {
        let _ = inner.net.send(from, Packet::GroupCallKeys { group, udp_port: reply_port, secret: None }).await;
    }
    open_video(inner, group, from, secret, !peer_starts).await;
}

/// Start the group video machinery of a call that has voice (our camera feed and the keyframe watcher).
fn start_video(inner: &Arc<Inner>, group: Uuid) {
    let out = FrameSlot::new();
    {
        let mut rt = inner.group_rt.lock().unwrap();
        if rt.voice.is_none() {
            return;
        }
        rt.video = Some(GroupVideo::start(out.clone()));
        rt.out_slot = Some(out);
    }
    tokio::spawn(keyframe_watch(inner.clone(), group));
}

/// While `group`'s call runs: ask the peers whose video lost a frame for a keyframe.
async fn keyframe_watch(inner: Arc<Inner>, group: Uuid) {
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
    loop {
        tick.tick().await;
        if inner.group_call.lock().unwrap().group() != Some(group) {
            return;
        }
        let peers = match &inner.group_rt.lock().unwrap().video {
            Some(v) => v.take_need_keyframe(),
            None => return,
        };
        for p in peers {
            let _ = inner.net.send(&p, Packet::KeyframeRequest { call_id: group }).await;
        }
    }
}

/// The audio link with `peer` exists: open a video socket for them and tell them its port.
async fn open_video(inner: &Arc<Inner>, group: Uuid, peer: &UserId, secret: [u8; SECRET_LEN], is_caller: bool) {
    if inner.group_rt.lock().unwrap().video.is_none() {
        return;
    }
    let socket = match UdpSocket::bind(("0.0.0.0", 0)).await {
        Ok(s) => s,
        Err(e) => return crate::debuglog::warn(format!("group chat video port failed: {e:#}")),
    };
    let Ok(port) = socket.local_addr().map(|a| a.port()) else { return };
    {
        let mut rt = inner.group_rt.lock().unwrap();
        rt.secrets.insert(peer.clone(), (secret, is_caller));
        rt.vsock.insert(peer.clone(), socket);
    }
    let _ = inner.net.send(peer, Packet::GroupCallVideoPort { group, udp_port: port }).await;
    try_link_video(inner, peer);
}

/// Start the video link with `peer` once our socket, their port and the secret are all there.
fn try_link_video(inner: &Inner, peer: &UserId) {
    let Some(ip) = inner.net.peer_ip(peer) else { return };
    let mut rt = inner.group_rt.lock().unwrap();
    if rt.video.is_none() || !rt.vsock.contains_key(peer) || !rt.vport.contains_key(peer) {
        return;
    }
    let Some(&(secret, is_caller)) = rt.secrets.get(peer) else { return };
    let (socket, port) = (rt.vsock.remove(peer).unwrap(), rt.vport.remove(peer).unwrap());
    let slot = rt.incoming.entry(peer.clone()).or_default().clone();
    let keys = Arc::new(VideoKeys::derive(&secret, is_caller));
    if let Some(v) = &rt.video {
        v.add_link(peer.clone(), socket, SocketAddr::new(ip, port), keys, slot);
    }
}

fn drop_link(inner: &Inner, peer: &UserId) {
    let mut rt = inner.group_rt.lock().unwrap();
    rt.pending.remove(peer);
    rt.secrets.remove(peer);
    rt.vsock.remove(peer);
    rt.vport.remove(peer);
    rt.incoming.remove(peer);
    if let Some(v) = &rt.video {
        v.remove_link(peer);
    }
    if let Some(addr) = rt.addrs.remove(peer) {
        if let Some(v) = &rt.voice {
            v.remove_link(addr);
        }
    }
}

#[cfg(test)]
mod bystander_tests {
    use super::*;

    fn u(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    #[test]
    fn leave_also_reaches_online_members_outside_the_call() {
        let members = [u("me"), u("amy"), u("bob"), u("cy")];
        let who = bystanders(&members, &u("me"), &[u("amy")], |m| *m != u("cy"));
        assert_eq!(who, vec![u("bob")], "not us, not those in the call (the machine tells them), not offline cy");
        assert!(bystanders(&members, &u("me"), &[u("amy"), u("bob"), u("cy")], |_| true).is_empty());
    }

    #[test]
    fn ending_our_call_keeps_the_board_of_other_group_chats() {
        let (other, ours) = (Uuid::new_v4(), Uuid::new_v4());
        let mut rt = GroupRt::default();
        rt.board.set(other, vec![u("amy"), u("bob")]);
        rt.muted = true;
        rt.seen = vec![u("me")];
        rt.board.set(ours, vec![u("cy")]);
        rt.reset();
        assert_eq!(rt.board.count(other), 2, "their ribbon must keep updating");
        assert!(!rt.muted && rt.seen.is_empty(), "everything else is reset");
    }
}
