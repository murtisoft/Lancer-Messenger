//! Voice call glue for the engine: runs the `CallMachine` actions (signals, events, notify hooks),
//! swaps the UDP setup (`Packet::CallKeys`) and starts/stops the `VoiceSession`.
//!
//! Flow: caller binds UDP + makes a secret, sends `Call::Ring` then `CallKeys { secret: Some }`.
//! The callee stores them; on accept it binds UDP and answers `Call::Accept` then `CallKeys
//! { secret: None }`. Each side starts its session once the call is active AND it knows the other
//! port. No audio handles set (`set_audio`) = signaling only (tests); the call still works.
//!
//! Video rides along: once the call is active and the secret is known, each side opens a second UDP
//! port and sends `CallVideoPort`; when both ports are known a `VideoSession` (keys from the same
//! secret) connects the engine's `video_out` / `video_in` slots to the peer. It needs no audio
//! handles, and it starts with every call (sending only while our video is on).

use tokio::net::UdpSocket;

use super::*;
use crate::{
    audio::{
        crypto::{new_secret, VoiceKeys, SECRET_LEN},
        mic::MicHandle,
        session::VoiceSession,
        speaker::SpeakerHandle,
    },
    call::{Action, Busy, CallState, EndReason},
    call_event::CallEvent,
    video::{
        session::{VideoKeys, VideoSession, VideoStats},
        slot::FrameSlot,
    },
};

/// UDP side of the current call (the call itself lives in `CallMachine`).
#[derive(Default)]
pub(super) struct CallRt {
    pub(super) audio: Option<(MicHandle, SpeakerHandle)>,
    call_id: Option<Uuid>,
    is_caller: bool,
    socket: Option<UdpSocket>,
    secret: Option<[u8; SECRET_LEN]>,
    peer_port: Option<u16>,
    active: bool,
    /// When the call became active (for the length shown in the chat log).
    started_at: Option<Instant>,
    /// Mute / deafen choices of this call; applied to the session when it starts and when changed.
    muted: bool,
    deafened: bool,
    /// A mic test is running: the mic is silent in this call whatever `muted` says.
    testing: bool,
    /// Push to talk with the key up: silent too (the app sets it; ends with the call).
    gated: bool,
    /// Voice activity threshold of this call (`None` = send always); the app sets it when the call starts.
    vad: Option<f32>,
    session: Option<VoiceSession>,
    video_socket: Option<UdpSocket>,
    video_peer_port: Option<u16>,
    /// Our video port was opened and announced (so it happens once).
    video_announced: bool,
    video_session: Option<VideoSession>,
}

impl std::fmt::Debug for CallRt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CallRt")
    }
}

impl CallRt {
    /// Forget the call (stops the session, closes the socket); keeps the audio handles.
    fn reset(&mut self) {
        let audio = self.audio.take();
        *self = CallRt { audio, ..Default::default() };
    }
}

impl Engine {
    /// Microphone and speaker used by calls (from `Mic::handle()` / `Speaker::handle()`).
    pub fn set_audio(&self, mic: MicHandle, speaker: SpeakerHandle) {
        self.inner.call_rt.lock().unwrap().audio = Some((mic, speaker));
    }

    pub fn call_state(&self) -> CallState {
        self.inner.call_machine.lock().unwrap().state().clone()
    }

    /// Mute our microphone in the current call (nothing is sent). Remembered until the call ends,
    /// so it also works before the voice session has started.
    pub fn set_call_muted(&self, on: bool) {
        let mut rt = self.inner.call_rt.lock().unwrap();
        rt.muted = on;
        if let Some(s) = &rt.session {
            s.set_muted(on || rt.testing || rt.gated);
        }
        drop(rt);
        super::group_calls::set_muted(&self.inner, on);
    }

    /// Voice activity in the current call: `Some(threshold)` (0..=1, the settings bar scale) sends only while
    /// the microphone is at or above it, `None` sends always. Remembered until the call ends, so the app
    /// sets it again when a call starts.
    pub fn set_call_vad(&self, threshold: Option<f32>) {
        let mut rt = self.inner.call_rt.lock().unwrap();
        rt.vad = threshold;
        if let Some(s) = &rt.session {
            s.set_vad(threshold);
        }
        drop(rt);
        super::group_calls::set_vad(&self.inner, threshold);
    }

