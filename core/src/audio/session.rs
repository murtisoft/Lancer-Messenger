//! One running voice call between two people: a `GroupVoice` with a single link. It ends with `stop()`
//! or when the session is dropped. The caller keeps the `Mic` and `Speaker` alive (their streams are not
//! `Send`) and passes in their handles.

use std::{net::SocketAddr, sync::Arc};

use anyhow::Result;
use tokio::net::UdpSocket;

use super::{crypto::VoiceKeys, group_voice::GroupVoice, mic::MicHandle, speaker::SpeakerHandle};

pub struct VoiceSession {
    voice: GroupVoice,
}

impl VoiceSession {
    /// Start talking to `peer` over `socket` (already bound; the peer must send from `peer`).
    pub fn start(
        socket: UdpSocket,
        peer: SocketAddr,
        keys: Arc<VoiceKeys>,
        mic: MicHandle,
        speaker: SpeakerHandle,
    ) -> Result<VoiceSession> {
        let voice = GroupVoice::start(socket, mic, speaker)?;
        voice.add_link(peer, keys)?;
        Ok(VoiceSession { voice })
    }

    /// Muted: the microphone is still read but nothing is sent.
    pub fn set_muted(&self, on: bool) {
        self.voice.set_muted(on);
    }

    /// Voice activity: see `GroupVoice::set_vad`.
    pub fn set_vad(&self, threshold: Option<f32>) {
        self.voice.set_vad(threshold);
    }

    /// Deafened: the peer's audio is received but not played.
    pub fn set_deafened(&self, on: bool) {
        self.voice.set_deafened(on);
    }

    /// Our microphone level (0.0..=1.0), also while muted (for the "you are talking" hint).
    pub fn level(&self) -> f32 {
        self.voice.level()
    }

    pub fn stop(&mut self) {
        self.voice.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::audio::{crypto::SECRET_LEN, group_voice::MAX_DATAGRAM, opus::FRAME_LEN};

    const QUIET: f32 = 0.0005; // below the -60 dB floor of the bar: ratio 0
    const LOUD: f32 = 0.5; // -6 dB: ratio 0.9

    /// A session sending to a plain socket we can count datagrams on.
    async fn start() -> (VoiceSession, MicHandle, UdpSocket) {
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (mic, speaker) = (MicHandle::new(), SpeakerHandle::new());
        let keys = Arc::new(VoiceKeys::derive(&[7u8; SECRET_LEN], true));
        let session = VoiceSession::start(socket, peer.local_addr().unwrap(), keys, mic.clone(), speaker).unwrap();
        (session, mic, peer)
    }

    /// Datagrams that arrive until nothing came for 100 ms.
    async fn arrived(peer: &UdpSocket) -> usize {
        let mut buf = vec![0u8; MAX_DATAGRAM];
        let mut n = 0;
        while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_millis(100), peer.recv_from(&mut buf)).await {
            n += 1;
        }
        n
    }

    fn block(amplitude: f32) -> Vec<f32> {
        vec![amplitude; FRAME_LEN]
    }

    #[tokio::test]
    async fn in_voice_activity_mode_a_quiet_microphone_sends_nothing() {
        let (session, mic, peer) = start().await;
        session.set_vad(Some(0.5));
        for _ in 0..3 {
            mic.feed(&block(QUIET));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(arrived(&peer).await, 0, "quiet: nothing is sent");
        mic.feed(&block(LOUD));
        assert!(arrived(&peer).await >= 1, "loud: the voice goes out");
        mic.feed(&block(QUIET));
        tokio::time::sleep(Duration::from_millis(450)).await; // the hold runs out
        arrived(&peer).await; // the frame sent during the hold
        mic.feed(&block(QUIET));
        assert_eq!(arrived(&peer).await, 0, "closed again after the hold");
        session.set_vad(None);
        mic.feed(&block(QUIET));
        assert!(arrived(&peer).await >= 1, "voice activity off: everything is sent");
    }

    #[tokio::test]
    async fn muted_still_wins_over_voice_activity() {
        let (session, mic, peer) = start().await;
        session.set_vad(Some(0.5));
        session.set_muted(true);
        mic.feed(&block(LOUD));
        assert_eq!(arrived(&peer).await, 0);
    }
}
