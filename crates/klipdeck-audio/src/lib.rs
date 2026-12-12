//! Lock-free 48 kHz stereo DSP mixer graph and OS real-time audio backends for KlipDeck.

use ebur128 as _;
use klipdeck_core as _;
use nnnoiseless as _;
use ringbuf as _;
use rubato as _;
use symphonia as _;
use tracing as _;

#[cfg(target_os = "linux")]
use pipewire as _;

#[cfg(target_os = "windows")]
use wasapi as _;

/// Internal locked DSP sample rate in Hz.
pub const INTERNAL_SAMPLE_RATE_HZ: u32 = 48_000;

/// Internal locked channel count (stereo).
pub const INTERNAL_CHANNELS: u16 = 2;
