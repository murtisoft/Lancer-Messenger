//! Voice links of a group call: our UDP port and the key exchange with each peer.

use super::{video::open_video, *};
use crate::audio::crypto::{new_secret, VoiceKeys};

/// Open our UDP port and start the voice (needs the audio handles; otherwise signaling only).
pub(super) async fn start_voice(inner: &Arc<Inner>) {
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
pub(super) async fn offer_keys(inner: &Arc<Inner>, group: Uuid, peer: &UserId) {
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
pub(super) async fn on_keys(inner: &Arc<Inner>, from: &UserId, group: Uuid, udp_port: u16, secret: Option<[u8; SECRET_LEN]>) {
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
