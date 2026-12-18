//! Encode once, send to many: a `Fanout` owns the VP8 encoder and the frame counter of one outgoing
//! video stream. `encode` turns a picture into `Outgoing` packets (built once); every link (one per
//! remote peer) seals the same packets with its own `VideoKeys` and sends them from its own socket.

use anyhow::Result;

use super::{
    codec::Encoder,
    frame::Frame,
    i420::I420,
    packet::{split_frame, VideoPacket, CODEC_VP8},
    session::VideoKeys,
};

/// One encoded picture, cut into packets, ready to be sealed per link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub frame_id: u32,
    pub keyframe: bool,
    pub packets: Vec<VideoPacket>,
}

impl Outgoing {
    /// The datagrams for one link. A packet that fails to seal is skipped (the receiver treats it as lost).
    pub fn seal(&self, keys: &VideoKeys) -> Vec<Vec<u8>> {
        self.packets
            .iter()
            .filter_map(|p| match keys.seal(p) {
                Ok(b) => Some(b),
                Err(e) => {
                    tracing::warn!("video send failed: {e:#}");
                    None
                }
            })
            .collect()
    }
}

pub struct Fanout {
    encoder: Encoder,
    width: u32,
    height: u32,
    frame_id: u32,
}

impl Fanout {
    /// Canvas size (even numbers); pictures of other sizes are letterboxed into it.
    pub fn new(width: u32, height: u32) -> Result<Fanout> {
        Ok(Fanout { encoder: Encoder::new(width, height)?, width, height, frame_id: 0 })
    }

    /// Encode `frame`; `force_key` makes it a keyframe. `None` = the rate control dropped it
    /// (nothing is sent and the frame id does not advance).
    pub fn encode(&mut self, frame: &Frame, force_key: bool) -> Result<Option<Outgoing>> {
        let pic = I420::from_frame(frame, self.width, self.height);
        let Some(e) = self.encoder.encode(&pic, force_key)? else { return Ok(None) };
        let packets = split_frame(self.frame_id, CODEC_VP8, e.keyframe, &e.data)?;
        let out = Outgoing { frame_id: self.frame_id, keyframe: e.keyframe, packets };
        self.frame_id = self.frame_id.wrapping_add(1);
        Ok(Some(out))
    }
}