    /// The microphone is silent in the current call: muted by the user, or a mic test is running.
    pub fn call_mic_silenced(&self) -> bool {
        let rt = self.inner.call_rt.lock().unwrap();
        rt.muted || rt.testing
    }

    /// A microphone test starts / stops: while it runs the user is muted in the current call (1:1 or group),
    /// afterwards their own mute choice applies again. Without a call it is remembered for the next one.
    pub fn set_mic_test(&self, on: bool) {
        {
            let mut rt = self.inner.call_rt.lock().unwrap();
            rt.testing = on;
            if let Some(s) = &rt.session {
                s.set_muted(rt.muted || on || rt.gated);
            }
        }
        super::group_calls::set_testing(&self.inner, on);
    }

    /// Push to talk: `closed` (mode on, key up) keeps the microphone silent in the current call (1:1 or
    /// group) whatever the user's own mute says; open again when the key goes down. Remembered until the
    /// call ends, so the app sets it again when a call starts.
    pub fn set_call_ptt_gate(&self, closed: bool) {
        {
            let mut rt = self.inner.call_rt.lock().unwrap();
            rt.gated = closed;
            if let Some(s) = &rt.session {
                s.set_muted(rt.muted || rt.testing || closed);
            }
        }
        super::group_calls::set_gated(&self.inner, closed);
    }

    /// Stop playing the peer's audio in the current call (it is still received).
    pub fn set_call_deafened(&self, on: bool) {
        let mut rt = self.inner.call_rt.lock().unwrap();
        rt.deafened = on;
        if let Some(s) = &rt.session {
            s.set_deafened(on);
        }
        drop(rt);
        super::group_calls::set_deafened(&self.inner, on);
    }

    /// Our microphone level (0.0..=1.0) in the current call, also while muted; 0.0 without a
    /// voice session.
    pub fn call_mic_level(&self) -> f32 {
        let one_to_one = self.inner.call_rt.lock().unwrap().session.as_ref().map(|s| s.level());
        one_to_one.unwrap_or_else(|| super::group_calls::mic_level(&self.inner))
    }

    /// Our video on or off in the active call; the peer is told (`Event::CallPeerVideo` on their
    /// side). Does nothing outside an active call or when it is already so. The pictures
    /// themselves are the video session's business (8.4.1c).
    pub async fn set_call_video(&self, on: bool) {
        self.drive(|m| m.set_video(on)).await;
        let sending = self.call_video().0;
        if let Some(s) = &self.inner.call_rt.lock().unwrap().video_session {
            s.set_sending(sending);
        }
    }

    /// Our picture source changed (camera <-> screen, another camera): the encoder stays, the next
    /// picture is a keyframe so everyone can follow the new source at once. Works in 1:1 and group calls.
    pub fn force_video_keyframe(&self) {
        if let Some(s) = &self.inner.call_rt.lock().unwrap().video_session {
            s.request_keyframe();
        }
        super::group_calls::request_video_keyframe(&self.inner);
    }

    /// Ask the peer's video to continue with a keyframe (we lost a frame). Does nothing without an active call with them.
    pub async fn request_keyframe(&self, peer: &UserId) {
        let call_id = {
            let rt = self.inner.call_rt.lock().unwrap();
            if !rt.active {
                return;
            }
            match rt.call_id {
                Some(id) => id,
                None => return,
            }
        };
        let _ = self.inner.net.send(peer, Packet::KeyframeRequest { call_id }).await;
    }

    /// Where our camera / screen capture puts its pictures (they are sent while our video is on).
    pub fn video_source(&self) -> FrameSlot {
        self.inner.video_out.clone()
    }

    /// The peer's latest picture (empty while their video is off or there is no call).
    pub fn remote_video(&self) -> FrameSlot {
        self.inner.video_in.clone()
    }

    /// Counters of the running video session (`None` before it started / after the call).
    pub fn video_stats(&self) -> Option<VideoStats> {
        self.inner.call_rt.lock().unwrap().video_session.as_ref().map(|s| s.stats())
    }

    /// `(our video on, the peer's video on)` in the active call; `(false, false)` otherwise.
    pub fn call_video(&self) -> (bool, bool) {
        self.inner.call_machine.lock().unwrap().video()
    }

