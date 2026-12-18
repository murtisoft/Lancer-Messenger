//! Speaker playback with `cpal`: the voice of a call (`set_source`, interleaved stereo 48 kHz f32) is played
//! on the chosen output device (resampled, and mapped to the device's channels if it needs it); no source = silence.
//! Keep the `Speaker` on the thread that created it; `SpeakerHandle` can go anywhere.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use anyhow::{Context, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    SampleFormat, SizedSample, Stream,
};

use super::util::{RingBuffer, StereoResampler, SAMPLE_RATE};

/// Half a second of stereo: the ring between the source and the sound card.
const BUFFER_SAMPLES: usize = SAMPLE_RATE as usize;

/// Where the speaker gets its next 20 ms of voice from (interleaved stereo 48 kHz): `None` = silence for now.
type Source = Box<dyn FnMut() -> Option<Vec<f32>> + Send>;

/// Fill `out` from the ring, first topping the ring up from `next` frame by frame (only as much as is needed,
/// so the playout runs at the sound card's pace). Returns how many samples were taken; the rest stays silent.
fn pull(ring: &mut RingBuffer<f32>, out: &mut [f32], next: &mut Source) -> usize {
    while ring.len() < out.len() {
        match next() {
            Some(frame) if !frame.is_empty() => {
                ring.push_slice(&frame);
            }
            _ => break,
        }
    }
    ring.pop_slice(out)
}

/// Cheap to clone; shared between the writer and the playback callback.
#[derive(Clone)]
pub struct SpeakerHandle {
    samples: Arc<Mutex<RingBuffer<f32>>>,
    /// The voice of the call: pulled by the sound card's callback, so the card's clock paces the playout.
    source: Arc<Mutex<Option<Source>>>,
}

impl Default for SpeakerHandle {
    fn default() -> Self {
        SpeakerHandle::new()
    }
}

impl SpeakerHandle {
    pub fn new() -> SpeakerHandle {
        SpeakerHandle { samples: Arc::new(Mutex::new(RingBuffer::new(BUFFER_SAMPLES))), source: Arc::new(Mutex::new(None)) }
    }

    /// From now on the sound card asks `next` for a 20 ms frame whenever it needs audio (called on the audio
    /// thread: keep it quick). Replaces any earlier source and drops what was queued.
    pub fn set_source(&self, next: impl FnMut() -> Option<Vec<f32>> + Send + 'static) {
        self.samples.lock().unwrap().clear();
        *self.source.lock().unwrap() = Some(Box::new(next));
    }

    /// The call is over: stop asking for voice, drop what was queued.
    pub fn clear_source(&self) {
        *self.source.lock().unwrap() = None;
        self.samples.lock().unwrap().clear();
    }
}

/// A running playback; dropping it stops the sound.
pub struct Speaker {
    _stream: Stream,
    handle: SpeakerHandle,
    pub device_name: String,
    /// Set by the stream's error callback (device unplugged...).
    failed: Arc<AtomicBool>,
}

/// Names of the output devices cpal can see.
pub fn output_device_names() -> Vec<String> {
    cpal::default_host().output_devices().map(|d| d.filter_map(|d| d.name().ok()).collect()).unwrap_or_default()
}

pub fn has_default_output() -> bool {
    cpal::default_host().default_output_device().is_some()
}

impl Speaker {
    /// Play on the output device called `name` (the default one for `None`), taking the audio from an
    /// existing `handle`, so writers keep working when the device is swapped during a call.
    pub fn open_on(handle: SpeakerHandle, name: Option<&str>) -> Result<Speaker> {
        let host = cpal::default_host();
        let device = match name {
            Some(n) => host.output_devices()?.find(|d| d.name().is_ok_and(|x| x == n)).with_context(|| format!("speaker {n} not found"))?,
            None => host.default_output_device().context("no speaker found")?,
        };
        let device_name = device.name().unwrap_or_else(|_| "unknown".into());
        let config = device.default_output_config().context("cannot read the speaker settings")?;
        let failed = Arc::new(AtomicBool::new(false));
        let stream = match config.sample_format() {
            SampleFormat::F32 => build::<f32>(&device, &config.into(), &handle, &failed)?,
            SampleFormat::I16 => build::<i16>(&device, &config.into(), &handle, &failed)?,
            SampleFormat::U16 => build::<u16>(&device, &config.into(), &handle, &failed)?,
            other => anyhow::bail!("unsupported speaker sample format {other:?}"),
        };
        stream.play().context("cannot start the speaker")?;
        Ok(Speaker { _stream: stream, handle, device_name, failed })
    }

