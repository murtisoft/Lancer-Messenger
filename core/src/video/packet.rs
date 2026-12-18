//! Video packets (before encryption): an encoded frame (JPEG, VP8) is cut into chunks that each fit one UDP packet
//! (<= `MAX_PACKET_LEN` bytes with the header), and the `Reassembler` puts them back together.
//! Layout: `[frame_id: u32 BE][index: u16 BE][count: u16 BE][codec: u8][flags: u8][chunk bytes]`;
//! flags bit 0 = keyframe (all chunks of a frame carry the same codec and flags).
//! Pure: no sockets, no clock. UDP loses and reorders packets, so a frame with a missing chunk is
//! simply dropped; only complete frames come out, and never an older one after a newer one.

use anyhow::{ensure, Result};

pub const HEADER_LEN: usize = 10;
/// Codec ids on the wire.
pub const CODEC_JPEG: u8 = 1;
pub const CODEC_VP8: u8 = 2;
const FLAG_KEY: u8 = 1;
/// Largest encoded packet (the cipher's tag and UDP/IP headers still fit a 1500-byte MTU).
pub const MAX_PACKET_LEN: usize = 1200;
pub const MAX_CHUNK: usize = MAX_PACKET_LEN - HEADER_LEN;
/// Largest JPEG we split or reassemble (a peer must not make us allocate without limit).
pub const MAX_FRAME_BYTES: usize = 1 << 20;
pub const MAX_CHUNKS: usize = MAX_FRAME_BYTES.div_ceil(MAX_CHUNK);
/// How many half-received frames the `Reassembler` keeps by default.
pub const DEFAULT_MAX_PENDING: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoPacket {
    /// Counts frames (+1 each, wraps around).
    pub frame_id: u32,
    /// Position of this chunk, `0..count`.
    pub index: u16,
    /// Number of chunks of the frame (at least 1).
    pub count: u16,
    /// `CODEC_JPEG` or `CODEC_VP8`.
    pub codec: u8,
    /// The frame can be decoded without earlier frames.
    pub keyframe: bool,
    pub chunk: Vec<u8>,
}

/// A reassembled frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assembled {
    pub frame_id: u32,
    pub codec: u8,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

impl VideoPacket {
    fn is_valid(&self) -> bool {
        matches!(self.codec, CODEC_JPEG | CODEC_VP8) && self.count >= 1 && self.count as usize <= MAX_CHUNKS && self.index < self.count && !self.chunk.is_empty() && self.chunk.len() <= MAX_CHUNK
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.chunk.len());
        out.extend_from_slice(&self.frame_id.to_be_bytes());
        out.extend_from_slice(&self.index.to_be_bytes());
        out.extend_from_slice(&self.count.to_be_bytes());
        out.push(self.codec);
        out.push(if self.keyframe { FLAG_KEY } else { 0 });
        out.extend_from_slice(&self.chunk);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<VideoPacket> {
        ensure!(bytes.len() > HEADER_LEN, "video packet too short ({} bytes)", bytes.len());
        ensure!(bytes.len() <= MAX_PACKET_LEN, "video packet too long ({} bytes)", bytes.len());
        let p = VideoPacket {
            frame_id: u32::from_be_bytes(bytes[0..4].try_into().unwrap()),
            index: u16::from_be_bytes(bytes[4..6].try_into().unwrap()),
            count: u16::from_be_bytes(bytes[6..8].try_into().unwrap()),
            codec: bytes[8],
            keyframe: bytes[9] & FLAG_KEY != 0,
            chunk: bytes[HEADER_LEN..].to_vec(),
        };
        ensure!(p.is_valid(), "bad video packet (codec {}, chunk {} of {})", p.codec, p.index, p.count);
        Ok(p)
    }
}

