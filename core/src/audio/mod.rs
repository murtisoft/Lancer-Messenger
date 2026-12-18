//! Voice audio: device I/O, Opus codec, packets and their encryption, jitter buffer, and the voice
//! sessions of direct calls (`session`) and group calls (`group_voice`).

pub mod crypto;
pub mod devices;
pub mod group_voice;
pub mod jitter;
pub mod meter;
pub mod mixer;
pub mod mic;
pub mod opus;
pub mod packet;
pub mod pipeline;
pub mod session;
pub mod speaker;
pub mod switch;
pub mod util;
pub mod vad;
