//! Video: frames, camera and screen capture, VP8 codec, packets, receiving and sessions. See `frame` for the shared frame type.

pub mod camera;
pub mod codec;
pub mod devices;
pub mod fanout;
pub mod frame;
pub mod group;
pub mod i420;
pub mod packet;
pub mod receiver;
pub mod screen;
pub mod session;
pub mod slot;
pub mod sources;
pub mod still;

use std::{
    marker::PhantomData,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context, Result};

/// A capture still opening on its own thread. `poll` it (never blocks). Dropping it
/// tells the thread to stop and does not wait; a stopped thread that is still opening leaves the slot alone.
#[cfg_attr(target_os = "android", allow(dead_code))] // no capture on Android
pub struct Opening<T> {
    pub(crate) stop: Arc<AtomicBool>,
    pub(crate) thread: Option<JoinHandle<()>>,
    pub(crate) opened: mpsc::Receiver<Result<(), String>>,
    pub(crate) since: Instant,
    pub(crate) timeout: Duration,
    /// Error texts: the source refused, or it did not answer within `timeout`.
    pub(crate) failed: &'static str,
    pub(crate) late: &'static str,
    pub(crate) build: fn(Arc<AtomicBool>, JoinHandle<()>) -> T,
}

impl<T> Opening<T> {
    /// `None` while still opening. Gives the result once; later calls report a failure.
    pub fn poll(&mut self) -> Option<Result<T>> {
        match self.opened.try_recv() {
            Err(mpsc::TryRecvError::Empty) if self.since.elapsed() < self.timeout => None,
            answer => Some(self.finish(answer.ok())),
        }
    }

    fn finish(&mut self, answer: Option<Result<(), String>>) -> Result<T> {
        match answer {
            Some(Ok(())) => {
                let thread = self.thread.take().context(self.failed)?;
                Ok((self.build)(self.stop.clone(), thread))
            }
            Some(Err(e)) => Err(anyhow!(e)).context(self.failed),
            None => {
                self.stop.store(true, Ordering::Relaxed);
                Err(anyhow!(self.late))
            }
        }
    }
}

impl<T> Drop for Opening<T> {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// A running capture: its thread fills a `FrameSlot` until `stop` or drop. Neither waits for the
/// thread (a read may hang): it releases the source once its current call returns.
/// `K` only tells the kinds of capture apart.
pub struct Worker<K> {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    kind: PhantomData<K>,
}

impl<K> Worker<K> {
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) fn new(stop: Arc<AtomicBool>, thread: JoinHandle<()>) -> Self {
        Worker { stop, thread: Some(thread), kind: PhantomData }
    }

    /// False once the capture ended by itself (camera lost, window closed) or was stopped.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread = None; // detached: joining would block the caller (the UI thread)
    }
}

impl<K> Drop for Worker<K> {
    fn drop(&mut self) {
        self.stop();
    }
}
