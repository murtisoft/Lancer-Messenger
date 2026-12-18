//! Latest-frame slot: capture writes frames, a reader (encoder, UI timer) takes the newest one.
//! Only the newest frame is kept, so a slow reader skips frames instead of falling behind.
//! Cheap to clone (all clones share one slot); frames are shared as `Arc`, never copied.

use std::sync::{Arc, Mutex, MutexGuard};

use super::frame::Frame;

#[derive(Default)]
struct Inner {
    /// Number of frames put so far; the newest frame has this number (0 = nothing yet).
    seq: u64,
    frame: Option<Arc<Frame>>,
}

#[derive(Clone, Default)]
pub struct FrameSlot {
    inner: Arc<Mutex<Inner>>,
}

impl FrameSlot {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Store `frame` as the newest one (replacing the previous). Returns its sequence number.
    pub fn put(&self, frame: Frame) -> u64 {
        let mut s = self.lock();
        s.seq += 1;
        s.frame = Some(Arc::new(frame));
        s.seq
    }

    /// The newest frame with its sequence number, if any.
    pub fn latest(&self) -> Option<(u64, Arc<Frame>)> {
        let s = self.lock();
        s.frame.clone().map(|f| (s.seq, f))
    }

    /// The newest frame if it is newer than `seen` (the last sequence number the reader handled).
    pub fn take_newer(&self, seen: u64) -> Option<(u64, Arc<Frame>)> {
        self.latest().filter(|(seq, _)| *seq > seen)
    }

    /// Sequence number of the newest frame (0 before the first).
    pub fn seq(&self) -> u64 {
        self.lock().seq
    }

    /// Drop the stored frame (capture stopped); the sequence keeps counting.
    pub fn clear(&self) {
        self.lock().frame = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(v: u8) -> Frame {
        Frame::solid(2, 2, [v, v, v]).unwrap()
    }

    #[test]
    fn empty_slot_has_nothing() {
        let s = FrameSlot::new();
        assert_eq!(s.seq(), 0);
        assert!(s.latest().is_none());
        assert!(s.take_newer(0).is_none());
    }

    #[test]
    fn put_counts_up_and_latest_is_the_newest() {
        let s = FrameSlot::new();
        assert_eq!((s.put(frame(1)), s.put(frame(2))), (1, 2));
        let (seq, f) = s.latest().unwrap();
        assert_eq!((seq, f.pixel(0, 0)), (2, Some([2, 2, 2])));
    }

    #[test]
    fn take_newer_skips_old_frames_and_never_repeats() {
        let s = FrameSlot::new();
        for v in 1..=3 {
            s.put(frame(v));
        }
        let (seq, f) = s.take_newer(0).unwrap();
        assert_eq!((seq, f.pixel(0, 0)), (3, Some([3, 3, 3])), "a slow reader gets only the newest");
        assert!(s.take_newer(seq).is_none(), "nothing new since");
        s.put(frame(4));
        assert_eq!(s.take_newer(seq).unwrap().0, 4);
    }

    #[test]
    fn clones_share_one_slot_and_frames_are_shared_not_copied() {
        let (writer, reader) = (FrameSlot::new(), FrameSlot::new());
        let reader_a = writer.clone();
        writer.put(frame(7));
        assert_eq!(reader_a.seq(), 1);
        assert!(reader.latest().is_none(), "a separate slot stays empty");
        let (a, b) = (reader_a.latest().unwrap().1, writer.latest().unwrap().1);
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn clear_drops_the_frame_but_the_sequence_keeps_counting() {
        let s = FrameSlot::new();
        s.put(frame(1));
        s.clear();
        assert!(s.latest().is_none());
        assert_eq!(s.seq(), 1);
        assert_eq!(s.put(frame(2)), 2);
    }

    #[test]
    fn a_writer_thread_and_a_reader_see_ordered_frames() {
        let s = FrameSlot::new();
        let writer = s.clone();
        let t = std::thread::spawn(move || (1..=200u8).for_each(|v| { writer.put(frame(v)); }));
        let mut seen = 0;
        while seen < 200 {
            if let Some((seq, f)) = s.take_newer(seen) {
                assert!(seq > seen);
                assert_eq!(f.pixel(0, 0), Some([seq as u8; 3]), "frame matches its number");
                seen = seq;
            }
        }
        t.join().unwrap();
    }
}