    /// Ring `to`. Fails if they are not connected or we are already in a call.
    pub async fn start_call(&self, to: &UserId, video: bool) -> Result<Uuid> {
        let inner = &self.inner;
        anyhow::ensure!(inner.net.is_connected(to), "{to} is not connected");
        anyhow::ensure!(inner.group_call.lock().unwrap().group().is_none(), "already in a group call");
        let socket = UdpSocket::bind(("0.0.0.0", 0)).await.context("cannot open the voice port")?;
        let udp_port = socket.local_addr()?.port();
        let call_id = Uuid::new_v4();
        let actions = inner
            .call_machine
            .lock()
            .unwrap()
            .start(to.clone(), video, call_id, Instant::now())
            .map_err(|Busy| anyhow::anyhow!("already in a call"))?;
        let secret = new_secret();
        {
            let mut rt = inner.call_rt.lock().unwrap();
            rt.reset();
            rt.call_id = Some(call_id);
            rt.is_caller = true;
            rt.socket = Some(socket);
            rt.secret = Some(secret);
        }
        let mut out = Vec::new();
        run_actions(inner, actions, &mut out).await; // sends the Ring first
        out.push(Event::CallEvent { chat: ChatId::Direct(to.clone()), event: CallEvent::Requested { by: inner.my_id.clone() } });
        let _ = inner.net.send(to, Packet::CallKeys { call_id, udp_port, secret: Some(secret) }).await;
        flush(inner, out).await;
        Ok(call_id)
    }

    /// Answer the incoming call.
    pub async fn accept_call(&self) {
        self.drive(|m| m.accept(Instant::now())).await
    }

    /// Decline the incoming call.
    pub async fn reject_call(&self) {
        self.drive(|m| m.reject()).await
    }

    /// End the current call (or cancel our own ring).
    pub async fn hangup(&self) {
        self.drive(|m| m.hangup()).await
    }

    async fn drive(&self, f: impl FnOnce(&mut CallMachine) -> Vec<Action>) {
        let actions = f(&mut self.inner.call_machine.lock().unwrap());
        let mut out = Vec::new();
        run_actions(&self.inner, actions, &mut out).await;
        flush(&self.inner, out).await;
    }
}

async fn flush(inner: &Inner, out: Vec<Event>) {
    for e in out {
        let _ = inner.events.send(e).await;
    }
}

/// `Packet::Call` and `Packet::CallKeys` from `from`.
pub(super) async fn handle(inner: &Arc<Inner>, from: UserId, packet: Packet, out: &mut Vec<Event>) {
    match packet {
        Packet::Call { call_id, signal } => {
            // in a group call we are busy for 1:1 calls
            if matches!(signal, crate::protocol::CallSignal::Ring { .. }) && inner.group_call.lock().unwrap().group().is_some() {
                let _ = inner.net.send(&from, Packet::Call { call_id, signal: crate::protocol::CallSignal::Reject }).await;
                return;
            }
            let actions = inner.call_machine.lock().unwrap().on_signal(&from, call_id, signal, Instant::now());
            run_actions(inner, actions, out).await;
        }
        Packet::CallKeys { call_id, udp_port, secret } => handle_keys(inner, &from, call_id, udp_port, secret).await,
        Packet::CallVideoPort { call_id, udp_port } => {
            if !is_current(inner, &from, call_id) {
                return;
            }
            {
                let mut rt = inner.call_rt.lock().unwrap();
                if rt.call_id != Some(call_id) {
                    return;
                }
                rt.video_peer_port = Some(udp_port);
            }
            video_setup(inner, &from, call_id).await;
        }
        Packet::KeyframeRequest { call_id } => {
            if inner.group_call.lock().unwrap().group() == Some(call_id) {
                super::group_calls::on_keyframe_request(inner, &from); // a group call (call_id is the group)
                return;
            }
            if !is_current(inner, &from, call_id) {
                return;
            }
            let rt = inner.call_rt.lock().unwrap();
            if rt.active {
                if let Some(s) = &rt.video_session {
                    s.request_keyframe();
                }
                drop(rt);
                out.push(Event::KeyframeRequested { peer: from, call_id });
            }
        }
        _ => {}
    }
}

/// Once a second-ish: end calls nobody answered.
pub(super) async fn tick(inner: &Arc<Inner>) {
    let actions = inner.call_machine.lock().unwrap().tick(Instant::now());
    if !actions.is_empty() {
        let mut out = Vec::new();
        run_actions(inner, actions, &mut out).await;
        flush(inner, out).await;
    }
}

