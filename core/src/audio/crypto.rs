//! Voice packet encryption (ChaCha20-Poly1305).
//!
//! The Noise handshake hash is NOT secret (an eavesdropper can compute it), so the voice key does
//! not come from it. Instead the caller makes a random 32-byte secret and sends it to the callee
//! inside an already-encrypted call packet (`Packet::CallKeys` / `Packet::GroupCallKeys`). Both sides then derive two keys from it
//! with HKDF-SHA256, one per direction, so the same sequence number is never used twice with one key.
//!
//! Wire format: `[seq u32][timestamp u32]` (as in `VoicePacket`, authenticated but readable)
//! followed by the encrypted payload and its 16-byte tag. A sender must never reuse a `seq`.

use anyhow::{anyhow, ensure, Result};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Key, Nonce,
};
use hkdf::Hkdf;
use sha2::Sha256;
use uuid::Uuid;

use super::packet::{VoicePacket, HEADER_LEN, MAX_PAYLOAD};

pub const SECRET_LEN: usize = 32;
const TAG_LEN: usize = 16;
const SALT: &[u8] = b"lancer-voice-v1";

/// Fresh random call secret (two random UUIDv4 = 244 random bits from the OS generator).
pub fn new_secret() -> [u8; SECRET_LEN] {
    let mut s = [0u8; SECRET_LEN];
    s[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    s[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    s
}

/// The two directional ciphers of one call, seen from one side.
pub struct VoiceKeys {
    send: ChaCha20Poly1305,
    recv: ChaCha20Poly1305,
}

impl VoiceKeys {
    /// `is_caller`: we started the call (we send with the caller->callee key).
    pub fn derive(secret: &[u8; SECRET_LEN], is_caller: bool) -> VoiceKeys {
        let hk = Hkdf::<Sha256>::new(Some(SALT), secret);
        let key = |info: &[u8]| {
            let mut k = [0u8; 32];
            hk.expand(info, &mut k).expect("32 bytes is a valid HKDF output length");
            ChaCha20Poly1305::new(Key::from_slice(&k))
        };
        let (c2c, c2e) = (key(b"caller->callee"), key(b"callee->caller"));
        if is_caller {
            VoiceKeys { send: c2c, recv: c2e }
        } else {
            VoiceKeys { send: c2e, recv: c2c }
        }
    }

    /// Encrypt one packet for sending.
    pub fn seal(&self, packet: &VoicePacket) -> Result<Vec<u8>> {
        let mut out = packet.encode(); // header + plaintext payload
        let header: [u8; HEADER_LEN] = out[..HEADER_LEN].try_into().unwrap();
        let sealed = self
            .send
            .encrypt(&nonce(packet.seq), Payload { msg: &packet.payload, aad: &header })
            .map_err(|_| anyhow!("voice encryption failed"))?;
        out.truncate(HEADER_LEN);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    /// Check and decrypt a received packet; fails if it was altered or made with another key.
    pub fn open(&self, bytes: &[u8]) -> Result<VoicePacket> {
        ensure!(bytes.len() >= HEADER_LEN + TAG_LEN, "voice packet too short ({} bytes)", bytes.len());
        ensure!(bytes.len() <= HEADER_LEN + MAX_PAYLOAD + TAG_LEN, "voice packet too long ({} bytes)", bytes.len());
        let (header, body) = bytes.split_at(HEADER_LEN);
        let seq = u32::from_be_bytes(header[0..4].try_into().unwrap());
        let timestamp = u32::from_be_bytes(header[4..8].try_into().unwrap());
        let payload = self
            .recv
            .decrypt(&nonce(seq), Payload { msg: body, aad: header })
            .map_err(|_| anyhow!("voice packet failed authentication"))?;
        Ok(VoicePacket { seq, timestamp, payload })
    }
}

/// 12-byte nonce: 8 zero bytes then the sequence number.
fn nonce(seq: u32) -> Nonce {
    let mut n = [0u8; 12];
    n[8..].copy_from_slice(&seq.to_be_bytes());
    *Nonce::from_slice(&n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(seq: u32) -> VoicePacket {
        VoicePacket { seq, timestamp: seq * 960, payload: vec![1, 2, 3, 4, 5] }
    }

    fn pair() -> (VoiceKeys, VoiceKeys) {
        let secret = new_secret();
        (VoiceKeys::derive(&secret, true), VoiceKeys::derive(&secret, false))
    }

    #[test]
    fn voice_crypto_round_trip_both_directions() {
        let (caller, callee) = pair();
        assert_eq!(callee.open(&caller.seal(&packet(7)).unwrap()).unwrap(), packet(7));
        assert_eq!(caller.open(&callee.seal(&packet(8)).unwrap()).unwrap(), packet(8));
    }

    #[test]
    fn voice_crypto_hides_the_payload_and_adds_a_tag() {
        let (caller, _) = pair();
        let sealed = caller.seal(&packet(1)).unwrap();
        assert_eq!(sealed.len(), HEADER_LEN + 5 + TAG_LEN);
        assert!(!sealed.windows(5).any(|w| w == [1, 2, 3, 4, 5]));
        assert_ne!(sealed[HEADER_LEN..], caller.seal(&packet(2)).unwrap()[HEADER_LEN..]);
    }

    #[test]
    fn voice_crypto_rejects_tampering_wrong_key_and_own_direction() {
        let (caller, callee) = pair();
        let sealed = caller.seal(&packet(3)).unwrap();
        for i in [0, 5, HEADER_LEN, sealed.len() - 1] {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert!(callee.open(&bad).is_err(), "flipping byte {i} must fail");
        }
        assert!(callee.open(&sealed[..HEADER_LEN + 3]).is_err());
        let stranger = VoiceKeys::derive(&new_secret(), false);
        assert!(stranger.open(&sealed).is_err());
        assert!(caller.open(&sealed).is_err(), "a side cannot open what it sent");
    }

    #[test]
    fn voice_crypto_rejects_an_oversized_payload() {
        let (caller, callee) = pair();
        let sized = |n| caller.seal(&VoicePacket { seq: n as u32, timestamp: 0, payload: vec![0; n] }).unwrap();
        assert!(callee.open(&sized(MAX_PAYLOAD)).is_ok());
        assert!(callee.open(&sized(MAX_PAYLOAD + 1)).is_err());
    }
}
