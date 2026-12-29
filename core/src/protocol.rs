//! Wire protocol: `Packet` enum + length-prefixed framing (u32 big-endian + postcard).
//!
//! Messages carry NO timestamp; the receiver stamps its own local time.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{identity::UserId, model::Profile};

/// Largest accepted frame body. File data must be chunked well below this.
pub const MAX_FRAME: usize = 1024 * 1024;
pub const FILE_CHUNK_SIZE: usize = 32 * 1024;
/// Longest chat message in bytes; well under `MAX_FRAME`, or it could never be sent.
pub const MAX_TEXT: usize = 256 * 1024;

/// Refuse a chat message that is too long to send.
pub fn check_text(text: &str) -> Result<()> {
    if text.len() > MAX_TEXT {
        bail!("message too long: {} KB, limit {} KB", text.len().div_ceil(1024), MAX_TEXT / 1024);
    }
    Ok(())
}

/// Capability bits of everything optional this build supports, announced in `Hello` (none yet).
pub const CAPS: u32 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallSignal {
    Ring { video: bool },
    Accept,
    Reject,
    Hangup,
    /// "My camera / screen share is now on (off)" during an active call. `Ring { video }` is the
    /// same statement for the start of the call.
    Video { on: bool },
}

/// Group call signals (see `group_call.rs`). Sent to the members of the group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupCallSignal {
    /// "I joined this group's call."
    Join,
    /// "I am in the call": the answer of someone already in it to a `Join`.
    Here,
    /// "I left the call."
    Leave,
    /// "My camera / screen share is now on (off)" (appended last).
    Video { on: bool },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Packet {
    /// First packet after the encrypted handshake.
    Hello { profile: Profile, caps: u32 },
    ProfileUpdate(Profile),
    /// `group: None` = direct message to the receiving peer.
    Text { id: Uuid, group: Option<Uuid>, text: String },
    /// Delivery acknowledgement for a `Text`.
    Ack { id: Uuid },
    FileOffer { id: Uuid, name: String, size: u64, sha256: [u8; 32] },
    FileResponse { id: Uuid, accept: bool },
    FileChunk { id: Uuid, seq: u32, data: Vec<u8> },
    FileDone { id: Uuid },
    Call { call_id: Uuid, signal: CallSignal },
    /// Group chat created/changed (also sent on every reconnect). Accepted only if `version` is newer.
    GroupInfo { id: Uuid, name: String, version: u64, members: Vec<UserId> },
    /// Sender leaves the group.
    GroupLeave { id: Uuid },
    /// Either side abandons file transfer `id` (appended last so older variants keep their wire numbers).
    FileCancel { id: Uuid },
    /// "Buzz": the sender nudges us. `group: None` = direct chat with the sender (appended last, wire-compatible).
    Nudge { group: Option<Uuid> },
    /// Voice call UDP setup (appended last). The caller sends it right after `Ring` with `secret: Some(..)`;
    /// the callee answers right after `Accept` with its own port and `secret: None`.
    CallKeys { call_id: Uuid, udp_port: u16, secret: Option<[u8; 32]> },
    /// Group call join / here / leave for `group` (appended last).
    GroupCall { group: Uuid, signal: GroupCallSignal },
    /// UDP setup of one group-call link, like `CallKeys`: the link's initiator sends `secret: Some(..)`,
    /// the other side answers with its own port and `secret: None` (appended last).
    GroupCallKeys { group: Uuid, udp_port: u16, secret: Option<[u8; 32]> },
    /// UDP port of the video session of a 1:1 call. Both sides send it once the call is active (the
    /// keys come from the call's `CallKeys` secret) (appended last).
    CallVideoPort { call_id: Uuid, udp_port: u16 },
    /// The receiver of a call's video lost a frame and wants the sender's next picture to be a keyframe
    /// (appended last).
    KeyframeRequest { call_id: Uuid },
    /// Group call video: "my UDP port for video with you" (sent after the audio keys, appended last).
    GroupCallVideoPort { group: Uuid, udp_port: u16 },
    /// The preview picture of file transfer `id` (lossy WebP, see `preview`), sent right after its
    /// `FileOffer` in direct chats (appended last).
    FilePreview { id: Uuid, webp: Vec<u8> },
    /// The sender accepted your request but all its send slots are busy: `ahead` = transfers waiting
    /// before yours. Sent once, right after the accept; data follows when a slot frees (appended last).
    FileQueued { id: Uuid, ahead: u32 },
    /// Sent right before the `FileOffer` `id` when the file is shared with group chat `group` (appended last).
    FileGroup { id: Uuid, group: Uuid },
    /// Typing indicator: the sender is typing (`typing: true`) or stopped, in the direct chat with us
    /// (`group: None`) or in group chat `group`. Live only, never saved (appended last).
    Typing { group: Option<Uuid>, typing: bool },
    /// Group mesh check, creator -> member: "try to reach these peers" (appended last).
    MeshProbe { id: Uuid, members: Vec<UserId> },
    /// Answer to `MeshProbe` `id`: for each tested peer, whether we reached it (appended last).
    MeshReport { id: Uuid, reached: Vec<(UserId, bool)> },
    /// The receiver of `FileOffer` `id` got it and shows it (the answer to it may come much later)
    /// (appended last).
    FileOfferAck { id: Uuid },
}

