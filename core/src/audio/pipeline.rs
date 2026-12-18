//! The two halves of a voice call without any devices or sockets (so they can be tested):
//! `TxPipeline`: mic samples (interleaved stereo) -> 20 ms frames -> Opus -> encrypted packets.
//! `RxPipeline`: encrypted packets -> jitter buffer -> Opus -> 20 ms frames for the speaker.
//! `VoiceSession` and `GroupVoice` connect them to the microphone, the speaker and a UDP socket.

use std::sync::Arc;

use anyhow::Result;

use super::{
    crypto::VoiceKeys,
    jitter::{JitterBuffer, JitterStats, Playout, PushOutcome},
    opus::{VoiceDecoder, VoiceEncoder, FRAME_LEN, FRAME_SAMPLES},
    packet::VoicePacket,
};

pub struct TxPipeline {
    enc: VoiceEncoder,
    keys: Arc<VoiceKeys>,
    /// Samples that do not fill a whole 20 ms frame yet.
    pending: Vec<f32>,
    seq: u32,
    timestamp: u32,
}

impl TxPipeline {
    pub fn new(keys: Arc<VoiceKeys>) -> Result<Self> {
        Ok(TxPipeline { enc: VoiceEncoder::new()?, keys, pending: Vec::new(), seq: 0, timestamp: 0 })
    }

    /// Feed interleaved stereo 48 kHz samples; returns one encrypted packet per complete 20 ms frame.
    pub fn push(&mut self, samples: &[f32]) -> Result<Vec<Vec<u8>>> {
        self.pending.extend_from_slice(samples);
        let mut packets = Vec::new();
        while self.pending.len() >= FRAME_LEN {
            let frame: Vec<f32> = self.pending.drain(..FRAME_LEN).collect();
            let payload = self.enc.encode(&frame)?;
            let packet = VoicePacket { seq: self.seq, timestamp: self.timestamp, payload };
            packets.push(self.keys.seal(&packet)?);
            self.seq = self.seq.wrapping_add(1);
            self.timestamp = self.timestamp.wrapping_add(FRAME_SAMPLES as u32);
        }
        Ok(packets)
    }

    /// Drop buffered samples (used while muted, so old audio is not sent after un-muting).
    pub fn discard_pending(&mut self) {
        self.pending.clear();
    }
}

pub struct RxPipeline {
    dec: VoiceDecoder,
    keys: Arc<VoiceKeys>,
    jitter: JitterBuffer,
}

impl RxPipeline {
    pub fn new(keys: Arc<VoiceKeys>) -> Result<Self> {
        Ok(RxPipeline { dec: VoiceDecoder::new()?, keys, jitter: JitterBuffer::new() })
    }

    /// The keys of this link: lets the receiving task decrypt a datagram BEFORE it takes the lock this pipeline
    /// sits behind, so the sound card's callback never waits for a decryption.
    pub fn keys(&self) -> Arc<VoiceKeys> {
        self.keys.clone()
    }

    /// Queue a packet that was opened with `keys()`.
    pub fn accept(&mut self, packet: VoicePacket) -> PushOutcome {
        self.jitter.push(packet.seq, packet.payload)
    }

    /// A datagram arrived. Errors mean it was damaged, forged or from another call: ignore it.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<PushOutcome> {
        let packet = self.keys.open(bytes)?;
        Ok(self.jitter.push(packet.seq, packet.payload))
    }

    /// Call every 20 ms. `Some(frame)`: `FRAME_LEN` interleaved stereo samples to play (a concealed frame if a
    /// packet was lost); `None`: nothing to play, output silence.
    pub fn next_frame(&mut self) -> Option<Vec<f32>> {
        match self.jitter.pop() {
            Playout::Frame(payload) => self.dec.decode(&payload).or_else(|_| self.dec.conceal()).ok(),
            Playout::Lost => self.dec.conceal().ok(),
            Playout::Idle => None,
        }
    }

    pub fn stats(&self) -> JitterStats {
        self.jitter.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::crypto::{new_secret, VoiceKeys};

    fn pair() -> (TxPipeline, RxPipeline) {
        let secret = new_secret();
        let tx = TxPipeline::new(Arc::new(VoiceKeys::derive(&secret, true))).unwrap();
        let rx = RxPipeline::new(Arc::new(VoiceKeys::derive(&secret, false))).unwrap();
        (tx, rx)
    }

    fn tone(n: usize) -> Vec<f32> {
        (0..n).map(|i| 0.4 * (i as f32 * 0.05).sin()).collect()
    }

    #[test]
    fn voice_pipeline_frames_partial_input_and_plays_it_back() {
        let (mut tx, mut rx) = pair();
        assert!(tx.push(&tone(1000)).unwrap().is_empty());
        let mut packets = tx.push(&tone(FRAME_LEN - 1000)).unwrap();
        assert_eq!(packets.len(), 1);
        packets.extend(tx.push(&tone(FRAME_LEN * 2)).unwrap());
        assert_eq!(packets.len(), 3);
        assert!(rx.next_frame().is_none(), "still buffering");
        for p in &packets {
            assert_eq!(rx.receive(p).unwrap(), PushOutcome::Queued);
        }
        for _ in 0..3 {
            assert_eq!(rx.next_frame().unwrap().len(), FRAME_LEN);
        }
    }

    #[test]
    fn voice_pipeline_conceals_a_lost_packet_and_ignores_garbage() {
        let (mut tx, mut rx) = pair();
        let packets = tx.push(&tone(FRAME_LEN * 5)).unwrap();
        assert!(rx.receive(&[1, 2, 3]).is_err());
        for p in packets.iter().enumerate().filter(|(i, _)| *i != 2).map(|(_, p)| p) {
            rx.receive(p).unwrap();
        }
        for _ in 0..5 {
            assert_eq!(rx.next_frame().unwrap().len(), FRAME_LEN);
        }
        assert_eq!(rx.stats().lost, 1);
    }

    #[test]
    fn voice_pipeline_carries_stereo_end_to_end() {
        let (mut tx, mut rx) = pair();
        // sound on the left only, interleaved
        let left_only: Vec<f32> = (0..FRAME_SAMPLES * 8).flat_map(|i| [0.4 * (i as f32 * 0.05).sin(), 0.0]).collect();
        for p in tx.push(&left_only).unwrap() {
            rx.receive(&p).unwrap();
        }
        let mut last = Vec::new();
        while let Some(f) = rx.next_frame() {
            last = f;
        }
        assert_eq!(last.len(), FRAME_LEN);
        let energy = |right: bool| last.chunks_exact(2).map(|f| f[right as usize] * f[right as usize]).sum::<f32>();
        assert!(energy(false) > 0.1 && energy(true) < energy(false) * 0.05, "left {}, right {}", energy(false), energy(true));
    }
}
