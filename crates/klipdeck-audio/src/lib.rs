//! Lock-free 48 kHz stereo DSP mixer graph and OS real-time audio backends for KlipDeck.

pub mod backend;
pub mod clipper;
pub mod decoder;
pub mod denoise;
pub mod mixer;

#[cfg(target_os = "linux")]
pub mod linux_pipewire;

#[cfg(target_os = "windows")]
pub mod windows_wasapi;

use tracing as _;

/// Internal locked DSP sample rate in Hz.
pub const INTERNAL_SAMPLE_RATE_HZ: u32 = 48_000;

/// Internal locked channel count (stereo).
pub const INTERNAL_CHANNELS: u16 = 2;