/// Cut one encoded frame into packets (all full except the last). Empty or oversized data is refused.
pub fn split_frame(frame_id: u32, codec: u8, keyframe: bool, data: &[u8]) -> Result<Vec<VideoPacket>> {
    ensure!(matches!(codec, CODEC_JPEG | CODEC_VP8), "unknown video codec {codec}");
    ensure!(!data.is_empty(), "cannot send an empty frame");
    ensure!(data.len() <= MAX_FRAME_BYTES, "frame is too big ({} bytes, limit {MAX_FRAME_BYTES})", data.len());
    let count = data.len().div_ceil(MAX_CHUNK) as u16;
    Ok(data
        .chunks(MAX_CHUNK)
        .enumerate()
        .map(|(i, c)| VideoPacket { frame_id, index: i as u16, count, codec, keyframe, chunk: c.to_vec() })
        .collect())
}

/// `a` is later than `b` (frame ids wrap, so compare the distance, not the values).
pub fn is_newer(a: u32, b: u32) -> bool {
    a != b && a.wrapping_sub(b) < 1 << 31
}

struct Partial {
    frame_id: u32,
    codec: u8,
    keyframe: bool,
    chunks: Vec<Option<Vec<u8>>>,
    got: usize,
}

/// Collects packets into frames. Keeps at most `max_pending` unfinished frames; when a frame
/// completes, every older unfinished frame is dropped (its missing chunks will not matter any more).
pub struct Reassembler {
    max_pending: usize,
    pending: Vec<Partial>,
    last_done: Option<u32>,
    dropped: u64,
    loss: bool,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_PENDING)
    }
}

impl Reassembler {
    pub fn new(max_pending: usize) -> Self {
        Reassembler { max_pending: max_pending.max(1), pending: Vec::new(), last_done: None, dropped: 0, loss: false }
    }

    /// Frames that never completed (superseded by a newer frame or pushed out by newer ones).
    pub fn dropped_frames(&self) -> u64 {
        self.dropped
    }

    /// True once if a frame was lost since the last call (dropped half-received, or its id never showed up
    /// between two finished frames). The receiver then asks for a keyframe.
    pub fn take_loss(&mut self) -> bool {
        std::mem::take(&mut self.loss)
    }

