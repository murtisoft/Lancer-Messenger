//! Voice packet layout (before encryption): `[seq: u32 BE][timestamp: u32 BE][opus payload]`.
//! `seq` counts packets (+1 each), `timestamp` counts samples at 48 kHz (+960 per 20 ms frame).
//! Pure: no sockets here; `VoiceSession` and `GroupVoice` send these bytes (sealed by `crypto`) over UDP.

use anyhow::{ensure, Result};

pub const HEADER_LEN: usize = 8;
/// Keeps a packet well under a typical 1500-byte MTU even after the cipher's tag and UDP/IP headers.
pub const MAX_PAYLOAD: usize = 1200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoicePacket {
    pub seq: u32,
    pub timestamp: u32,
    pub payload: Vec<u8>,
}

impl VoicePacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.timestamp.to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<VoicePacket> {
        ensure!(bytes.len() >= HEADER_LEN, "voice packet too short ({} bytes)", bytes.len());
        ensure!(bytes.len() - HEADER_LEN <= MAX_PAYLOAD, "voice packet too long ({} bytes)", bytes.len());
        Ok(VoicePacket {
            seq: u32::from_be_bytes(bytes[0..4].try_into().unwrap()),
            timestamp: u32::from_be_bytes(bytes[4..8].try_into().unwrap()),
            payload: bytes[HEADER_LEN..].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_packet_round_trip_and_layout() {
        let p = VoicePacket { seq: 0x0102_0304, timestamp: 960, payload: vec![9, 8, 7] };
        let bytes = p.encode();
        assert_eq!(&bytes[..8], &[1, 2, 3, 4, 0, 0, 3, 192]);
        assert_eq!(VoicePacket::decode(&bytes).unwrap(), p);
        let empty = VoicePacket { seq: 1, timestamp: 2, payload: vec![] };
        assert_eq!(VoicePacket::decode(&empty.encode()).unwrap(), empty);
    }

    #[test]
    fn voice_packet_rejects_short_and_oversized() {
        assert!(VoicePacket::decode(&[0; 7]).is_err());
        assert!(VoicePacket::decode(&vec![0; HEADER_LEN + MAX_PAYLOAD]).is_ok());
        assert!(VoicePacket::decode(&vec![0; HEADER_LEN + MAX_PAYLOAD + 1]).is_err());
    }
}