/// Encode one packet as `[len: u32 BE][postcard bytes]`.
pub fn encode_frame(packet: &Packet) -> Result<Vec<u8>> {
    let body = postcard::to_stdvec(packet)?;
    if body.len() > MAX_FRAME {
        bail!("packet too large: {} bytes", body.len());
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Try to decode one frame from the front of `buf`.
/// Returns `Ok(None)` if more bytes are needed, else the packet and bytes consumed.
pub fn decode_frame(buf: &[u8]) -> Result<Option<(Packet, usize)>> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len > MAX_FRAME {
        bail!("frame too large: {len} bytes");
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let packet = postcard::from_bytes(&buf[4..4 + len])?;
    Ok(Some((packet, 4 + len)))
}

// Plain (unencrypted) framing over a stream: only tests use it; the app frames through `secure`.
#[cfg(test)]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[cfg(test)]
pub async fn write_packet<W: AsyncWrite + Unpin>(w: &mut W, packet: &Packet) -> Result<()> {
    w.write_all(&encode_frame(packet)?).await?;
    w.flush().await?;
    Ok(())
}

#[cfg(test)]
pub async fn read_packet<R: AsyncRead + Unpin>(r: &mut R) -> Result<Packet> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME {
        bail!("frame too large: {len} bytes");
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(postcard::from_bytes(&body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{identity::UserId, model::Status};

    fn samples() -> Vec<Packet> {
        let id = Uuid::new_v4();
        let profile = Profile {
            id: UserId("AA:BB:CC:DD:EE:FF@amy".into()),
            name: "Amy".into(),
            avatar: None,
            status: Status::Online,
            role: None,
            display_name: String::new(),
        };
        vec![
            Packet::Hello { profile: profile.clone(), caps: CAPS },
            Packet::ProfileUpdate(profile),
            Packet::Text { id, group: None, text: "hello 👋".into() },
            Packet::Text { id, group: Some(Uuid::new_v4()), text: "group".into() },
            Packet::Ack { id },
            Packet::FileOffer { id, name: "a.txt".into(), size: 42, sha256: [7; 32] },
            Packet::FileResponse { id, accept: true },
            Packet::FileChunk { id, seq: 3, data: vec![9; FILE_CHUNK_SIZE] },
            Packet::FileDone { id },
            Packet::Call { call_id: id, signal: CallSignal::Ring { video: true } },
            Packet::GroupInfo {
                id,
                name: "Family".into(),
                version: 3,
                members: vec![UserId("a@x".into()), UserId("b@y".into())],
            },
            Packet::GroupLeave { id },
            Packet::FileCancel { id },
            Packet::FilePreview { id, webp: vec![1, 2, 3] },
            Packet::Nudge { group: None },
            Packet::Nudge { group: Some(id) },
            Packet::CallKeys { call_id: id, udp_port: 50_000, secret: Some([7; 32]) },
            Packet::GroupCall { group: id, signal: GroupCallSignal::Join },
            Packet::GroupCallKeys { group: id, udp_port: 50_001, secret: None },
            Packet::CallVideoPort { call_id: id, udp_port: 50_002 },
            Packet::KeyframeRequest { call_id: id },
            Packet::GroupCallVideoPort { group: id, udp_port: 50_003 },
            Packet::FileQueued { id, ahead: 2 },
            Packet::FileGroup { id, group: Uuid::new_v4() },
        ]
    }

    #[test]
    fn roundtrip_all_variants() {
        for p in samples() {
            let frame = encode_frame(&p).unwrap();
            let (back, used) = decode_frame(&frame).unwrap().unwrap();
            assert_eq!(p, back);
            assert_eq!(used, frame.len());
        }
    }

    #[test]
    fn partial_and_concatenated_frames() {
        let a = Packet::Ack { id: Uuid::new_v4() };
        let b = Packet::FileDone { id: Uuid::new_v4() };
        let mut buf = encode_frame(&a).unwrap();
        let first_len = buf.len();
        buf.extend(encode_frame(&b).unwrap());

        assert!(decode_frame(&buf[..3]).unwrap().is_none());
        assert!(decode_frame(&buf[..first_len - 1]).unwrap().is_none());
        let (p1, n1) = decode_frame(&buf).unwrap().unwrap();
        assert_eq!(p1, a);
        let (p2, _) = decode_frame(&buf[n1..]).unwrap().unwrap();
        assert_eq!(p2, b);
    }

    #[test]
    fn oversize_rejected() {
        let mut buf = ((MAX_FRAME + 1) as u32).to_be_bytes().to_vec();
        buf.extend([0; 8]);
        assert!(decode_frame(&buf).is_err());
    }

    #[tokio::test]
    async fn async_read_write() {
        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        for p in samples() {
            write_packet(&mut a, &p).await.unwrap();
            assert_eq!(read_packet(&mut b).await.unwrap(), p);
        }
    }
}