/// The connection to `peer` dropped.
pub(super) async fn peer_gone(inner: &Arc<Inner>, peer: &UserId, out: &mut Vec<Event>) {
    let actions = inner.call_machine.lock().unwrap().peer_disconnected(peer);
    run_actions(inner, actions, out).await;
}

async fn run_actions(inner: &Arc<Inner>, actions: Vec<Action>, out: &mut Vec<Event>) {
    for action in actions {
        match action {
            Action::Send { to, call_id, signal } => {
                let _ = inner.net.send(&to, Packet::Call { call_id, signal }).await;
            }
            Action::Incoming { peer, call_id, video } => {
                let _ = inner.notify.send(NotifyEvent::IncomingCall { from: peer.clone() });
                out.push(Event::CallEvent { chat: ChatId::Direct(peer.clone()), event: CallEvent::Requested { by: peer.clone() } });
                out.push(Event::CallIncoming { from: peer, call_id, video });
            }
            Action::Started { peer, call_id, video } => {
                let by = {
                    let mut rt = inner.call_rt.lock().unwrap();
                    rt.active = true;
                    rt.started_at = Some(Instant::now());
                    if rt.is_caller { peer.clone() } else { inner.my_id.clone() } // whoever answered
                };
                out.push(Event::CallEvent { chat: ChatId::Direct(peer.clone()), event: CallEvent::Accepted { by } });
                callee_setup(inner, &peer, call_id).await;
                out.push(Event::CallStarted { peer, call_id, video });
            }
            Action::PeerVideo { peer, call_id, on } => {
                if !on {
                    inner.video_in.clear(); // their last picture must not stay on screen
                }
                out.push(Event::CallPeerVideo { peer, call_id, on });
            }
            Action::Ended { peer, call_id, reason } => {
                let (was_active, secs) = {
                    let rt = inner.call_rt.lock().unwrap();
                    (rt.active, rt.started_at.map_or(0, |t| t.elapsed().as_secs()))
                };
                let event = match reason {
                    _ if was_active => Some(CallEvent::Ended { between: vec![inner.my_id.clone(), peer.clone()], secs }),
                    EndReason::Declined => Some(CallEvent::Declined { by: inner.my_id.clone() }),
                    EndReason::Rejected => Some(CallEvent::Declined { by: peer.clone() }),
                    _ => None, // cancelled, missed, lost while ringing: the request line stands alone
                };
                if let Some(event) = event {
                    out.push(Event::CallEvent { chat: ChatId::Direct(peer.clone()), event });
                }
                inner.call_rt.lock().unwrap().reset();
                inner.video_in.clear();
                inner.video_out.clear();
                let _ = inner.notify.send(NotifyEvent::CallEnded { peer: peer.clone() });
                out.push(Event::CallEnded { peer, call_id, reason });
            }
        }
    }
}

/// Is `call_id` with `from` the call we are in (ringing or active)?
fn is_current(inner: &Inner, from: &UserId, call_id: Uuid) -> bool {
    match inner.call_machine.lock().unwrap().state() {
        CallState::Idle => false,
        CallState::RingingOut { peer, call_id: id, .. }
        | CallState::RingingIn { peer, call_id: id, .. }
        | CallState::Active { peer, call_id: id, .. } => peer == from && *id == call_id,
    }
}

async fn handle_keys(inner: &Arc<Inner>, from: &UserId, call_id: Uuid, udp_port: u16, secret: Option<[u8; SECRET_LEN]>) {
    if !is_current(inner, from, call_id) {
        return;
    }
    {
        let mut rt = inner.call_rt.lock().unwrap();
        match secret {
            // The caller's keys: we are the callee.
            Some(s) => {
                rt.call_id = Some(call_id);
                rt.is_caller = false;
                rt.secret = Some(s);
                rt.peer_port = Some(udp_port);
            }
            // The callee's answer: only trusted for our own outgoing call.
            None => {
                if rt.call_id != Some(call_id) || !rt.is_caller {
                    return;
                }
                rt.peer_port = Some(udp_port);
            }
        }
    }
    callee_setup(inner, from, call_id).await;
}

