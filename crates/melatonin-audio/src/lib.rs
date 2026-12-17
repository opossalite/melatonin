//! Audio subsystem: GStreamer playback engine, output devices, spectrum analysis,
//! waveform generation. Knows nothing about the queue, library or UI: the service layer
//! drives it with file paths.

#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod devices;
pub mod engine;
pub mod fade;
pub mod keepawake;
pub mod loudness;
pub mod pwout;
pub mod reserve;
pub mod spectrum;
pub mod tap;
pub mod waveform;

pub use engine::{Engine, EngineError, EngineEvent, EngineSettings, PlayState};
