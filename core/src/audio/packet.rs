//! Voice packet layout (before encryption): `[seq: u32 BE][timestamp: u32 BE][opus payload]`.
//! `seq` counts packets (+1 each), `timestamp` counts samples at 48 kHz (+960 per 20 ms frame).
//! Pure: no sockets here; `VoiceSession` and `GroupVoice` send these bytes (sealed by `crypto`) over UDP.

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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_packet_layout() {
        let p = VoicePacket { seq: 0x0102_0304, timestamp: 960, payload: vec![9, 8, 7] };
        let bytes = p.encode();
        assert_eq!(&bytes[..8], &[1, 2, 3, 4, 0, 0, 3, 192]);
    }
}
