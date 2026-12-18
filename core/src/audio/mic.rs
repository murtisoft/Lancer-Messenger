//! Microphone capture with `cpal`: the default input device is read into a ring buffer as
//! interleaved stereo 48 kHz f32 (a mono device is copied to both sides). Keep the `Mic` on the thread that created it (some platforms' streams are
//! not `Send`); the ring buffer and level are shared handles that can be read from anywhere.

use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, Mutex,
};

use anyhow::{Context, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    SampleFormat, SizedSample, Stream,
};

use super::util::{to_stereo_into, RingBuffer, StereoResampler, SAMPLE_RATE};

/// One second of audio: older samples are dropped when nobody reads.
const BUFFER_SAMPLES: usize = SAMPLE_RATE as usize * 2;

/// Cheap to clone; shared between the capture callback and the reader.
#[derive(Clone)]
pub struct MicHandle {
    samples: Arc<Mutex<RingBuffer<f32>>>,
    level: Arc<AtomicU32>,
}

impl Default for MicHandle {
    fn default() -> Self {
        MicHandle::new()
    }
}

impl MicHandle {
    pub fn new() -> MicHandle {
        MicHandle { samples: Arc::new(Mutex::new(RingBuffer::new(BUFFER_SAMPLES))), level: Arc::new(AtomicU32::new(0f32.to_bits())) }
    }

    /// Move up to `out.len()` captured samples (interleaved stereo, 48 kHz) into `out`; returns how
    /// many. Give an even `out.len()` so a left/right pair is never split.
    pub fn read(&self, out: &mut [f32]) -> usize {
        self.samples.lock().unwrap().pop_slice(out)
    }

    /// Peak level (0.0..=1.0) of the most recent captured block.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /// Tests: what the capture callback does, without a device (one block: sets the level, queues the samples).
    #[cfg(test)]
    pub(crate) fn feed(&self, block: &[f32]) {
        let peak = block.iter().fold(0f32, |m, s| m.max(s.abs()));
        self.level.store(peak.to_bits(), Ordering::Relaxed);
        self.samples.lock().unwrap().push_slice(block);
    }
}

/// A running capture; dropping it stops the microphone.
pub struct Mic {
    _stream: Stream,
    handle: MicHandle,
    pub device_name: String,
    /// Set by the stream's error callback (device unplugged...).
    failed: Arc<AtomicBool>,
}

/// Names of the input devices cpal can see.
pub fn input_device_names() -> Vec<String> {
    cpal::default_host().input_devices().map(|d| d.filter_map(|d| d.name().ok()).collect()).unwrap_or_default()
}

pub fn has_default_input() -> bool {
    cpal::default_host().default_input_device().is_some()
}

impl Mic {
    /// Capture from the input device called `name` (the default one for `None`) into an existing `handle`,
    /// so readers keep working when the device is swapped during a call.
    pub fn open_on(handle: MicHandle, name: Option<&str>) -> Result<Mic> {
        let host = cpal::default_host();
        let device = match name {
            Some(n) => host.input_devices()?.find(|d| d.name().is_ok_and(|x| x == n)).with_context(|| format!("microphone {n} not found"))?,
            None => host.default_input_device().context("no microphone found")?,
        };
        let device_name = device.name().unwrap_or_else(|_| "unknown".into());
        let config = device.default_input_config().context("cannot read the microphone settings")?;
        let failed = Arc::new(AtomicBool::new(false));
        let stream = match config.sample_format() {
            SampleFormat::F32 => build::<f32>(&device, &config.into(), &handle, &failed)?,
            SampleFormat::I16 => build::<i16>(&device, &config.into(), &handle, &failed)?,
            SampleFormat::U16 => build::<u16>(&device, &config.into(), &handle, &failed)?,
            other => anyhow::bail!("unsupported microphone sample format {other:?}"),
        };
        stream.play().context("cannot start the microphone")?;
        Ok(Mic { _stream: stream, handle, device_name, failed })
    }

    /// The stream reported an error (the device is probably gone).
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    pub fn handle(&self) -> MicHandle {
        self.handle.clone()
    }
}

fn build<T>(device: &cpal::Device, config: &cpal::StreamConfig, handle: &MicHandle, failed: &Arc<AtomicBool>) -> Result<Stream>
where
    T: SizedSample,
    f32: cpal::FromSample<T>,
{
    let (channels, rate) = (config.channels as usize, config.sample_rate.0);
    let (h, failed) = (handle.clone(), failed.clone());
    let mut resampler = StereoResampler::new(rate, SAMPLE_RATE);
    // reused between callbacks: no allocation on the audio thread once they have grown
    let (mut floats, mut stereo_in, mut stereo): (Vec<f32>, Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new(), Vec::new());
    device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                floats.clear();
                floats.extend(data.iter().map(|s| s.to_sample::<f32>()));
                to_stereo_into(&floats, channels, &mut stereo_in);
                stereo.clear();
                resampler.process(&stereo_in, &mut stereo);
                let peak = stereo.iter().fold(0f32, |m, s| m.max(s.abs()));
                h.level.store(peak.to_bits(), Ordering::Relaxed);
                h.samples.lock().unwrap().push_slice(&stereo);
            },
            move |e| {
                crate::debuglog::warn(format!("microphone error: {e}"));
                failed.store(true, Ordering::Relaxed);
            },
            None,
        )
        .context("cannot open the microphone stream")
}