    /// The stream reported an error (the device is probably gone).
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    pub fn handle(&self) -> SpeakerHandle {
        self.handle.clone()
    }
}

fn build<T>(device: &cpal::Device, config: &cpal::StreamConfig, handle: &SpeakerHandle, failed: &Arc<AtomicBool>) -> Result<Stream>
where
    T: SizedSample + cpal::FromSample<f32>,
{
    let (channels, rate) = (config.channels as usize, config.sample_rate.0);
    let (h, failed) = (handle.clone(), failed.clone());
    let mut resampler = StereoResampler::new(SAMPLE_RATE, rate);
    // reused between callbacks: no allocation on the audio thread once they have grown
    let (mut pending, mut input): (Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new());
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                let ch = channels.max(1);
                let frames = data.len() / ch;
                // `pending` holds resampled audio that was not played yet: ask for 48 kHz input until this block is full.
                while pending.len() < frames * 2 {
                    let missing = frames - pending.len() / 2;
                    input.clear();
                    input.resize(resampler.input_for(missing) * 2, 0.0); // what the voice does not fill stays silent
                    {
                        let mut ring = h.samples.lock().unwrap();
                        if let Some(next) = h.source.lock().unwrap().as_mut() {
                            pull(&mut ring, &mut input, next);
                        }
                    }
                    resampler.process(&input, &mut pending);
                }
                for (i, out) in data.chunks_exact_mut(ch).enumerate() {
                    let (l, r) = (pending[2 * i], pending[2 * i + 1]);
                    if ch == 1 {
                        out[0] = T::from_sample((l + r) / 2.0);
                    } else {
                        out[0] = T::from_sample(l);
                        out[1] = T::from_sample(r);
                        for extra in &mut out[2..] {
                            *extra = T::from_sample(0.0);
                        }
                    }
                }
                pending.drain(..frames * 2);
            },
            move |e| {
                crate::debuglog::warn(format!("speaker error: {e}"));
                failed.store(true, Ordering::Relaxed);
            },
            None,
        )
        .context("cannot open the speaker stream")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_is_asked_only_as_often_as_the_card_needs_audio() {
        let mut ring = RingBuffer::new(SAMPLE_RATE as usize);
        let mut out = vec![0f32; 960]; // a 10 ms card block
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let counter = asked.clone();
        // not Send because of the Rc: build the closure type by hand for this test
        let mut next: Box<dyn FnMut() -> Option<Vec<f32>>> = Box::new(move || {
            counter.set(counter.get() + 1);
            Some(vec![0.5; 1920]) // one 20 ms frame
        });
        let mut pull_with = |ring: &mut RingBuffer<f32>, out: &mut [f32]| {
            while ring.len() < out.len() {
                match next() {
                    Some(f) if !f.is_empty() => {
                        ring.push_slice(&f);
                    }
                    _ => break,
                }
            }
            ring.pop_slice(out)
        };
        for block in 1..=4 {
            assert_eq!(pull_with(&mut ring, &mut out), 960);
            assert_eq!(asked.get(), (block + 1) / 2, "one frame feeds two 10 ms blocks");
        }
    }

    #[test]
    fn a_silent_source_leaves_silence_and_never_loops() {
        let mut ring = RingBuffer::new(SAMPLE_RATE as usize);
        let mut out = vec![1f32; 960];
        let mut none: Source = Box::new(|| None);
        assert_eq!(pull(&mut ring, &mut out, &mut none), 0);
        let mut empty: Source = Box::new(|| Some(Vec::new()));
        assert_eq!(pull(&mut ring, &mut out, &mut empty), 0, "an empty frame must not spin");
        let mut one: Source = Box::new(|| Some(vec![0.5; 100]));
        assert_eq!(pull(&mut ring, &mut out, &mut one), 960, "small frames are asked for repeatedly");
    }
}