/// Callee side, once the call is active and the caller's keys are known: open our UDP port and
/// tell the caller. Then (either side) try to start the voice session.
async fn callee_setup(inner: &Arc<Inner>, peer: &UserId, call_id: Uuid) {
    let need = {
        let rt = inner.call_rt.lock().unwrap();
        rt.active && !rt.is_caller && rt.call_id == Some(call_id) && rt.secret.is_some() && rt.socket.is_none() && rt.session.is_none()
    };
    if need {
        match UdpSocket::bind(("0.0.0.0", 0)).await {
            Ok(socket) => {
                let udp_port = socket.local_addr().map(|a| a.port()).unwrap_or(0);
                inner.call_rt.lock().unwrap().socket = Some(socket);
                let _ = inner.net.send(peer, Packet::CallKeys { call_id, udp_port, secret: None }).await;
            }
            Err(e) => crate::debuglog::warn(format!("voice port failed: {e:#}")),
        }
    }
    try_start(inner, peer);
    video_setup(inner, peer, call_id).await;
}

/// Once the call is active and its secret is known: open our video port and tell the peer (once).
/// Then try to start the video session.
async fn video_setup(inner: &Arc<Inner>, peer: &UserId, call_id: Uuid) {
    let need = {
        let mut rt = inner.call_rt.lock().unwrap();
        let need = rt.active && rt.call_id == Some(call_id) && rt.secret.is_some() && !rt.video_announced;
        rt.video_announced |= need;
        need
    };
    if need {
        match UdpSocket::bind(("0.0.0.0", 0)).await {
            Ok(socket) => {
                let udp_port = socket.local_addr().map(|a| a.port()).unwrap_or(0);
                inner.call_rt.lock().unwrap().video_socket = Some(socket);
                let _ = inner.net.send(peer, Packet::CallVideoPort { call_id, udp_port }).await;
            }
            Err(e) => crate::debuglog::warn(format!("video port failed: {e:#}")),
        }
    }
    try_start_video(inner, peer);
}

/// Start the video session when everything is known (active, secret, both ports).
fn try_start_video(inner: &Arc<Inner>, peer: &UserId) {
    let sending = inner.call_machine.lock().unwrap().video().0;
    let mut rt = inner.call_rt.lock().unwrap();
    if !rt.active || rt.video_session.is_some() || rt.video_socket.is_none() {
        return;
    }
    let (Some(secret), Some(port)) = (rt.secret, rt.video_peer_port) else { return };
    let Some(ip) = inner.net.peer_ip(peer) else { return };
    let socket = rt.video_socket.take().expect("checked above");
    let keys = Arc::new(VideoKeys::derive(&secret, rt.is_caller));
    let session = VideoSession::start(socket, SocketAddr::new(ip, port), keys, inner.video_out.clone(), inner.video_in.clone());
    session.set_sending(sending);
    let call_id = rt.call_id;
    rt.video_session = Some(session);
    drop(rt);
    if let Some(call_id) = call_id {
        tokio::spawn(keyframe_watch(inner.clone(), peer.clone(), call_id));
    }
}

/// While the video session of `call_id` runs: when the receiver lost a frame, ask the peer for a keyframe.
async fn keyframe_watch(inner: Arc<Inner>, peer: UserId, call_id: Uuid) {
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
    loop {
        tick.tick().await;
        let want = {
            let rt = inner.call_rt.lock().unwrap();
            match &rt.video_session {
                Some(s) if rt.call_id == Some(call_id) => s.take_need_keyframe(),
                _ => return, // call over (or replaced)
            }
        };
        if want {
            let _ = inner.net.send(&peer, Packet::KeyframeRequest { call_id }).await;
        }
    }
}

/// Start the voice session when everything is known (active, keys, both ports, audio handles).
fn try_start(inner: &Inner, peer: &UserId) {
    let mut rt = inner.call_rt.lock().unwrap();
    if !rt.active || rt.session.is_some() || rt.socket.is_none() {
        return;
    }
    let (Some(secret), Some(port)) = (rt.secret, rt.peer_port) else { return };
    let Some((mic, speaker)) = rt.audio.clone() else { return };
    let Some(ip) = inner.net.peer_ip(peer) else { return };
    let socket = rt.socket.take().expect("checked above");
    let keys = Arc::new(VoiceKeys::derive(&secret, rt.is_caller));
    match VoiceSession::start(socket, SocketAddr::new(ip, port), keys, mic, speaker) {
        Ok(session) => {
            session.set_muted(rt.muted || rt.testing || rt.gated);
            session.set_deafened(rt.deafened);
            session.set_vad(rt.vad);
            rt.session = Some(session);
        }
        Err(e) => crate::debuglog::warn(format!("voice session failed: {e:#}")),
    }
}
