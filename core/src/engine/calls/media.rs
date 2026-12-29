//! UDP setup of a call and starting its voice and video sessions.

use super::*;

/// Callee side, once the call is active and the caller's keys are known: open our UDP port and
/// tell the caller. Then (either side) try to start the voice session.
pub(super) async fn callee_setup(inner: &Arc<Inner>, peer: &UserId, call_id: Uuid) {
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
pub(super) async fn video_setup(inner: &Arc<Inner>, peer: &UserId, call_id: Uuid) {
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
