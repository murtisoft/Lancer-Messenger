//! Video links of a group call: our camera feed, one socket per peer and keyframe requests.

use super::*;
use crate::video::session::VideoKeys;

/// Start the group video machinery of a call that has voice (our camera feed and the keyframe watcher).
pub(super) fn start_video(inner: &Arc<Inner>, group: Uuid) {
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
pub(super) async fn open_video(inner: &Arc<Inner>, group: Uuid, peer: &UserId, secret: [u8; SECRET_LEN], is_caller: bool) {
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
pub(super) fn try_link_video(inner: &Inner, peer: &UserId) {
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