    /// Feed one packet. Returns the frame when this packet completes it.
    /// Duplicates, invalid packets, and packets of frames older than the last finished one are ignored.
    pub fn push_frame(&mut self, p: VideoPacket) -> Option<Assembled> {
        if !p.is_valid() || self.last_done.is_some_and(|done| !is_newer(p.frame_id, done)) {
            return None;
        }
        let at = match self.pending.iter().position(|f| f.frame_id == p.frame_id) {
            Some(i) => i,
            None => {
                if self.pending.len() >= self.max_pending {
                    let oldest = (0..self.pending.len()).fold(0, |o, i| if is_newer(self.pending[o].frame_id, self.pending[i].frame_id) { i } else { o });
                    if is_newer(self.pending[oldest].frame_id, p.frame_id) {
                        return None; // older than everything we keep: not worth a slot
                    }
                    self.pending.remove(oldest);
                    self.dropped += 1;
                    self.loss = true;
                }
                self.pending.push(Partial { frame_id: p.frame_id, codec: p.codec, keyframe: p.keyframe, chunks: vec![None; p.count as usize], got: 0 });
                self.pending.len() - 1
            }
        };
        let f = &mut self.pending[at];
        if f.chunks.len() != p.count as usize || f.codec != p.codec || f.keyframe != p.keyframe || f.chunks[p.index as usize].is_some() {
            return None; // disagrees about count, codec or flags, or a duplicate
        }
        f.chunks[p.index as usize] = Some(p.chunk);
        f.got += 1;
        if f.got < f.chunks.len() {
            return None;
        }
        let done = self.pending.remove(at);
        if self.last_done.is_some_and(|prev| done.frame_id != prev.wrapping_add(1)) {
            self.loss = true;
        }
        self.last_done = Some(done.frame_id);
        let before = self.pending.len();
        self.pending.retain(|o| is_newer(o.frame_id, done.frame_id));
        self.dropped += (before - self.pending.len()) as u64;
        self.loss |= before != self.pending.len();
        Some(Assembled { frame_id: done.frame_id, codec: done.codec, keyframe: done.keyframe, data: done.chunks.into_iter().flatten().flatten().collect() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// JPEG frames, as the old `split` made them.
    fn split(frame_id: u32, data: &[u8]) -> Result<Vec<VideoPacket>> {
        split_frame(frame_id, CODEC_JPEG, true, data)
    }

    /// `push_frame` without the codec info: `(frame_id, bytes)`.
    trait PushPlain {
        fn push(&mut self, p: VideoPacket) -> Option<(u32, Vec<u8>)>;
    }

    impl PushPlain for Reassembler {
        fn push(&mut self, p: VideoPacket) -> Option<(u32, Vec<u8>)> {
            self.push_frame(p).map(|a| (a.frame_id, a.data))
        }
    }

    fn data(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 % 251) as u8).collect()
    }

    /// Feed every packet; the frame it completes (there is at most one).
    fn feed(r: &mut Reassembler, packets: impl IntoIterator<Item = VideoPacket>) -> Option<(u32, Vec<u8>)> {
        packets.into_iter().filter_map(|p| r.push(p)).last()
    }

    /// Evens first, then odds, each reversed: a fixed "random" order.
    fn shuffled(mut v: Vec<VideoPacket>) -> Vec<VideoPacket> {
        let odds: Vec<_> = v.iter().skip(1).step_by(2).cloned().collect();
        v = v.into_iter().step_by(2).collect();
        v.reverse();
        v.extend(odds.into_iter().rev());
        v
    }

    #[test]
    fn split_makes_full_chunks_and_a_short_last_one() {
        assert_eq!(split(1, &data(1)).unwrap().len(), 1);
        assert_eq!(split(1, &data(MAX_CHUNK)).unwrap().len(), 1);
        let p = split(9, &data(MAX_CHUNK * 2 + 5)).unwrap();
        assert_eq!(p.len(), 3);
        assert_eq!(p.iter().map(|p| p.chunk.len()).collect::<Vec<_>>(), vec![MAX_CHUNK, MAX_CHUNK, 5]);
        assert!(p.iter().enumerate().all(|(i, p)| p.frame_id == 9 && p.index as usize == i && p.count == 3));
        assert!(p.iter().all(|p| p.encode().len() <= MAX_PACKET_LEN));
    }

    #[test]
    fn split_refuses_empty_and_oversized_frames() {
        assert!(split(1, &[]).is_err());
        assert!(split(1, &vec![0; MAX_FRAME_BYTES + 1]).is_err());
        let biggest = split(1, &vec![1; MAX_FRAME_BYTES]).unwrap();
        assert_eq!(biggest.len(), MAX_CHUNKS);
        assert!(MAX_CHUNKS <= u16::MAX as usize);
    }

    #[test]
    fn packet_layout_and_round_trip() {
        let p = VideoPacket { frame_id: 0x0102_0304, index: 5, count: 9, codec: CODEC_JPEG, keyframe: false, chunk: vec![0xAA, 0xBB] };
        let bytes = p.encode();
        assert_eq!(bytes, vec![1, 2, 3, 4, 0, 5, 0, 9, 1, 0, 0xAA, 0xBB]);
        assert_eq!(VideoPacket::decode(&bytes).unwrap(), p);
    }

    #[test]
    fn decode_rejects_bad_packets() {
        let ok = VideoPacket { frame_id: 1, index: 0, count: 1, codec: CODEC_JPEG, keyframe: false, chunk: vec![1] };
        assert!(VideoPacket::decode(&ok.encode()).is_ok());
        assert!(VideoPacket::decode(&[0; HEADER_LEN]).is_err(), "no chunk bytes");
        assert!(VideoPacket::decode(&[]).is_err());
        assert!(VideoPacket::decode(&vec![1; MAX_PACKET_LEN + 1]).is_err(), "too long");
        for (index, count) in [(1, 1), (5, 3), (0, 0), (0, MAX_CHUNKS as u16 + 1)] {
            let bad = VideoPacket { frame_id: 1, index, count, codec: CODEC_JPEG, keyframe: false, chunk: vec![1] };
            assert!(VideoPacket::decode(&bad.encode()).is_err(), "{index} of {count}");
        }
    }

    #[test]
    fn frame_comes_out_whole_in_order_reversed_and_shuffled() {
        let jpeg = data(100_000);
        let packets = split(7, &jpeg).unwrap();
        assert!(packets.len() > 50);
        let reversed: Vec<_> = packets.iter().cloned().rev().collect();
        for order in [packets.clone(), reversed, shuffled(packets)] {
            let mut r = Reassembler::default();
            assert_eq!(feed(&mut r, order), Some((7, jpeg.clone())));
            assert_eq!((r.pending.len(), r.dropped_frames()), (0, 0));
        }
    }

    #[test]
    fn nothing_comes_out_before_the_last_chunk() {
        let mut r = Reassembler::default();
        let mut packets = split(1, &data(MAX_CHUNK * 3)).unwrap();
        let last = packets.pop().unwrap();
        assert_eq!(feed(&mut r, packets), None);
        assert_eq!(r.pending.len(), 1);
        assert!(r.push(last).is_some());
    }

    #[test]
    fn duplicate_chunks_do_not_complete_a_frame_or_break_it() {
        let mut r = Reassembler::default();
        let packets = split(1, &data(MAX_CHUNK * 2)).unwrap();
        assert!(r.push(packets[0].clone()).is_none());
        assert!(r.push(packets[0].clone()).is_none(), "the same chunk twice is not two chunks");
        assert_eq!(r.push(packets[1].clone()).map(|(id, d)| (id, d.len())), Some((1, MAX_CHUNK * 2)));
        assert!(feed(&mut r, packets).is_none(), "a finished frame is not delivered twice");
    }

    #[test]
    fn a_lost_chunk_loses_the_frame_and_the_next_frame_still_plays() {
        let mut r = Reassembler::default();
        let mut one = split(1, &data(MAX_CHUNK * 3)).unwrap();
        one.remove(1); // chunk 1 never arrives
        assert_eq!(feed(&mut r, one), None);
        let two = data(5000);
        assert_eq!(feed(&mut r, split(2, &two).unwrap()), Some((2, two)));
        assert_eq!((r.pending.len(), r.dropped_frames()), (0, 1), "frame 1 was given up");
    }

    #[test]
    fn a_late_older_frame_is_ignored_after_a_newer_one_finished() {
        let mut r = Reassembler::default();
        let (older, newer) = (split(4, &data(MAX_CHUNK * 2)).unwrap(), split(5, &data(100)).unwrap());
        r.push(older[0].clone()); // frame 4 half there
        assert!(feed(&mut r, newer).is_some()); // 5 completes: 4 is dropped
        assert!(r.push(older[1].clone()).is_none(), "frame 4 must not come out after 5");
        assert_eq!((r.pending.len(), r.dropped_frames()), (0, 1));
        assert!(feed(&mut r, split(3, &data(10)).unwrap()).is_none(), "even a complete frame 3 is stale");
    }

    #[test]
    fn interleaved_frames_deliver_the_one_that_finishes_first() {
        let mut r = Reassembler::default();
        let (a, b) = (split(1, &data(MAX_CHUNK * 2)).unwrap(), split(2, &data(MAX_CHUNK * 2)).unwrap());
        let mut out = Vec::new();
        for p in [a[0].clone(), b[0].clone(), b[1].clone(), a[1].clone()] {
            out.extend(r.push(p).map(|(id, _)| id));
        }
        assert_eq!(out, vec![2], "frame 1 finished too late to be shown");
        assert_eq!(r.dropped_frames(), 1);
    }

    #[test]
    fn too_many_unfinished_frames_push_out_the_oldest() {
        let mut r = Reassembler::new(2);
        let first_chunk = |id| split(id, &data(MAX_CHUNK * 2)).unwrap().remove(0);
        for id in 1..=3 {
            r.push(first_chunk(id));
        }
        assert_eq!((r.pending.len(), r.dropped_frames()), (2, 1), "frame 1 was pushed out");
        r.push(first_chunk(0)); // older than everything we keep
        assert_eq!((r.pending.len(), r.dropped_frames()), (2, 1), "frame 0 is not worth a slot");
    }

    #[test]
    fn frame_ids_wrap_around() {
        assert!(is_newer(1, 0) && !is_newer(0, 1) && !is_newer(5, 5));
        assert!(is_newer(0, u32::MAX) && !is_newer(u32::MAX, 0), "0 follows u32::MAX");
        let mut r = Reassembler::default();
        assert!(feed(&mut r, split(u32::MAX, &data(10)).unwrap()).is_some());
        assert!(feed(&mut r, split(0, &data(10)).unwrap()).is_some(), "the id after u32::MAX is newer");
        assert!(feed(&mut r, split(u32::MAX, &data(10)).unwrap()).is_none());
    }

    #[test]
    fn disagreeing_or_invalid_packets_are_ignored() {
        let mut r = Reassembler::default();
        let two = split(1, &data(MAX_CHUNK * 2)).unwrap();
        r.push(two[0].clone());
        let liar = VideoPacket { frame_id: 1, index: 1, count: 3, codec: CODEC_JPEG, keyframe: false, chunk: vec![1] };
        assert!(r.push(liar).is_none(), "same frame, other chunk count");
        let outside = VideoPacket { frame_id: 1, index: 9, count: 2, codec: CODEC_JPEG, keyframe: false, chunk: vec![1] };
        assert!(r.push(outside).is_none());
        assert!(r.push(two[1].clone()).is_some(), "the honest chunks still complete the frame");
    }

    fn whole(id: u32, keyframe: bool) -> VideoPacket {
        split_frame(id, CODEC_VP8, keyframe, &[1, 2, 3]).unwrap().remove(0)
    }

    #[test]
    fn codec_and_keyframe_flag_survive_split_and_merge() {
        let data: Vec<u8> = (0..3000).map(|i| i as u8).collect();
        for key in [true, false] {
            let packets = split_frame(9, CODEC_VP8, key, &data).unwrap();
            assert!(packets.len() > 1);
            let mut r = Reassembler::default();
            let mut got = None;
            for p in packets {
                if let Some(a) = r.push_frame(VideoPacket::decode(&p.encode()).unwrap()) {
                    got = Some(a);
                }
            }
            assert_eq!(got, Some(Assembled { frame_id: 9, codec: CODEC_VP8, keyframe: key, data: data.clone() }));
        }
    }

    #[test]
    fn unknown_codec_is_refused() {
        assert!(split_frame(1, 9, false, &[1]).is_err());
        let mut bytes = whole(1, false).encode();
        bytes[8] = 0;
        assert!(VideoPacket::decode(&bytes).is_err());
    }

    #[test]
    fn frame_id_gap_is_reported_as_loss_once() {
        let mut r = Reassembler::default();
        assert!(r.push_frame(whole(0, true)).is_some());
        assert!(r.push_frame(whole(1, false)).is_some());
        assert!(!r.take_loss());
        assert!(r.push_frame(whole(3, false)).is_some());
        assert!(r.take_loss());
        assert!(!r.take_loss());
    }

    #[test]
    fn abandoned_partial_frame_is_reported_as_loss() {
        let mut r = Reassembler::default();
        let two = split_frame(5, CODEC_VP8, false, &vec![7u8; MAX_CHUNK + 1]).unwrap();
        assert!(r.push_frame(two[0].clone()).is_none());
        assert!(r.push_frame(whole(6, false)).is_some());
        assert!(r.take_loss());
    }
}
