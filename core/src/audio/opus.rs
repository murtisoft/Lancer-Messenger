//! Opus codec (`audiopus`) for voice and music: 20 ms interleaved stereo 48 kHz frames in, small
//! packets out, and back (100 kbps, `Application::Audio`).
//! One `VoiceEncoder` / `VoiceDecoder` per call direction (they keep codec state between frames).

use anyhow::{ensure, Context, Result};
use audiopus::{
    coder::{Decoder, Encoder},
    packet::Packet,
    Application, Bitrate, Channels, MutSignals, SampleRate,
};

/// Samples per channel in one 20 ms frame at 48 kHz.
pub const FRAME_SAMPLES: usize = 960;
/// Stereo.
pub const CHANNELS: usize = 2;
/// Interleaved samples in one frame (L, R, L, R, ...): what the encoder takes and the decoder returns.
pub const FRAME_LEN: usize = FRAME_SAMPLES * CHANNELS;
/// Target bitrate: general purpose audio (music too), about 250 bytes per 20 ms packet.
const BITRATE_BPS: i32 = 100_000;
/// Opus never produces a packet larger than this for one frame.
const MAX_PACKET_BYTES: usize = 1275;

pub struct VoiceEncoder {
    inner: Encoder,
    out: Vec<u8>,
}

impl VoiceEncoder {
    pub fn new() -> Result<Self> {
        let mut inner = Encoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Audio).context("opus encoder")?;
        inner.set_bitrate(Bitrate::BitsPerSecond(BITRATE_BPS)).context("opus bitrate")?;
        Ok(VoiceEncoder { inner, out: vec![0; MAX_PACKET_BYTES] })
    }

    /// Encode exactly `FRAME_LEN` interleaved stereo samples (-1.0..=1.0) into one packet.
    pub fn encode(&mut self, frame: &[f32]) -> Result<Vec<u8>> {
        ensure!(frame.len() == FRAME_LEN, "expected {FRAME_LEN} samples, got {}", frame.len());
        let n = self.inner.encode_float(frame, &mut self.out).context("opus encode")?;
        Ok(self.out[..n].to_vec())
    }
}

pub struct VoiceDecoder {
    inner: Decoder,
}

impl VoiceDecoder {
    pub fn new() -> Result<Self> {
        Ok(VoiceDecoder { inner: Decoder::new(SampleRate::Hz48000, Channels::Stereo).context("opus decoder")? })
    }

    /// Decode one packet into `FRAME_LEN` interleaved stereo samples.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>> {
        let packet = Packet::try_from(packet).context("empty or invalid opus packet")?;
        self.run(Some(packet))
    }

    /// A packet was lost: let the codec invent a plausible replacement frame.
    pub fn conceal(&mut self) -> Result<Vec<f32>> {
        self.run(None)
    }

    fn run(&mut self, packet: Option<Packet<'_>>) -> Result<Vec<f32>> {
        let mut pcm = vec![0f32; FRAME_LEN];
        let out = MutSignals::try_from(&mut pcm[..]).context("opus output buffer")?;
        let n = self.inner.decode_float(packet, out, false).context("opus decode")?; // samples per channel
        pcm.truncate(n * CHANNELS);
        Ok(pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Left 440 Hz, right 660 Hz, interleaved.
    fn sine(frame: usize) -> Vec<f32> {
        (0..FRAME_SAMPLES)
            .flat_map(|i| {
                let t = (frame * FRAME_SAMPLES + i) as f32 / 48_000.0;
                [0.5 * (2.0 * std::f32::consts::PI * 440.0 * t).sin(), 0.5 * (2.0 * std::f32::consts::PI * 660.0 * t).sin()]
            })
            .collect()
    }

    fn energy(s: &[f32]) -> f32 {
        s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32
    }

    fn side(s: &[f32], right: bool) -> Vec<f32> {
        s.chunks_exact(2).map(|f| f[right as usize]).collect()
    }

    #[test]
    fn opus_stereo_round_trip_keeps_the_signal() {
        let (mut enc, mut dec) = (VoiceEncoder::new().unwrap(), VoiceDecoder::new().unwrap());
        let mut last = Vec::new();
        for f in 0..10 {
            let packet = enc.encode(&sine(f)).unwrap();
            assert!(!packet.is_empty() && packet.len() < 700, "packet is {} bytes", packet.len());
            last = dec.decode(&packet).unwrap();
            assert_eq!(last.len(), FRAME_LEN);
        }
        let (e_in, e_out) = (energy(&sine(9)), energy(&last));
        assert!(e_out > e_in * 0.3 && e_out < e_in * 3.0, "energy in {e_in}, out {e_out}");
    }

    #[test]
    fn opus_keeps_left_and_right_apart() {
        let (mut enc, mut dec) = (VoiceEncoder::new().unwrap(), VoiceDecoder::new().unwrap());
        // sound on the left only
        let left_only: Vec<f32> = sine(0).chunks_exact(2).flat_map(|f| [f[0], 0.0]).collect();
        let mut last = Vec::new();
        for _ in 0..10 {
            last = dec.decode(&enc.encode(&left_only).unwrap()).unwrap();
        }
        let (l, r) = (energy(&side(&last, false)), energy(&side(&last, true)));
        assert!(l > 0.01 && r < l * 0.05, "left {l}, right {r}");
    }

    #[test]
    fn opus_rejects_bad_input_and_conceals_loss() {
        let (mut enc, mut dec) = (VoiceEncoder::new().unwrap(), VoiceDecoder::new().unwrap());
        assert!(enc.encode(&[0.0; 100]).is_err());
        assert!(enc.encode(&[0.0; FRAME_SAMPLES]).is_err(), "a mono frame is not accepted");
        assert!(dec.decode(&[]).is_err());
        dec.decode(&enc.encode(&sine(0)).unwrap()).unwrap();
        assert_eq!(dec.conceal().unwrap().len(), FRAME_LEN);
    }
}
