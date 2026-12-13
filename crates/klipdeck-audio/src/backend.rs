//! Cross-platform audio backend trait, device descriptors, and lock-free watchdog/privacy detectors.
//!
//! LOCKED after Milestone 2. OS-specific implementations (`linux_pipewire.rs`, `windows_wasapi.rs`)
//! live in Milestone 3 behind `#[cfg(target_os = ...)]` gates.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::time::Instant;

use klipdeck_core::protocol::WatchdogState;
use thiserror::Error;

/// Default callback stall threshold before falling back to the dummy silent clock.
pub const DEFAULT_WATCHDOG_STALL_MS: u64 = 500;

/// 500 ms at 48 kHz stereo = 24,000 consecutive digital-zero frames to flag OS privacy block.
pub const SILENT_ZERO_FRAMES_THRESHOLD: u64 = 24_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub is_virtual: bool,
    pub sample_rate_hz: u32,
    pub channels: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WatchdogStatus {
    Active = 0,
    FallbackDummyClock = 1,
    Rebinding = 2,
}

impl From<WatchdogStatus> for WatchdogState {
    fn from(status: WatchdogStatus) -> Self {
        match status {
            WatchdogStatus::Active => WatchdogState::Active,
            WatchdogStatus::FallbackDummyClock => WatchdogState::FallbackDummyClock,
            WatchdogStatus::Rebinding => WatchdogState::Rebinding,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioBackendConfig {
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub buffer_frames: u32,
    pub input_device_id: Option<String>,
    pub output_device_id: Option<String>,
    pub virtual_mic_name: String,
    pub loopback_target: Option<String>,
}

impl Default for AudioBackendConfig {
    fn default() -> Self {
        Self {
            sample_rate_hz: crate::INTERNAL_SAMPLE_RATE_HZ,
            channels: crate::INTERNAL_CHANNELS,
            buffer_frames: 256,
            input_device_id: None,
            output_device_id: None,
            virtual_mic_name: "KlipDeck Virtual Mic".to_string(),
            loopback_target: None,
        }
    }
}

#[derive(Debug, Error)]
pub enum BackendError {
    #[error("audio device unavailable: {0}")]
    DeviceUnavailable(String),
    #[error("audio stream error: {0}")]
    StreamError(String),
    #[error("audio backend not started")]
    NotStarted,
}

/// Cross-platform OS audio backend contract (implemented by PipeWire on Linux & WASAPI on Windows in M3).
pub trait AudioBackend: Send + Sync {
    fn start(&mut self, config: AudioBackendConfig) -> Result<(), BackendError>;
    fn stop(&mut self) -> Result<(), BackendError>;
    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>, BackendError>;
    fn list_output_devices(&self) -> Result<Vec<AudioDeviceInfo>, BackendError>;
    fn watchdog_status(&self) -> WatchdogStatus;
    fn silent_zero_mic_detected(&self) -> bool;
}

/// Lock-free atomic callback heartbeat monitor (>500 ms stall threshold).
pub struct CallbackWatchdog {
    origin: Instant,
    last_heartbeat_ns: AtomicU64,
    stall_threshold_ns: AtomicU64,
    status: AtomicU8,
}

impl CallbackWatchdog {
    pub fn new(stall_threshold_ms: u64) -> Self {
        Self {
            origin: Instant::now(),
            last_heartbeat_ns: AtomicU64::new(0),
            stall_threshold_ns: AtomicU64::new(stall_threshold_ms.saturating_mul(1_000_000)),
            status: AtomicU8::new(WatchdogStatus::Active as u8),
        }
    }

    #[inline]
    fn monotonic_ns(&self) -> u64 {
        self.origin.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
    }

    /// Records a heartbeat from the real-time audio callback (lock-free, zero alloc).
    #[inline]
    pub fn record_heartbeat(&self) {
        let now_ns = self.monotonic_ns();
        self.record_heartbeat_at(now_ns);
    }

    /// Deterministic timestamped heartbeat hook for unit tests and clock-injected supervisors.
    #[inline]
    pub fn record_heartbeat_at(&self, now_ns: u64) {
        self.last_heartbeat_ns.store(now_ns, Ordering::Release);
        self.status
            .store(WatchdogStatus::Active as u8, Ordering::Release);
    }

    /// Evaluates whether the audio callback has stalled beyond `stall_threshold_ns`.
    pub fn evaluate(&self) -> WatchdogStatus {
        let now_ns = self.monotonic_ns();
        self.evaluate_at(now_ns)
    }

    /// Deterministic timestamped stall evaluation hook.
    pub fn evaluate_at(&self, now_ns: u64) -> WatchdogStatus {
        let last = self.last_heartbeat_ns.load(Ordering::Acquire);
        let threshold = self.stall_threshold_ns.load(Ordering::Acquire);
        if now_ns.saturating_sub(last) > threshold {
            self.status
                .store(WatchdogStatus::FallbackDummyClock as u8, Ordering::Release);
            WatchdogStatus::FallbackDummyClock
        } else {
            self.status()
        }
    }

    pub fn begin_rebind(&self) {
        self.status
            .store(WatchdogStatus::Rebinding as u8, Ordering::Release);
    }

    pub fn status(&self) -> WatchdogStatus {
        match self.status.load(Ordering::Acquire) {
            1 => WatchdogStatus::FallbackDummyClock,
            2 => WatchdogStatus::Rebinding,
            _ => WatchdogStatus::Active,
        }
    }
}

/// Lock-free detector for OS privacy-muted microphones producing exact `0.0` digital silence.
pub struct SilentZeroDetector {
    consecutive_zero_frames: AtomicU64,
    threshold_frames: u64,
    detected: AtomicBool,
}

impl SilentZeroDetector {
    pub fn new(threshold_frames: u64) -> Self {
        Self {
            consecutive_zero_frames: AtomicU64::new(0),
            threshold_frames,
            detected: AtomicBool::new(false),
        }
    }

    /// Observes interleaved stereo mic samples on the real-time audio thread (lock-free, zero alloc).
    pub fn observe_stereo_block(&self, interleaved_stereo: &[f32]) {
        let mut count = self.consecutive_zero_frames.load(Ordering::Relaxed);
        for frame in interleaved_stereo.chunks_exact(2) {
            if let [l, r] = *frame {
                if l == 0.0 && r == 0.0 {
                    count = count.saturating_add(1);
                } else {
                    count = 0;
                    self.detected.store(false, Ordering::Release);
                }
            }
        }
        self.consecutive_zero_frames.store(count, Ordering::Release);
        if count >= self.threshold_frames {
            self.detected.store(true, Ordering::Release);
        }
    }

    pub fn is_detected(&self) -> bool {
        self.detected.load(Ordering::Acquire)
    }

    pub fn reset(&self) {
        self.consecutive_zero_frames.store(0, Ordering::Release);
        self.detected.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_triggers_fallback_after_500ms_stall_and_recovers() {
        let wd = CallbackWatchdog::new(DEFAULT_WATCHDOG_STALL_MS);
        wd.record_heartbeat_at(1_000_000_000);
        assert_eq!(wd.evaluate_at(1_499_000_000), WatchdogStatus::Active);
        assert_eq!(
            wd.evaluate_at(1_501_000_000),
            WatchdogStatus::FallbackDummyClock
        );

        wd.begin_rebind();
        assert_eq!(wd.status(), WatchdogStatus::Rebinding);

        wd.record_heartbeat_at(1_600_000_000);
        assert_eq!(wd.evaluate_at(1_610_000_000), WatchdogStatus::Active);
    }

    #[test]
    fn silent_zero_detector_flags_500ms_digital_silence() {
        let detector = SilentZeroDetector::new(SILENT_ZERO_FRAMES_THRESHOLD);
        let zeros = vec![0.0_f32; 480 * 2];
        for _ in 0..49 {
            detector.observe_stereo_block(&zeros);
        }
        assert!(!detector.is_detected());
        detector.observe_stereo_block(&zeros);
        assert!(detector.is_detected());

        let active = vec![0.01_f32; 64];
        detector.observe_stereo_block(&active);
        assert!(!detector.is_detected());
    }
}
