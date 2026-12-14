//! Windows WASAPI real-time audio backend (Milestone 3).
//!
//! Architecture:
//! - Device enumeration with VB-Cable auto-detection, Bluetooth HFP (8/16 kHz mono) detection,
//!   and Exclusive Mode conflict (`AUDCLNT_E_DEVICE_IN_USE`) classification.
//! - Dedicated 48 kHz stereo `AudioMixer` thread (also acting as the dummy silent clock when
//!   hardware endpoints are stalled or disconnected so UI meters and previews never hang).
//! - Event-driven shared-mode capture (physical mic) and render (VB-Cable Input virtual mic +
//!   local headphone monitor) bridged to the 48 kHz mixer via pre-allocated lock-free `ringbuf 0.6.0`
//!   SPSC queues and adaptive `rubato::Async<f32>` clock-drift resampling.
//! - Per-application Process Loopback capture (`AudioClient::new_application_loopback_client`)
//!   targeting a chosen PID or executable (e.g. `Discord.exe`) into `ClipperTap`.
//! - `IMMNotificationClient` + `IAudioSessionEvents` + `CallbackWatchdog` (>500 ms stall)
//!   supervisor for clean handle teardown, dummy-clock fallback, and automatic hot-rebind.
//! - 500 ms pure-`0.0` `SilentZeroDetector` (`silent_zero_mic_detected`) for Windows 11 Privacy
//!   microphone-block diagnostics.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ringbuf::traits::*;
use ringbuf::{HeapCons, HeapProd, HeapRb};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable, Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};
use wasapi::{
    deinitialize, get_default_device, initialize_mta, AudioClient, AudioClientProperties,
    BufferFlags, Device, DeviceCollection, DeviceState, Direction, DisconnectReason,
    EventCallbacks, EventRegistration, Handle, SampleType, StreamCategory, StreamMode, WasapiError,
    WaveFormat, GUID,
};

use crate::backend::{
    AudioBackend, AudioBackendConfig, AudioDeviceInfo, BackendError, CallbackWatchdog,
    SilentZeroDetector, WatchdogStatus, DEFAULT_WATCHDOG_STALL_MS, SILENT_ZERO_FRAMES_THRESHOLD,
};
use crate::clipper::ClipperTap;
use crate::denoise::enable_ftz_daz;
use crate::mixer::{AudioMixer, MixerControl};

const SPSC_CAPACITY_FRAMES: usize = 8_192;
const SPSC_CAPACITY_SAMPLES: usize = SPSC_CAPACITY_FRAMES * 2;
const TARGET_RING_FRAMES: usize = 1_024; // ~21.3 ms @ 48 kHz
const RESAMPLER_CHUNK_FRAMES: usize = 128;
const CAPTURE_RESAMPLER_CHUNK_FRAMES: usize = 128;
const FIXED_RING_CAPACITY_SAMPLES: usize = 16_384;
const LOOPBACK_SCRATCH_FRAMES: usize = 8_192;
const SUPERVISOR_POLL_MS: u64 = 40;
const REBIND_RETRY_INTERVAL_MS: u64 = 500;
const EVENT_WAIT_TIMEOUT_MS: u32 = 80;

// Win32 / WASAPI HRESULT codes (verified against windows 0.62.2).
pub const HRESULT_AUDCLNT_E_DEVICE_INVALIDATED: i32 = 0x8889_0004_u32 as i32;
pub const HRESULT_AUDCLNT_E_DEVICE_IN_USE: i32 = 0x8889_000A_u32 as i32;
pub const HRESULT_AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED: i32 = 0x8889_000E_u32 as i32;
pub const HRESULT_AUDCLNT_E_SERVICE_NOT_RUNNING: i32 = 0x8889_0010_u32 as i32;
pub const HRESULT_AUDCLNT_E_EXCLUSIVE_MODE_ONLY: i32 = 0x8889_0012_u32 as i32;
pub const HRESULT_AUDCLNT_E_UNSUPPORTED_FORMAT: i32 = 0x8889_0008_u32 as i32;
pub const HRESULT_AUDCLNT_E_RESOURCES_INVALIDATED: i32 = 0x8889_0026_u32 as i32;

const CLSCTX_ALL: u32 = 23;
const S_OK_HR: i32 = 0;
const S_FALSE_HR: i32 = 1;
const E_NOINTERFACE_HR: i32 = 0x8000_4002_u32 as i32;
const E_POINTER_HR: i32 = 0x8000_4003_u32 as i32;
const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const INVALID_HANDLE_VALUE_ISIZE: isize = -1;

const CLSID_MM_DEVICE_ENUMERATOR: GUID =
    GUID::from_u128(0xbcde0395_e52f_467c_8e3d_c4579291692e);
const IID_IMM_DEVICE_ENUMERATOR: GUID =
    GUID::from_u128(0xa95664d2_9614_4f35_a746_de8db63617e6);
const IID_IMM_NOTIFICATION_CLIENT: GUID =
    GUID::from_u128(0x7991eec9_7e89_4d85_8390_6c703cec60c0);
const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const PKEY_AUDIO_ENGINE_DEVICE_FORMAT_FMTID: GUID =
    GUID::from_u128(0xf19f064d_082c_4e27_bc73_6882a1bb8e4c);

/// Classified WASAPI failure categories for diagnostics and automatic recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WasapiErrorKind {
    ExclusiveModeConflict,
    DeviceInvalidated,
    AudioServiceStopped,
    UnsupportedFormat,
    EventTimeout,
    Other,
}

/// Classifies a raw Win32/WASAPI `HRESULT` code.
pub fn classify_wasapi_hresult(hr: i32) -> WasapiErrorKind {
    match hr {
        HRESULT_AUDCLNT_E_DEVICE_IN_USE
        | HRESULT_AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED
        | HRESULT_AUDCLNT_E_EXCLUSIVE_MODE_ONLY => WasapiErrorKind::ExclusiveModeConflict,
        HRESULT_AUDCLNT_E_DEVICE_INVALIDATED | HRESULT_AUDCLNT_E_RESOURCES_INVALIDATED => {
            WasapiErrorKind::DeviceInvalidated
        }
        HRESULT_AUDCLNT_E_SERVICE_NOT_RUNNING => WasapiErrorKind::AudioServiceStopped,
        HRESULT_AUDCLNT_E_UNSUPPORTED_FORMAT => WasapiErrorKind::UnsupportedFormat,
        _ => WasapiErrorKind::Other,
    }
}

/// Classifies a `wasapi::WasapiError` by HRESULT or variant.
pub fn classify_wasapi_error(err: &WasapiError) -> WasapiErrorKind {
    match err {
        WasapiError::Windows(win_err) | WasapiError::RegisterNotifications(win_err) => {
            classify_wasapi_hresult(win_err.code().0)
        }
        WasapiError::UnsupportedFormat | WasapiError::UnsupportedSubformat(_) => {
            WasapiErrorKind::UnsupportedFormat
        }
        WasapiError::EventTimeout => WasapiErrorKind::EventTimeout,
        WasapiError::AutomaticFormatConversionInExclusiveMode
        | WasapiError::LoopbackWithExclusiveMode => WasapiErrorKind::ExclusiveModeConflict,
        _ => WasapiErrorKind::Other,
    }
}

/// Returns `true` if the endpoint name belongs to VB-Audio Virtual Cable or a virtual audio router.
pub fn is_virtual_cable_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("vb-audio")
        || lower.contains("vb-cable")
        || lower.contains("cable input")
        || lower.contains("cable output")
        || lower.contains("voicemeeter")
}

/// Returns `true` if this render endpoint is a VB-Cable Input target suitable for KlipDeck virtual mic output.
pub fn is_vbcable_render_endpoint(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let is_vb = lower.contains("cable input")
        || (lower.contains("vb-audio") && !lower.contains("cable output"))
        || lower.contains("vb-cable");
    is_vb && !lower.contains("cable output")
}

/// Returns `true` if this capture endpoint is VB-Cable Output (the user-facing virtual mic side).
pub fn is_vbcable_capture_endpoint(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("cable output")
}

/// Detects the Bluetooth Hands-Free Profile (HFP/HSP) 8 kHz / 16 kHz mono trap.
pub fn is_bluetooth_hfp_endpoint(name: &str, sample_rate_hz: u32, channels: u16) -> bool {
    if channels == 1 && (sample_rate_hz == 8_000 || sample_rate_hz == 16_000) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    let looks_bt_hf = lower.contains("hands-free")
        || lower.contains("hands free")
        || lower.contains("hfp")
        || lower.contains("ag audio");
    looks_bt_hf && (sample_rate_hz <= 16_000 || channels <= 1)
}

/// Selects the best physical capture device ID from enumerated inputs, avoiding loopback/virtual cables
/// unless explicitly requested.
pub fn select_capture_device_id(
    devices: &[AudioDeviceInfo],
    requested_id: Option<&str>,
) -> Option<String> {
    if let Some(req) = requested_id.filter(|s| !s.is_empty()) {
        if let Some(dev) = devices.iter().find(|d| d.id == req || d.name == req) {
            return Some(dev.id.clone());
        }
        return None;
    }
    devices
        .iter()
        .find(|d| d.is_default && !d.is_virtual && !is_vbcable_capture_endpoint(&d.name))
        .or_else(|| {
            devices
                .iter()
                .find(|d| !d.is_virtual && !is_vbcable_capture_endpoint(&d.name))
        })
        .or_else(|| devices.iter().find(|d| d.is_default))
        .or_else(|| devices.first())
        .map(|d| d.id.clone())
}

/// Auto-detects the VB-Cable Input render endpoint (or custom configured virtual mic render target).
pub fn select_virtual_mic_device_id(
    render_devices: &[AudioDeviceInfo],
    virtual_mic_name: &str,
) -> Option<String> {
    let target = virtual_mic_name.trim();
    if !target.is_empty() && target != "KlipDeck Virtual Mic" {
        if let Some(dev) = render_devices.iter().find(|d| {
            d.id == target
                || d.name.eq_ignore_ascii_case(target)
                || d.name
                    .to_ascii_lowercase()
                    .contains(&target.to_ascii_lowercase())
        }) {
            return Some(dev.id.clone());
        }
    }
    render_devices
        .iter()
        .find(|d| is_vbcable_render_endpoint(&d.name))
        .map(|d| d.id.clone())
}

/// Selects the local headphone monitor render endpoint, avoiding VB-Cable virtual endpoints.
pub fn select_monitor_device_id(
    render_devices: &[AudioDeviceInfo],
    requested_id: Option<&str>,
    virtual_mic_device_id: Option<&str>,
) -> Option<String> {
    if let Some(req) = requested_id.filter(|s| !s.is_empty()) {
        if let Some(dev) = render_devices.iter().find(|d| d.id == req || d.name == req) {
            return Some(dev.id.clone());
        }
        return None;
    }
    render_devices
        .iter()
        .find(|d| {
            d.is_default
                && !d.is_virtual
                && virtual_mic_device_id != Some(d.id.as_str())
                && !is_vbcable_render_endpoint(&d.name)
        })
        .or_else(|| {
            render_devices.iter().find(|d| {
                !d.is_virtual
                    && virtual_mic_device_id != Some(d.id.as_str())
                    && !is_vbcable_render_endpoint(&d.name)
            })
        })
        .map(|d| d.id.clone())
}

/// Resolves the root ancestor process ID for multi-process apps (e.g. Electron `Discord.exe`).
pub fn select_root_process_pid(processes: &[(u32, u32, &str)], target: &str) -> Option<u32> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(pid) = trimmed.parse::<u32>() {
        if pid > 0 {
            return Some(pid);
        }
    }
    let needle_lower = trimmed.to_ascii_lowercase();
    let needle_exe = if needle_lower.ends_with(".exe") {
        needle_lower.clone()
    } else {
        format!("{needle_lower}.exe")
    };

    let mut matches: Vec<(u32, u32)> = Vec::new();
    for &(pid, parent_pid, name) in processes {
        let lower = name.to_ascii_lowercase();
        if lower == needle_lower || lower == needle_exe {
            matches.push((pid, parent_pid));
        }
    }
    if matches.is_empty() {
        return None;
    }
    // Prefer the process whose parent is NOT itself in the matched set (the root parent).
    if let Some(&(root_pid, _)) = matches
        .iter()
        .find(|&&(_pid, ppid)| !matches.iter().any(|&(p, _)| p == ppid))
    {
        Some(root_pid)
    } else {
        matches.first().map(|&(pid, _)| pid)
    }
}

/// Tuning parameters for the PI + EWMA ring-buffer adaptive clock-drift controller.
#[derive(Debug, Clone, Copy)]
pub struct AdaptiveDriftConfig {
    pub target_fill_frames: usize,
    pub kp: f64,
    pub ki: f64,
    pub max_deviation: f64,
    pub smoothing_alpha: f64,
}

impl Default for AdaptiveDriftConfig {
    fn default() -> Self {
        Self {
            target_fill_frames: TARGET_RING_FRAMES,
            kp: 0.0025,
            ki: 0.0004,
            max_deviation: 0.005, // +/- 5000 ppm (+/- 0.5%)
            smoothing_alpha: 0.08,
        }
    }
}

/// Lock-free, zero-allocation PI + EWMA clock-drift controller driving `rubato::Adjustable`.
#[derive(Debug, Clone)]
pub struct AdaptiveDriftController {
    config: AdaptiveDriftConfig,
    smoothed_fill_frames: f64,
    integral_err: f64,
    current_rel_ratio: f64,
}

impl AdaptiveDriftController {
    pub fn new(config: AdaptiveDriftConfig) -> Self {
        Self {
            smoothed_fill_frames: config.target_fill_frames as f64,
            integral_err: 0.0,
            current_rel_ratio: 1.0,
            config,
        }
    }

    pub fn current_rel_ratio(&self) -> f64 {
        self.current_rel_ratio
    }

    pub fn smoothed_fill_frames(&self) -> f64 {
        self.smoothed_fill_frames
    }

    /// Updates smoothed fill level and returns the relative resample ratio (`1.0 +/- max_deviation`).
    ///
    /// Positive fill error (queue fuller than target) lowers `rel_ratio < 1.0`:
    /// - Capture boundary: produces fewer 48 kHz frames per device block -> drains queue.
    /// - Render boundary: produces fewer device frames per 48 kHz input chunk -> consumes queue faster.
    #[inline]
    pub fn update(&mut self, observed_fill_frames: usize, dt_seconds: f64) -> f64 {
        let alpha = self.config.smoothing_alpha.clamp(0.001, 1.0);
        self.smoothed_fill_frames += alpha * (observed_fill_frames as f64 - self.smoothed_fill_frames);

        let target = self.config.target_fill_frames.max(1) as f64;
        let norm_err = (self.smoothed_fill_frames - target) / target;

        let dt = dt_seconds.clamp(0.0001, 0.25);
        let max_int = if self.config.ki > 1e-12 {
            (self.config.max_deviation * 0.85) / self.config.ki
        } else {
            0.0
        };

        let next_integral = (self.integral_err + norm_err * dt).clamp(-max_int, max_int);
        let raw_offset = -(self.config.kp * norm_err + self.config.ki * next_integral);
        let clamped_offset = raw_offset.clamp(-self.config.max_deviation, self.config.max_deviation);

        // Anti-windup: freeze integral when output is saturated in the same direction.
        if (raw_offset - clamped_offset).abs() < 1e-12 {
            self.integral_err = next_integral;
        }

        self.current_rel_ratio = 1.0 + clamped_offset;
        self.current_rel_ratio
    }

    pub fn reset(&mut self) {
        self.smoothed_fill_frames = self.config.target_fill_frames as f64;
        self.integral_err = 0.0;
        self.current_rel_ratio = 1.0;
    }
}

/// Pre-allocated power-of-two ring scratch buffer for zero-alloc audio-thread frame staging.
pub struct FixedRingF32 {
    buf: Vec<f32>,
    mask: usize,
    head: usize,
    tail: usize,
    len: usize,
}

impl FixedRingF32 {
    pub fn with_power_of_two_capacity(cap: usize) -> Self {
        let pow2 = cap.max(16).next_power_of_two();
        Self {
            buf: vec![0.0_f32; pow2],
            mask: pow2 - 1,
            head: 0,
            tail: 0,
            len: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.head = 0;
        self.tail = 0;
        self.len = 0;
    }

    #[inline]
    pub fn push_slice(&mut self, src: &[f32]) -> usize {
        let free = self.buf.len().saturating_sub(self.len);
        let n = src.len().min(free);
        if let Some(in_slice) = src.get(..n) {
            for &sample in in_slice {
                if let Some(slot) = self.buf.get_mut(self.tail & self.mask) {
                    *slot = sample;
                }
                self.tail = self.tail.wrapping_add(1);
            }
            self.len += n;
        }
        n
    }

    #[inline]
    pub fn pop_slice(&mut self, dst: &mut [f32]) -> usize {
        let n = dst.len().min(self.len);
        if let Some(out_slice) = dst.get_mut(..n) {
            for slot in out_slice {
                *slot = self
                    .buf
                    .get(self.head & self.mask)
                    .copied()
                    .unwrap_or(0.0);
                self.head = self.head.wrapping_add(1);
            }
            self.len -= n;
        }
        n
    }
}

/// Supported WASAPI shared-mode PCM / IEEE-float wire encodings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleEncoding {
    F32,
    I16,
    I24Packed,
    I24In32,
    I32,
}

/// Compact descriptor for zero-alloc sample conversion on audio threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleFormatDesc {
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub block_align: usize,
    pub encoding: SampleEncoding,
}

impl SampleFormatDesc {
    pub fn from_wave_format(wf: &WaveFormat) -> Result<Self, BackendError> {
        let sample_rate_hz = wf.get_samplespersec();
        let channels = wf.get_nchannels();
        let block_align = wf.get_blockalign() as usize;
        let bits = wf.get_bitspersample();
        let valid_bits = wf.get_validbitspersample();
        let subfmt = wf
            .get_subformat()
            .map_err(|e| BackendError::StreamError(format!("unsupported subformat: {e}")))?;

        let encoding = match (subfmt, bits, valid_bits) {
            (SampleType::Float, 32, _) => SampleEncoding::F32,
            (SampleType::Int, 16, _) => SampleEncoding::I16,
            (SampleType::Int, 24, _) => SampleEncoding::I24Packed,
            (SampleType::Int, 32, 24) => SampleEncoding::I24In32,
            (SampleType::Int, 32, _) => SampleEncoding::I32,
            _ => {
                return Err(BackendError::StreamError(format!(
                    "unsupported WASAPI format: {subfmt:?} {bits}-bit (valid {valid_bits})"
                )));
            }
        };

        if sample_rate_hz == 0 || channels == 0 || block_align == 0 {
            return Err(BackendError::StreamError(format!(
                "invalid WASAPI format parameters: rate={sample_rate_hz} ch={channels} align={block_align}"
            )));
        }

        Ok(Self {
            sample_rate_hz,
            channels,
            block_align,
            encoding,
        })
    }

    #[inline]
    fn bytes_per_sample(&self) -> usize {
        match self.encoding {
            SampleEncoding::F32 | SampleEncoding::I24In32 | SampleEncoding::I32 => 4,
            SampleEncoding::I24Packed => 3,
            SampleEncoding::I16 => 2,
        }
    }
}

#[inline]
fn decode_sample(bytes: &[u8], encoding: SampleEncoding) -> f32 {
    match encoding {
        SampleEncoding::F32 => {
            if let Ok(arr) = <[u8; 4]>::try_from(bytes) {
                let s = f32::from_le_bytes(arr);
                if s.is_finite() {
                    s
                } else {
                    0.0
                }
            } else {
                0.0
            }
        }
        SampleEncoding::I16 => {
            if let Ok(arr) = <[u8; 2]>::try_from(bytes) {
                (i16::from_le_bytes(arr) as f32) * (1.0 / 32_768.0)
            } else {
                0.0
            }
        }
        SampleEncoding::I24Packed => {
            if let (Some(&b0), Some(&b1), Some(&b2)) = (bytes.first(), bytes.get(1), bytes.get(2))
            {
                let raw = ((b2 as i8 as i32) << 16) | ((b1 as i32) << 8) | (b0 as i32);
                (raw as f32) * (1.0 / 8_388_608.0)
            } else {
                0.0
            }
        }
        SampleEncoding::I24In32 | SampleEncoding::I32 => {
            if let Ok(arr) = <[u8; 4]>::try_from(bytes) {
                (i32::from_le_bytes(arr) as f32) * (1.0 / 2_147_483_648.0)
            } else {
                0.0
            }
        }
    }
}

#[inline]
fn encode_sample(sample: f32, encoding: SampleEncoding, dst: &mut [u8]) {
    let clamped = if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    match encoding {
        SampleEncoding::F32 => {
            let bytes = clamped.to_le_bytes();
            if let Some(out) = dst.get_mut(..4) {
                out.copy_from_slice(&bytes);
            }
        }
        SampleEncoding::I16 => {
            let v = (clamped * 32_767.0).round() as i16;
            let bytes = v.to_le_bytes();
            if let Some(out) = dst.get_mut(..2) {
                out.copy_from_slice(&bytes);
            }
        }
        SampleEncoding::I24Packed => {
            let v = ((clamped * 8_388_607.0).round() as i32).clamp(-8_388_608, 8_388_607);
            let bytes = v.to_le_bytes();
            if let (Some(d0), Some(d1), Some(d2), Some(&b0), Some(&b1), Some(&b2)) = (
                dst.get_mut(0),
                dst.get_mut(1),
                dst.get_mut(2),
                bytes.first(),
                bytes.get(1),
                bytes.get(2),
            ) {
                *d0 = b0;
                *d1 = b1;
                *d2 = b2;
            }
        }
        SampleEncoding::I24In32 => {
            let v = ((clamped * 8_388_607.0).round() as i32).clamp(-8_388_608, 8_388_607) << 8;
            let bytes = v.to_le_bytes();
            if let Some(out) = dst.get_mut(..4) {
                out.copy_from_slice(&bytes);
            }
        }
        SampleEncoding::I32 => {
            let v = (clamped * 2_147_483_647.0).round() as i32;
            let bytes = v.to_le_bytes();
            if let Some(out) = dst.get_mut(..4) {
                out.copy_from_slice(&bytes);
            }
        }
    }
}

/// Decodes raw WASAPI capture bytes into interleaved stereo `f32` frames (zero alloc, zero panic).
/// Returns the number of stereo frames written to `dst_stereo`.
pub fn decode_wasapi_bytes_to_stereo_f32(
    raw: &[u8],
    fmt: &SampleFormatDesc,
    dst_stereo: &mut [f32],
) -> usize {
    if fmt.block_align == 0 || fmt.channels == 0 {
        return 0;
    }
    let bps = fmt.bytes_per_sample();
    let max_frames = dst_stereo.len() / 2;
    let mut frames_written = 0usize;

    for frame_bytes in raw.chunks_exact(fmt.block_align).take(max_frames) {
        let ch0 = frame_bytes
            .get(..bps)
            .map(|b| decode_sample(b, fmt.encoding))
            .unwrap_or(0.0);
        let ch1 = if fmt.channels == 1 {
            ch0
        } else {
            frame_bytes
                .get(bps..bps * 2)
                .map(|b| decode_sample(b, fmt.encoding))
                .unwrap_or(ch0)
        };
        let out_idx = frames_written * 2;
        if let Some([dst_l, dst_r]) = dst_stereo.get_mut(out_idx..out_idx + 2) {
            *dst_l = ch0;
            *dst_r = ch1;
            frames_written += 1;
        } else {
            break;
        }
    }
    frames_written
}

/// Encodes interleaved stereo `f32` frames into raw WASAPI render bytes (zero alloc, zero panic).
/// Returns the number of bytes written to `dst_raw`.
pub fn encode_stereo_f32_to_wasapi_bytes(
    src_stereo: &[f32],
    frames: usize,
    fmt: &SampleFormatDesc,
    dst_raw: &mut [u8],
) -> usize {
    if fmt.block_align == 0 || fmt.channels == 0 {
        return 0;
    }
    let bps = fmt.bytes_per_sample();
    let max_frames = frames
        .min(src_stereo.len() / 2)
        .min(dst_raw.len() / fmt.block_align);
    let mut bytes_written = 0usize;

    for f in 0..max_frames {
        let src_idx = f * 2;
        let l = src_stereo.get(src_idx).copied().unwrap_or(0.0);
        let r = src_stereo.get(src_idx + 1).copied().unwrap_or(0.0);

        let dst_start = f * fmt.block_align;
        let Some(frame_dst) = dst_raw.get_mut(dst_start..dst_start + fmt.block_align) else {
            break;
        };

        if fmt.channels == 1 {
            let mono = 0.5 * (l + r);
            if let Some(ch_dst) = frame_dst.get_mut(..bps) {
                encode_sample(mono, fmt.encoding, ch_dst);
            }
        } else {
            for ch in 0..usize::from(fmt.channels) {
                let sample = match ch {
                    0 => l,
                    1 => r,
                    _ => 0.0,
                };
                let ch_start = ch * bps;
                if let Some(ch_dst) = frame_dst.get_mut(ch_start..ch_start + bps) {
                    encode_sample(sample, fmt.encoding, ch_dst);
                }
            }
        }
        bytes_written += fmt.block_align;
    }
    bytes_written
}

// ============================================================================
// Win32 COM IMMNotificationClient & Toolhelp32 FFI
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
struct ComPropertyKey {
    fmtid: GUID,
    pid: u32,
}

#[repr(C)]
struct IUnknownVtblRaw {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct IMMDeviceEnumeratorVtblRaw {
    base: IUnknownVtblRaw,
    enum_audio_endpoints:
        unsafe extern "system" fn(*mut c_void, i32, u32, *mut *mut c_void) -> i32,
    get_default_audio_endpoint:
        unsafe extern "system" fn(*mut c_void, i32, i32, *mut *mut c_void) -> i32,
    get_device: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> i32,
    register_endpoint_notification_callback:
        unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    unregister_endpoint_notification_callback:
        unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
}

#[repr(C)]
struct IMMNotificationClientVtblRaw {
    base: IUnknownVtblRaw,
    on_device_state_changed: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32,
    on_device_added: unsafe extern "system" fn(*mut c_void, *const u16) -> i32,
    on_device_removed: unsafe extern "system" fn(*mut c_void, *const u16) -> i32,
    on_default_device_changed:
        unsafe extern "system" fn(*mut c_void, i32, i32, *const u16) -> i32,
    on_property_value_changed:
        unsafe extern "system" fn(*mut c_void, *const u16, ComPropertyKey) -> i32,
}

struct DeviceChangeSignals {
    topology_epoch: AtomicU64,
    default_changed_epoch: AtomicU64,
}

impl DeviceChangeSignals {
    fn new() -> Self {
        Self {
            topology_epoch: AtomicU64::new(0),
            default_changed_epoch: AtomicU64::new(0),
        }
    }

    #[inline]
    fn bump_topology(&self) {
        self.topology_epoch.fetch_add(1, Ordering::Release);
    }

    #[inline]
    fn bump_default(&self) {
        self.default_changed_epoch.fetch_add(1, Ordering::Release);
        self.topology_epoch.fetch_add(1, Ordering::Release);
    }
}

#[repr(C)]
struct ComNotificationClient {
    vtable: *const IMMNotificationClientVtblRaw,
    ref_count: AtomicU32,
    signals: Arc<DeviceChangeSignals>,
}

static NOTIFICATION_CLIENT_VTBL: IMMNotificationClientVtblRaw = IMMNotificationClientVtblRaw {
    base: IUnknownVtblRaw {
        query_interface: com_notif_query_interface,
        add_ref: com_notif_add_ref,
        release: com_notif_release,
    },
    on_device_state_changed: com_notif_on_device_state_changed,
    on_device_added: com_notif_on_device_added,
    on_device_removed: com_notif_on_device_removed,
    on_default_device_changed: com_notif_on_default_device_changed,
    on_property_value_changed: com_notif_on_property_value_changed,
};

#[allow(unused_unsafe)]
unsafe extern "system" fn com_notif_query_interface(
    this: *mut c_void,
    iid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    if ppv.is_null() {
        return E_POINTER_HR;
    }
    unsafe {
        *ppv = ptr::null_mut();
    }
    if iid.is_null() {
        return E_POINTER_HR;
    }
    let requested = unsafe { *iid };
    if requested == IID_IUNKNOWN || requested == IID_IMM_NOTIFICATION_CLIENT {
        unsafe {
            *ppv = this;
        }
        com_notif_add_ref(this);
        S_OK_HR
    } else {
        E_NOINTERFACE_HR
    }
}

#[allow(unused_unsafe)]
unsafe extern "system" fn com_notif_add_ref(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    let client = unsafe { &*(this as *const ComNotificationClient) };
    client.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

#[allow(unused_unsafe)]
unsafe extern "system" fn com_notif_release(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    let prev = {
        let client = unsafe { &*(this as *const ComNotificationClient) };
        client.ref_count.fetch_sub(1, Ordering::Release)
    };
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        unsafe {
            drop(Box::from_raw(this as *mut ComNotificationClient));
        }
        0
    } else {
        prev.saturating_sub(1)
    }
}

#[allow(unused_unsafe)]
unsafe extern "system" fn com_notif_on_device_state_changed(
    this: *mut c_void,
    _device_id: *const u16,
    _new_state: u32,
) -> i32 {
    if !this.is_null() {
        let client = unsafe { &*(this as *const ComNotificationClient) };
        client.signals.bump_topology();
    }
    S_OK_HR
}

#[allow(unused_unsafe)]
unsafe extern "system" fn com_notif_on_device_added(
    this: *mut c_void,
    _device_id: *const u16,
) -> i32 {
    if !this.is_null() {
        let client = unsafe { &*(this as *const ComNotificationClient) };
        client.signals.bump_topology();
    }
    S_OK_HR
}

#[allow(unused_unsafe)]
unsafe extern "system" fn com_notif_on_device_removed(
    this: *mut c_void,
    _device_id: *const u16,
) -> i32 {
    if !this.is_null() {
        let client = unsafe { &*(this as *const ComNotificationClient) };
        client.signals.bump_topology();
    }
    S_OK_HR
}

#[allow(unused_unsafe)]
unsafe extern "system" fn com_notif_on_default_device_changed(
    this: *mut c_void,
    _flow: i32,
    _role: i32,
    _default_device_id: *const u16,
) -> i32 {
    if !this.is_null() {
        let client = unsafe { &*(this as *const ComNotificationClient) };
        client.signals.bump_default();
    }
    S_OK_HR
}

#[allow(unused_unsafe)]
unsafe extern "system" fn com_notif_on_property_value_changed(
    this: *mut c_void,
    _device_id: *const u16,
    key: ComPropertyKey,
) -> i32 {
    if !this.is_null() && key.fmtid == PKEY_AUDIO_ENGINE_DEVICE_FORMAT_FMTID {
        let client = unsafe { &*(this as *const ComNotificationClient) };
        client.signals.bump_topology();
    }
    S_OK_HR
}

#[link(name = "ole32")]
extern "system" {
    fn CoCreateInstance(
        rclsid: *const GUID,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> i32;
}

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
    fn Process32FirstW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadPriority(h_thread: *mut c_void, n_priority: i32) -> i32;
    fn CreateWaitableTimerExW(
        lp_timer_attributes: *const c_void,
        lp_timer_name: *const u16,
        dw_flags: u32,
        dw_desired_access: u32,
    ) -> *mut c_void;
    fn SetWaitableTimer(
        h_timer: *mut c_void,
        lp_due_time: *const i64,
        l_period: i32,
        pfn_completion_routine: *const c_void,
        lp_arg_to_completion_routine: *const c_void,
        f_resume: i32,
    ) -> i32;
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
}

#[link(name = "avrt")]
extern "system" {
    fn AvSetMmThreadCharacteristicsW(task_name: *const u16, task_index: *mut u32) -> *mut c_void;
    fn AvRevertMmThreadCharacteristics(avrt_handle: *mut c_void) -> i32;
}

const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
const TIMER_ALL_ACCESS_MASK: u32 = 0x001F_0003;

/// Raises the current audio thread into Windows MMCSS "Pro Audio" + TIME_CRITICAL and reverts on Drop.
struct MmcssAudioGuard {
    handle: *mut c_void,
}

impl MmcssAudioGuard {
    fn enter_pro_audio() -> Self {
        enable_ftz_daz();
        let mut task_index: u32 = 0;
        let task_name: [u16; 10] = [
            b'P' as u16,
            b'r' as u16,
            b'o' as u16,
            b' ' as u16,
            b'A' as u16,
            b'u' as u16,
            b'd' as u16,
            b'i' as u16,
            b'o' as u16,
            0,
        ];
        let handle = unsafe { AvSetMmThreadCharacteristicsW(task_name.as_ptr(), &mut task_index) };
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        }
        Self { handle }
    }
}

impl Drop for MmcssAudioGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(self.handle);
            }
        }
    }
}

/// High-resolution waitable timer avoiding Windows 15.6 ms `thread::sleep` granularity drops.
struct HighResWaitableTimer {
    handle: *mut c_void,
}

impl HighResWaitableTimer {
    fn new() -> Option<Self> {
        let mut h = unsafe {
            CreateWaitableTimerExW(
                ptr::null(),
                ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS_MASK,
            )
        };
        if h.is_null() {
            h = unsafe {
                CreateWaitableTimerExW(ptr::null(), ptr::null(), 0, TIMER_ALL_ACCESS_MASK)
            };
        }
        if h.is_null() {
            None
        } else {
            Some(Self { handle: h })
        }
    }

    fn sleep_duration(&self, dur: Duration) {
        let hundreds_ns = (dur.as_nanos() / 100).max(1) as i64;
        let due_time = -hundreds_ns;
        let ok = unsafe {
            SetWaitableTimer(
                self.handle,
                &due_time,
                0,
                ptr::null(),
                ptr::null(),
                0,
            )
        };
        if ok != 0 {
            let timeout_ms = (dur.as_millis() as u32).saturating_add(20).max(10);
            unsafe {
                let _ = WaitForSingleObject(self.handle, timeout_ms);
            }
        } else {
            thread::sleep(dur);
        }
    }
}

impl Drop for HighResWaitableTimer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// Registers an `IMMNotificationClient` on `IMMDeviceEnumerator` and unregisters cleanly on `Drop`.
struct DeviceNotificationGuard {
    enumerator: *mut c_void,
    client: *mut c_void,
}

impl DeviceNotificationGuard {
    fn register(signals: Arc<DeviceChangeSignals>) -> Option<Self> {
        let mut enumerator: *mut c_void = ptr::null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_MM_DEVICE_ENUMERATOR,
                ptr::null_mut(),
                CLSCTX_ALL,
                &IID_IMM_DEVICE_ENUMERATOR,
                &mut enumerator,
            )
        };
        if hr < 0 || enumerator.is_null() {
            return None;
        }

        let client_ptr = Box::into_raw(Box::new(ComNotificationClient {
            vtable: &NOTIFICATION_CLIENT_VTBL,
            ref_count: AtomicU32::new(1),
            signals,
        })) as *mut c_void;

        let reg_hr = unsafe {
            let vtbl = &*(*(enumerator as *const *const IMMDeviceEnumeratorVtblRaw));
            (vtbl.register_endpoint_notification_callback)(enumerator, client_ptr)
        };
        if reg_hr < 0 {
            unsafe {
                com_notif_release(client_ptr);
                let vtbl = &*(*(enumerator as *const *const IMMDeviceEnumeratorVtblRaw));
                (vtbl.base.release)(enumerator);
            }
            return None;
        }

        Some(Self {
            enumerator,
            client: client_ptr,
        })
    }
}

impl Drop for DeviceNotificationGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.enumerator.is_null() && !self.client.is_null() {
                let vtbl = &*(*(self.enumerator as *const *const IMMDeviceEnumeratorVtblRaw));
                let _ = (vtbl.unregister_endpoint_notification_callback)(
                    self.enumerator,
                    self.client,
                );
            }
            if !self.client.is_null() {
                com_notif_release(self.client);
            }
            if !self.enumerator.is_null() {
                let vtbl = &*(*(self.enumerator as *const *const IMMDeviceEnumeratorVtblRaw));
                (vtbl.base.release)(self.enumerator);
            }
        }
    }
}

fn resolve_target_pid_windows(target: &str) -> Option<u32> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(pid) = trimmed.parse::<u32>() {
        return if pid > 0 { Some(pid) } else { None };
    }

    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || (snap as isize) == INVALID_HANDLE_VALUE_ISIZE {
        return None;
    }

    let mut entries: Vec<(u32, u32, String)> = Vec::new();
    let mut entry = ProcessEntry32W {
        dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
        cnt_usage: 0,
        th32_process_id: 0,
        th32_default_heap_id: 0,
        th32_module_id: 0,
        cnt_threads: 0,
        th32_parent_process_id: 0,
        pc_pri_class_base: 0,
        dw_flags: 0,
        sz_exe_file: [0; 260],
    };

    let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
    while ok != 0 {
        let nul_pos = entry
            .sz_exe_file
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.sz_exe_file.len());
        if let Some(slice) = entry.sz_exe_file.get(..nul_pos) {
            let exe = String::from_utf16_lossy(slice);
            entries.push((entry.th32_process_id, entry.th32_parent_process_id, exe));
        }
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        ok = unsafe { Process32NextW(snap, &mut entry) };
    }
    unsafe {
        let _ = CloseHandle(snap);
    }

    let borrowed: Vec<(u32, u32, &str)> = entries
        .iter()
        .map(|(pid, ppid, name)| (*pid, *ppid, name.as_str()))
        .collect();
    select_root_process_pid(&borrowed, trimmed)
}

// ============================================================================
// Device Enumeration & Stream Opening Helpers (Control Plane)
// ============================================================================

struct ComInitGuard {
    should_uninit: bool,
}

impl ComInitGuard {
    fn init_mta() -> Self {
        let hr = initialize_mta();
        let should_uninit = hr.0 == S_OK_HR || hr.0 == S_FALSE_HR;
        Self { should_uninit }
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            deinitialize();
        }
    }
}

fn enumerate_devices(direction: Direction) -> Result<Vec<AudioDeviceInfo>, BackendError> {
    let _com = ComInitGuard::init_mta();
    let default_id = get_default_device(&direction)
        .ok()
        .and_then(|d| d.get_id().ok());

    let collection = DeviceCollection::new(&direction)
        .map_err(|e| BackendError::DeviceUnavailable(format!("WASAPI enum failed: {e}")))?;
    let count = collection
        .get_nbr_devices()
        .map_err(|e| BackendError::DeviceUnavailable(format!("WASAPI count failed: {e}")))?;

    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let Ok(dev) = collection.get_device_at_index(idx) else {
            continue;
        };
        if !matches!(dev.get_state(), Ok(DeviceState::Active)) {
            continue;
        }
        let Ok(id) = dev.get_id() else {
            continue;
        };
        let name = dev
            .get_friendlyname()
            .or_else(|_| dev.get_description())
            .unwrap_or_else(|_| id.clone());

        let (sample_rate_hz, channels) = dev
            .get_device_format()
            .or_else(|_| dev.get_iaudioclient().and_then(|c| c.get_mixformat()))
            .map(|wf| (wf.get_samplespersec(), wf.get_nchannels()))
            .unwrap_or((crate::INTERNAL_SAMPLE_RATE_HZ, crate::INTERNAL_CHANNELS));

        let is_default = default_id.as_deref() == Some(id.as_str());
        let is_virtual = is_virtual_cable_name(&name);

        if direction == Direction::Capture
            && is_bluetooth_hfp_endpoint(&name, sample_rate_hz, channels)
        {
            tracing::warn!(
                device = %name,
                sample_rate_hz,
                channels,
                "Bluetooth HFP low-rate mono capture endpoint detected; boundary resampler will isolate 48 kHz DSP graph"
            );
        }

        out.push(AudioDeviceInfo {
            id,
            name,
            is_default,
            is_virtual,
            sample_rate_hz,
            channels,
        });
    }
    Ok(out)
}

fn find_device_by_id(direction: Direction, device_id: &str) -> Result<Device, BackendError> {
    let collection = DeviceCollection::new(&direction)
        .map_err(|e| BackendError::DeviceUnavailable(format!("DeviceCollection failed: {e}")))?;
    let count = collection
        .get_nbr_devices()
        .map_err(|e| BackendError::DeviceUnavailable(format!("get_nbr_devices failed: {e}")))?;
    for idx in 0..count {
        if let Ok(dev) = collection.get_device_at_index(idx) {
            if let Ok(id) = dev.get_id() {
                if id == device_id {
                    return Ok(dev);
                }
            }
        }
    }
    Err(BackendError::DeviceUnavailable(format!(
        "WASAPI device not found: {device_id}"
    )))
}

fn build_async_resampler(
    in_rate: u32,
    out_rate: u32,
    chunk_frames: usize,
) -> Result<Async<f32>, BackendError> {
    let params = SincInterpolationParameters {
        sinc_len: 32,
        f_cutoff: Some(0.95),
        interpolation: SincInterpolationType::Cubic,
        oversampling_factor: 64,
        window: WindowFunction::BlackmanHarris2,
    };
    let ratio = (out_rate as f64) / (in_rate.max(1) as f64);
    Async::<f32>::new_sinc(
        ratio,
        1.02,
        &params,
        chunk_frames.max(64),
        2,
        FixedAsync::Input,
    )
    .map_err(|e| BackendError::StreamError(format!("rubato async init failed: {e}")))
}

fn register_disconnect_callback(
    audio_client: &AudioClient,
    disconnect_flag: Arc<AtomicBool>,
    label: &'static str,
) -> Option<EventRegistration> {
    let session = audio_client.get_audiosessioncontrol().ok()?;
    let mut callbacks = EventCallbacks::new();
    callbacks.set_disconnected_callback(move |reason| {
        match reason {
            DisconnectReason::ExclusiveModeOverride => {
                tracing::warn!(stream = label, "WASAPI session stolen by Exclusive Mode");
            }
            DisconnectReason::DeviceRemoval => {
                tracing::warn!(stream = label, "WASAPI endpoint removed");
            }
            DisconnectReason::FormatChanged => {
                tracing::warn!(stream = label, "WASAPI endpoint format changed");
            }
            DisconnectReason::ServerShutdown => {
                tracing::warn!(stream = label, "Windows Audio service shut down");
            }
            other => {
                tracing::warn!(stream = label, ?other, "WASAPI session disconnected");
            }
        }
        disconnect_flag.store(true, Ordering::Release);
    });
    session.register_session_notification(callbacks).ok()
}

fn open_shared_event_client(
    direction: Direction,
    device_id: &str,
    disconnect_flag: Arc<AtomicBool>,
    label: &'static str,
) -> Result<(AudioClient, SampleFormatDesc, Handle, Option<EventRegistration>, String), BackendError>
{
    let device = find_device_by_id(direction, device_id)?;
    let friendly = device
        .get_friendlyname()
        .unwrap_or_else(|_| device_id.to_string());
    let mut client = device.get_iaudioclient().map_err(|e| {
        if classify_wasapi_error(&e) == WasapiErrorKind::ExclusiveModeConflict {
            BackendError::DeviceUnavailable(format!(
                "Exclusive Mode conflict on '{friendly}' (AUDCLNT_E_DEVICE_IN_USE): {e}"
            ))
        } else {
            BackendError::StreamError(format!("get_iaudioclient failed on '{friendly}': {e}"))
        }
    })?;

    if direction == Direction::Capture {
        let props = AudioClientProperties::new().set_category(StreamCategory::Communications);
        let _ = client.set_properties(props);
    }

    let mix_fmt = client
        .get_mixformat()
        .map_err(|e| BackendError::StreamError(format!("get_mixformat failed on '{friendly}': {e}")))?;
    let sample_desc = SampleFormatDesc::from_wave_format(&mix_fmt)?;
    let (def_period, _min_period) = client.get_device_period().unwrap_or((100_000, 100_000));

    let mode = StreamMode::EventsShared {
        autoconvert: false,
        buffer_duration_hns: def_period,
    };
    client
        .initialize_client(&mix_fmt, &direction, &mode)
        .map_err(|e| {
            let kind = classify_wasapi_error(&e);
            match kind {
                WasapiErrorKind::ExclusiveModeConflict => BackendError::DeviceUnavailable(format!(
                    "Exclusive Mode conflict on '{friendly}' (AUDCLNT_E_DEVICE_IN_USE): {e}"
                )),
                WasapiErrorKind::DeviceInvalidated => BackendError::DeviceUnavailable(format!(
                    "Device invalidated during init on '{friendly}': {e}"
                )),
                _ => BackendError::StreamError(format!(
                    "initialize_client failed on '{friendly}': {e}"
                )),
            }
        })?;

    let h_event = client
        .set_get_eventhandle()
        .map_err(|e| BackendError::StreamError(format!("set_get_eventhandle failed: {e}")))?;
    let session_reg = register_disconnect_callback(&client, disconnect_flag, label);

    Ok((client, sample_desc, h_event, session_reg, friendly))
}

// ============================================================================
// Dedicated Audio Worker Threads (Zero Alloc / Zero Lock / Zero Panic Hot Loops)
// ============================================================================

fn run_capture_worker(
    device_id: String,
    mut mic_prod: HeapProd<f32>,
    watchdog: Arc<CallbackWatchdog>,
    silent_detector: Arc<SilentZeroDetector>,
    stop_flag: Arc<AtomicBool>,
) -> HeapProd<f32> {
    let _com = ComInitGuard::init_mta();
    let _mmcss = MmcssAudioGuard::enter_pro_audio();
    let disconnect_flag = Arc::new(AtomicBool::new(false));

    let (audio_client, sample_desc, h_event, _session_reg, friendly) =
        match open_shared_event_client(
            Direction::Capture,
            &device_id,
            Arc::clone(&disconnect_flag),
            "mic-capture",
        ) {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(device_id = %device_id, error = %err, "Failed to open WASAPI capture client");
                return mic_prod;
            }
        };

    if is_bluetooth_hfp_endpoint(
        &friendly,
        sample_desc.sample_rate_hz,
        sample_desc.channels,
    ) {
        tracing::warn!(
            device = %friendly,
            rate = sample_desc.sample_rate_hz,
            channels = sample_desc.channels,
            "Opened Bluetooth HFP capture endpoint; adaptive resampler decoupling to 48 kHz stereo"
        );
    }

    let Ok(capture_client) = audio_client.get_audiocaptureclient() else {
        tracing::warn!(device = %friendly, "get_audiocaptureclient failed");
        return mic_prod;
    };
    let buffer_frames = audio_client.get_buffer_size().unwrap_or(2048).max(2048) as usize;

    let mut resampler = match build_async_resampler(
        sample_desc.sample_rate_hz,
        crate::INTERNAL_SAMPLE_RATE_HZ,
        CAPTURE_RESAMPLER_CHUNK_FRAMES,
    ) {
        Ok(r) => r,
        Err(err) => {
            tracing::warn!(device = %friendly, error = %err, "Failed to construct capture resampler");
            return mic_prod;
        }
    };

    // Pre-allocate all buffers BEFORE entering the real-time audio loop.
    let mut raw_bytes = vec![0_u8; buffer_frames.saturating_mul(sample_desc.block_align)];
    let mut decoded_stereo = vec![0.0_f32; buffer_frames.saturating_mul(2)];
    let mut staging_in = FixedRingF32::with_power_of_two_capacity(FIXED_RING_CAPACITY_SAMPLES);
    let mut resampler_in = vec![0.0_f32; resampler.input_frames_max().saturating_mul(2)];
    let mut resampler_out = vec![0.0_f32; resampler.output_frames_max().saturating_mul(2)];
    let mut drift_ctrl = AdaptiveDriftController::new(AdaptiveDriftConfig::default());

    if let Err(err) = audio_client.start_stream() {
        tracing::warn!(device = %friendly, error = %err, "start_stream failed on capture");
        return mic_prod;
    }

    watchdog.record_heartbeat();
    silent_detector.reset();

    let mut exit_reason: Option<WasapiErrorKind> = None;

    // --- REAL-TIME CAPTURE HOT LOOP (zero alloc, zero lock, zero logging, zero panics) ---
    while !stop_flag.load(Ordering::Acquire) && !disconnect_flag.load(Ordering::Acquire) {
        match h_event.wait_for_event(EVENT_WAIT_TIMEOUT_MS) {
            Ok(()) => {}
            Err(WasapiError::EventTimeout) => continue,
            Err(_) => {
                exit_reason = Some(WasapiErrorKind::DeviceInvalidated);
                break;
            }
        }

        let mut packet_err = false;
        loop {
            let next_frames = match capture_client.get_next_packet_size() {
                Ok(Some(n)) => n,
                Ok(None) => 0,
                Err(e) => {
                    exit_reason = Some(classify_wasapi_error(&e));
                    packet_err = true;
                    break;
                }
            };
            if next_frames == 0 {
                break;
            }

            let need_bytes = (next_frames as usize).saturating_mul(sample_desc.block_align);
            let Some(raw_slice) = raw_bytes.get_mut(..need_bytes) else {
                break;
            };

            let (frames_read, info) = match capture_client.read_from_device(raw_slice) {
                Ok(v) => v,
                Err(e) => {
                    exit_reason = Some(classify_wasapi_error(&e));
                    packet_err = true;
                    break;
                }
            };
            if frames_read == 0 {
                break;
            }

            watchdog.record_heartbeat();

            let read_bytes = (frames_read as usize).saturating_mul(sample_desc.block_align);
            let valid_raw = raw_slice.get(..read_bytes).unwrap_or(&[]);

            if info.flags.silent {
                let zero_samples = (frames_read as usize).saturating_mul(2);
                if let Some(dst) = decoded_stereo.get_mut(..zero_samples) {
                    dst.fill(0.0);
                    let _ = staging_in.push_slice(dst);
                }
            } else {
                let decoded_frames =
                    decode_wasapi_bytes_to_stereo_f32(valid_raw, &sample_desc, &mut decoded_stereo);
                if let Some(src) = decoded_stereo.get(..decoded_frames.saturating_mul(2)) {
                    let _ = staging_in.push_slice(src);
                }
            }

            while staging_in.len() >= resampler.input_frames_next().saturating_mul(2) {
                let in_frames = resampler.input_frames_next();
                let out_frames_max = resampler.output_frames_max();
                let in_samples = in_frames.saturating_mul(2);
                let out_samples_cap = out_frames_max.saturating_mul(2);

                if let (Some(in_buf), Some(out_buf)) = (
                    resampler_in.get_mut(..in_samples),
                    resampler_out.get_mut(..out_samples_cap),
                ) {
                    let popped = staging_in.pop_slice(in_buf);
                    if popped < in_samples {
                        break;
                    }
                    if let (Ok(in_adp), Ok(mut out_adp)) = (
                        InterleavedSlice::new(in_buf, 2, in_frames),
                        InterleavedSlice::new_mut(out_buf, 2, out_frames_max),
                    ) {
                        if let Ok((_consumed, produced)) =
                            resampler.process_into_buffer(&in_adp, &mut out_adp, None)
                        {
                            let prod_samples = produced.saturating_mul(2);
                            if let Some(out_slice) = out_buf.get(..prod_samples) {
                                silent_detector.observe_stereo_block(out_slice);
                                let _ = mic_prod.push_slice(out_slice);
                            }
                            let fill_frames = mic_prod.occupied_len() / 2;
                            let dt_sec =
                                (in_frames as f64) / (sample_desc.sample_rate_hz.max(1) as f64);
                            let rel = drift_ctrl.update(fill_frames, dt_sec);
                            let _ = resampler.set_resample_ratio_relative(rel, true);
                        }
                    }
                } else {
                    break;
                }
            }
        }
        if packet_err {
            break;
        }
    }
    // --- END HOT LOOP ---

    let _ = audio_client.stop_stream();
    silent_detector.reset();
    if let Some(kind) = exit_reason {
        tracing::warn!(device = %friendly, ?kind, "WASAPI capture worker exited");
    }
    mic_prod
}

fn run_render_worker(
    label: &'static str,
    device_id: String,
    mut cons: HeapCons<f32>,
    watchdog: Arc<CallbackWatchdog>,
    stop_flag: Arc<AtomicBool>,
) -> HeapCons<f32> {
    let _com = ComInitGuard::init_mta();
    let _mmcss = MmcssAudioGuard::enter_pro_audio();
    let disconnect_flag = Arc::new(AtomicBool::new(false));

    let (audio_client, sample_desc, h_event, _session_reg, friendly) =
        match open_shared_event_client(
            Direction::Render,
            &device_id,
            Arc::clone(&disconnect_flag),
            label,
        ) {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(stream = label, device_id = %device_id, error = %err, "Failed to open WASAPI render client");
                return cons;
            }
        };

    let Ok(render_client) = audio_client.get_audiorenderclient() else {
        tracing::warn!(stream = label, device = %friendly, "get_audiorenderclient failed");
        return cons;
    };
    let buffer_frames = audio_client.get_buffer_size().unwrap_or(2048).max(2048) as usize;

    let mut resampler = match build_async_resampler(
        crate::INTERNAL_SAMPLE_RATE_HZ,
        sample_desc.sample_rate_hz,
        RESAMPLER_CHUNK_FRAMES,
    ) {
        Ok(r) => r,
        Err(err) => {
            tracing::warn!(stream = label, device = %friendly, error = %err, "Failed to construct render resampler");
            return cons;
        }
    };

    // Trim excess buffered samples before starting so hot-rebinds stay low-latency without dropping fresh priming.
    while cons.occupied_len() > SPSC_CAPACITY_SAMPLES / 2 {
        if cons.try_pop().is_none() {
            break;
        }
    }

    // Pre-allocate all buffers BEFORE entering the real-time audio loop.
    let mut resampler_in = vec![0.0_f32; resampler.input_frames_max().saturating_mul(2)];
    let mut resampler_out = vec![0.0_f32; resampler.output_frames_max().saturating_mul(2)];
    let mut staging_out = FixedRingF32::with_power_of_two_capacity(FIXED_RING_CAPACITY_SAMPLES);
    let mut render_stereo = vec![0.0_f32; buffer_frames.saturating_mul(2)];
    let mut raw_bytes = vec![0_u8; buffer_frames.saturating_mul(sample_desc.block_align)];
    let mut drift_ctrl = AdaptiveDriftController::new(AdaptiveDriftConfig::default());

    // Pre-fill WASAPI shared buffer with initial silence so event-driven engine primes cleanly.
    if let Ok(avail) = audio_client.get_available_space_in_frames() {
        let init_frames = (avail as usize).min(buffer_frames);
        let init_bytes = init_frames.saturating_mul(sample_desc.block_align);
        if let Some(slice) = raw_bytes.get_mut(..init_bytes) {
            slice.fill(0);
            let _ = render_client.write_to_device(init_frames, slice, Some(BufferFlags::none()));
        }
    }

    if let Err(err) = audio_client.start_stream() {
        tracing::warn!(stream = label, device = %friendly, error = %err, "start_stream failed on render");
        return cons;
    }

    watchdog.record_heartbeat();
    let mut exit_reason: Option<WasapiErrorKind> = None;

    // --- REAL-TIME RENDER HOT LOOP (zero alloc, zero lock, zero logging, zero panics) ---
    while !stop_flag.load(Ordering::Acquire) && !disconnect_flag.load(Ordering::Acquire) {
        match h_event.wait_for_event(EVENT_WAIT_TIMEOUT_MS) {
            Ok(()) => {}
            Err(WasapiError::EventTimeout) => continue,
            Err(_) => {
                exit_reason = Some(WasapiErrorKind::DeviceInvalidated);
                break;
            }
        }

        let avail_frames = match audio_client.get_available_space_in_frames() {
            Ok(f) => f as usize,
            Err(e) => {
                exit_reason = Some(classify_wasapi_error(&e));
                break;
            }
        };
        if avail_frames == 0 {
            watchdog.record_heartbeat();
            continue;
        }
        let frames_to_write = avail_frames.min(buffer_frames);
        let samples_needed = frames_to_write.saturating_mul(2);

        while staging_out.len() < samples_needed {
            let in_frames = resampler.input_frames_next();
            let out_frames_max = resampler.output_frames_max();
            let in_samples = in_frames.saturating_mul(2);
            let out_samples_cap = out_frames_max.saturating_mul(2);

            let (Some(in_buf), Some(out_buf)) = (
                resampler_in.get_mut(..in_samples),
                resampler_out.get_mut(..out_samples_cap),
            ) else {
                break;
            };

            let popped = cons.pop_slice(in_buf);
            if popped < in_samples {
                if let Some(tail) = in_buf.get_mut(popped..) {
                    tail.fill(0.0);
                }
            }

            if let (Ok(in_adp), Ok(mut out_adp)) = (
                InterleavedSlice::new(in_buf, 2, in_frames),
                InterleavedSlice::new_mut(out_buf, 2, out_frames_max),
            ) {
                if let Ok((_consumed, produced)) =
                    resampler.process_into_buffer(&in_adp, &mut out_adp, None)
                {
                    let prod_samples = produced.saturating_mul(2);
                    if let Some(prod_slice) = out_buf.get(..prod_samples) {
                        if staging_out.push_slice(prod_slice) < prod_samples {
                            break;
                        }
                    }
                    let fill_frames = cons.occupied_len() / 2;
                    let dt_sec = (in_frames as f64) / (crate::INTERNAL_SAMPLE_RATE_HZ as f64);
                    let rel = drift_ctrl.update(fill_frames, dt_sec);
                    let _ = resampler.set_resample_ratio_relative(rel, true);
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        let Some(stereo_slice) = render_stereo.get_mut(..samples_needed) else {
            break;
        };
        let popped_out = staging_out.pop_slice(stereo_slice);
        if popped_out < samples_needed {
            if let Some(tail) = stereo_slice.get_mut(popped_out..) {
                tail.fill(0.0);
            }
        }

        let need_bytes = frames_to_write.saturating_mul(sample_desc.block_align);
        let Some(byte_slice) = raw_bytes.get_mut(..need_bytes) else {
            break;
        };
        let encoded_bytes = encode_stereo_f32_to_wasapi_bytes(
            stereo_slice,
            frames_to_write,
            &sample_desc,
            byte_slice,
        );
        if encoded_bytes == need_bytes {
            match render_client.write_to_device(frames_to_write, byte_slice, None) {
                Ok(()) => watchdog.record_heartbeat(),
                Err(e) => {
                    exit_reason = Some(classify_wasapi_error(&e));
                    break;
                }
            }
        }
    }
    // --- END HOT LOOP ---

    let _ = audio_client.stop_stream();
    if let Some(kind) = exit_reason {
        tracing::warn!(stream = label, device = %friendly, ?kind, "WASAPI render worker exited");
    }
    cons
}

fn run_process_loopback_worker(
    target: String,
    mut clipper_tap: Option<ClipperTap>,
    stop_flag: Arc<AtomicBool>,
) -> Option<ClipperTap> {
    let _com = ComInitGuard::init_mta();
    let _mmcss = MmcssAudioGuard::enter_pro_audio();
    let Some(pid) = resolve_target_pid_windows(&target) else {
        tracing::debug!(target = %target, "Process loopback target PID not currently running");
        return clipper_tap;
    };

    let mut audio_client = match AudioClient::new_application_loopback_client(pid, true) {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(target = %target, pid, error = %err, "new_application_loopback_client failed");
            return clipper_tap;
        }
    };

    let desired_format = WaveFormat::new(
        32,
        32,
        &SampleType::Float,
        crate::INTERNAL_SAMPLE_RATE_HZ as usize,
        crate::INTERNAL_CHANNELS as usize,
        None,
    );
    let block_align = desired_format.get_blockalign() as usize;
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: 200_000, // 20 ms
    };
    if let Err(err) = audio_client.initialize_client(&desired_format, &Direction::Capture, &mode) {
        tracing::warn!(target = %target, pid, error = %err, "Process loopback initialize_client failed");
        return clipper_tap;
    }
    let Ok(h_event) = audio_client.set_get_eventhandle() else {
        tracing::warn!(target = %target, pid, "Process loopback set_get_eventhandle failed");
        return clipper_tap;
    };
    let Ok(capture_client) = audio_client.get_audiocaptureclient() else {
        tracing::warn!(target = %target, pid, "Process loopback get_audiocaptureclient failed");
        return clipper_tap;
    };

    let sample_desc = SampleFormatDesc {
        sample_rate_hz: crate::INTERNAL_SAMPLE_RATE_HZ,
        channels: crate::INTERNAL_CHANNELS,
        block_align,
        encoding: SampleEncoding::F32,
    };

    // Pre-allocate fixed scratch buffers (do NOT call get_buffer_size() on process loopback!).
    let mut raw_bytes = vec![0_u8; LOOPBACK_SCRATCH_FRAMES.saturating_mul(block_align)];
    let mut f32_stereo = vec![0.0_f32; LOOPBACK_SCRATCH_FRAMES.saturating_mul(2)];

    if let Err(err) = audio_client.start_stream() {
        tracing::warn!(target = %target, pid, error = %err, "Process loopback start_stream failed");
        return clipper_tap;
    }

    let mut exit_reason: Option<WasapiErrorKind> = None;

    // --- REAL-TIME PROCESS LOOPBACK HOT LOOP (zero alloc, zero lock, zero logging, zero panics) ---
    while !stop_flag.load(Ordering::Acquire) {
        match h_event.wait_for_event(EVENT_WAIT_TIMEOUT_MS) {
            Ok(()) => {}
            Err(WasapiError::EventTimeout) => continue,
            Err(_) => {
                exit_reason = Some(WasapiErrorKind::DeviceInvalidated);
                break;
            }
        }

        let mut packet_err = false;
        loop {
            let next_frames = match capture_client.get_next_packet_size() {
                Ok(Some(n)) => n,
                Ok(None) => 0,
                Err(e) => {
                    exit_reason = Some(classify_wasapi_error(&e));
                    packet_err = true;
                    break;
                }
            };
            if next_frames == 0 {
                break;
            }
            let capped_frames = (next_frames as usize).min(LOOPBACK_SCRATCH_FRAMES);
            let need_bytes = capped_frames.saturating_mul(block_align);
            let Some(raw_slice) = raw_bytes.get_mut(..need_bytes) else {
                break;
            };
            let (frames_read, info) = match capture_client.read_from_device(raw_slice) {
                Ok(v) => v,
                Err(e) => {
                    exit_reason = Some(classify_wasapi_error(&e));
                    packet_err = true;
                    break;
                }
            };
            if frames_read == 0 {
                break;
            }
            let read_samples = (frames_read as usize).saturating_mul(2);
            if info.flags.silent {
                if let Some(dst) = f32_stereo.get_mut(..read_samples) {
                    dst.fill(0.0);
                    if let Some(tap) = clipper_tap.as_mut() {
                        tap.push_interleaved(dst);
                    }
                }
            } else {
                let read_bytes = (frames_read as usize).saturating_mul(block_align);
                let valid_raw = raw_slice.get(..read_bytes).unwrap_or(&[]);
                let decoded =
                    decode_wasapi_bytes_to_stereo_f32(valid_raw, &sample_desc, &mut f32_stereo);
                if let Some(src) = f32_stereo.get(..decoded.saturating_mul(2)) {
                    if let Some(tap) = clipper_tap.as_mut() {
                        tap.push_interleaved(src);
                    }
                }
            }
        }
        if packet_err {
            break;
        }
    }
    // --- END HOT LOOP ---

    let _ = audio_client.stop_stream();
    if let Some(kind) = exit_reason {
        tracing::warn!(target = %target, pid, ?kind, "Process loopback worker exited");
    }
    clipper_tap
}

// ============================================================================
// Dedicated 48 kHz Mixer Thread (Also Serves as Dummy Silent Clock)
// ============================================================================

fn run_mixer_thread(
    mut mixer: Box<AudioMixer>,
    mut mic_cons: HeapCons<f32>,
    mut vmic_prod: HeapProd<f32>,
    mut mon_prod: HeapProd<f32>,
    block_frames: usize,
    vmic_connected: Arc<AtomicBool>,
    mon_connected: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
) -> (Box<AudioMixer>, HeapCons<f32>, HeapProd<f32>, HeapProd<f32>) {
    let _mmcss = MmcssAudioGuard::enter_pro_audio();
    let timer = HighResWaitableTimer::new();

    let block_samples = block_frames.saturating_mul(2);
    let mut mic_buf = vec![0.0_f32; block_samples];
    let mut vmic_buf = vec![0.0_f32; block_samples];
    let mut mon_buf = vec![0.0_f32; block_samples];

    let block_ns = (block_frames as u64).saturating_mul(1_000_000_000)
        / u64::from(crate::INTERNAL_SAMPLE_RATE_HZ);
    let block_dur = Duration::from_nanos(block_ns.max(500_000));
    let max_lag = Duration::from_millis(250);
    let mut next_tick = Instant::now() + block_dur;

    // --- REAL-TIME 48 kHz MIXER HOT LOOP (zero alloc, zero lock, zero logging, zero panics) ---
    while !stop_flag.load(Ordering::Acquire) {
        let popped = mic_cons.pop_slice(&mut mic_buf);
        if popped < block_samples {
            if let Some(tail) = mic_buf.get_mut(popped..) {
                tail.fill(0.0);
            }
        }

        mixer.process_block(&mic_buf, &mut vmic_buf, &mut mon_buf);

        if vmic_connected.load(Ordering::Acquire) {
            let _ = vmic_prod.push_slice(&vmic_buf);
        }
        if mon_connected.load(Ordering::Acquire) {
            let _ = mon_prod.push_slice(&mon_buf);
        }

        let now = Instant::now();
        if now < next_tick {
            let sleep_for = next_tick.saturating_duration_since(now);
            if let Some(ref hrt) = timer {
                hrt.sleep_duration(sleep_for);
            } else {
                thread::sleep(sleep_for);
            }
            next_tick += block_dur;
        } else if now.saturating_duration_since(next_tick) > max_lag {
            next_tick = now + block_dur;
        } else {
            next_tick += block_dur;
        }
    }
    // --- END HOT LOOP ---

    (mixer, mic_cons, vmic_prod, mon_prod)
}

// ============================================================================
// Supervisor Thread: IMMNotificationClient + CallbackWatchdog + Hot-Rebind
// ============================================================================

struct ActiveStreamHandle<T> {
    device_id: String,
    stop_flag: Arc<AtomicBool>,
    watchdog: Arc<CallbackWatchdog>,
    join: JoinHandle<T>,
}

struct LoopbackHandle {
    target: String,
    stop_flag: Arc<AtomicBool>,
    join: JoinHandle<Option<ClipperTap>>,
}

struct EndpointBindings {
    capture_id: Option<String>,
    vmic_id: Option<String>,
    monitor_id: Option<String>,
}

fn resolve_bindings(config: &AudioBackendConfig) -> EndpointBindings {
    let inputs = enumerate_devices(Direction::Capture).unwrap_or_default();
    let outputs = enumerate_devices(Direction::Render).unwrap_or_default();

    let capture_id = select_capture_device_id(&inputs, config.input_device_id.as_deref());
    let vmic_id = select_virtual_mic_device_id(&outputs, &config.virtual_mic_name);
    let monitor_id = select_monitor_device_id(
        &outputs,
        config.output_device_id.as_deref(),
        vmic_id.as_deref(),
    );

    EndpointBindings {
        capture_id,
        vmic_id,
        monitor_id,
    }
}

fn stop_and_reclaim_capture(
    slot: &mut Option<ActiveStreamHandle<HeapProd<f32>>>,
    prod_slot: &mut Option<HeapProd<f32>>,
) {
    if let Some(handle) = slot.take() {
        handle.stop_flag.store(true, Ordering::Release);
        if let Ok(prod) = handle.join.join() {
            *prod_slot = Some(prod);
        }
    }
}

fn stop_and_reclaim_render(
    slot: &mut Option<ActiveStreamHandle<HeapCons<f32>>>,
    cons_slot: &mut Option<HeapCons<f32>>,
    connected_flag: &AtomicBool,
) {
    connected_flag.store(false, Ordering::Release);
    if let Some(handle) = slot.take() {
        handle.stop_flag.store(true, Ordering::Release);
        if let Ok(cons) = handle.join.join() {
            *cons_slot = Some(cons);
        }
    }
}

/// Pure supervisor state helper checking whether any expected WASAPI stream needs hot-rebind.
#[inline]
fn supervisor_has_missing_stream(
    capture_missing: bool,
    expected_vmic_device: bool,
    vmic_missing: bool,
    mon_missing: bool,
    loopback_expected: bool,
    loopback_missing: bool,
) -> bool {
    capture_missing
        || mon_missing
        || (expected_vmic_device && vmic_missing)
        || (loopback_expected && loopback_missing)
}

/// Pure aggregate health check across Capture, Virtual Mic (VB-Cable), and Monitor Out.
#[inline]
fn evaluate_supervisor_health(
    expected_capture: bool,
    capture_healthy: bool,
    expected_vmic: bool,
    vmic_healthy: bool,
    expected_mon: bool,
    mon_healthy: bool,
) -> bool {
    let capture_ok = !expected_capture || capture_healthy;
    let vmic_ok = !expected_vmic || vmic_healthy;
    let mon_ok = !expected_mon || mon_healthy;
    capture_ok && vmic_ok && mon_ok && (capture_healthy || vmic_healthy || mon_healthy)
}

fn stop_and_reclaim_loopback(
    slot: &mut Option<LoopbackHandle>,
    tap_slot: &mut Option<ClipperTap>,
) {
    if let Some(handle) = slot.take() {
        handle.stop_flag.store(true, Ordering::Release);
        if let Ok(tap) = handle.join.join() {
            *tap_slot = tap;
        }
    }
}

fn run_supervisor_thread(
    config: AudioBackendConfig,
    mic_prod_init: HeapProd<f32>,
    vmic_cons_init: HeapCons<f32>,
    mon_cons_init: HeapCons<f32>,
    clipper_tap_init: Option<ClipperTap>,
    backend_watchdog: Arc<CallbackWatchdog>,
    silent_detector: Arc<SilentZeroDetector>,
    vmic_connected: Arc<AtomicBool>,
    mon_connected: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
) -> Option<ClipperTap> {
    let _com = ComInitGuard::init_mta();
    let signals = Arc::new(DeviceChangeSignals::new());
    let _notif_guard = DeviceNotificationGuard::register(Arc::clone(&signals));

    let mut mic_prod_opt = Some(mic_prod_init);
    let mut vmic_cons_opt = Some(vmic_cons_init);
    let mut mon_cons_opt = Some(mon_cons_init);
    let mut clipper_tap_opt = clipper_tap_init;

    let mut capture_stream: Option<ActiveStreamHandle<HeapProd<f32>>> = None;
    let mut vmic_stream: Option<ActiveStreamHandle<HeapCons<f32>>> = None;
    let mut mon_stream: Option<ActiveStreamHandle<HeapCons<f32>>> = None;
    let mut loopback_stream: Option<LoopbackHandle> = None;

    let mut last_topology_epoch = signals.topology_epoch.load(Ordering::Acquire);
    let mut last_rebind_attempt = Instant::now() - Duration::from_millis(REBIND_RETRY_INTERVAL_MS);
    let mut expected_capture_device = false;
    let mut expected_vmic_device = false;
    let mut expected_mon_device = false;

    while !stop_flag.load(Ordering::Acquire) {
        let mut needs_rebind = false;

        // 1. Check IMMNotificationClient topology / default-device change events.
        let current_epoch = signals.topology_epoch.load(Ordering::Acquire);
        if current_epoch != last_topology_epoch {
            last_topology_epoch = current_epoch;
            needs_rebind = true;
            tracing::info!(epoch = current_epoch, "WASAPI topology/default device changed");
        }

        // 2. Reclaim any workers that exited (USB unplug, Exclusive Mode steal, process exit).
        if let Some(ref handle) = capture_stream {
            if handle.join.is_finished() {
                tracing::warn!("WASAPI capture worker exited; switching to dummy silent clock");
                stop_and_reclaim_capture(&mut capture_stream, &mut mic_prod_opt);
                silent_detector.reset();
            } else if handle.watchdog.evaluate() == WatchdogStatus::FallbackDummyClock {
                tracing::warn!("WASAPI capture callback stalled >500 ms; tearing down for dummy clock fallback");
                stop_and_reclaim_capture(&mut capture_stream, &mut mic_prod_opt);
                silent_detector.reset();
            }
        }

        if let Some(ref handle) = vmic_stream {
            if handle.join.is_finished()
                || handle.watchdog.evaluate() == WatchdogStatus::FallbackDummyClock
            {
                tracing::warn!("WASAPI VB-Cable virtual mic stalled/disconnected; tearing down");
                stop_and_reclaim_render(&mut vmic_stream, &mut vmic_cons_opt, &vmic_connected);
            }
        }

        if let Some(ref handle) = mon_stream {
            if handle.join.is_finished()
                || handle.watchdog.evaluate() == WatchdogStatus::FallbackDummyClock
            {
                tracing::warn!("WASAPI monitor render stalled/disconnected; tearing down");
                stop_and_reclaim_render(&mut mon_stream, &mut mon_cons_opt, &mon_connected);
            }
        }

        if let Some(ref handle) = loopback_stream {
            if handle.join.is_finished() {
                stop_and_reclaim_loopback(&mut loopback_stream, &mut clipper_tap_opt);
            }
        }

        // 3. Attempt hot-rebind if topology changed or any desired stream (including VB-Cable vmic) is unbound.
        let retry_due =
            last_rebind_attempt.elapsed() >= Duration::from_millis(REBIND_RETRY_INTERVAL_MS);
        let any_missing = supervisor_has_missing_stream(
            capture_stream.is_none(),
            expected_vmic_device,
            vmic_stream.is_none(),
            mon_stream.is_none(),
            config.loopback_target.is_some(),
            loopback_stream.is_none(),
        );

        if needs_rebind || (any_missing && retry_due) {
            last_rebind_attempt = Instant::now();
            let bindings = resolve_bindings(&config);
            expected_capture_device =
                bindings.capture_id.is_some() || config.input_device_id.is_some();
            expected_vmic_device = expected_vmic_device || bindings.vmic_id.is_some();
            expected_mon_device =
                bindings.monitor_id.is_some() || config.output_device_id.is_some();

            // Handle DisplayPort wake hijack / default device switch on unbound/auto endpoints.
            if let (Some(ref current), Some(ref desired)) =
                (&capture_stream, &bindings.capture_id)
            {
                if &current.device_id != desired {
                    tracing::info!(old = %current.device_id, new = %desired, "Rebinding capture to updated device");
                    stop_and_reclaim_capture(&mut capture_stream, &mut mic_prod_opt);
                }
            }
            if let (Some(ref current), Some(ref desired)) = (&vmic_stream, &bindings.vmic_id) {
                if &current.device_id != desired {
                    stop_and_reclaim_render(&mut vmic_stream, &mut vmic_cons_opt, &vmic_connected);
                }
            }
            if let (Some(ref current), Some(ref desired)) = (&mon_stream, &bindings.monitor_id) {
                if &current.device_id != desired {
                    tracing::info!(old = %current.device_id, new = %desired, "Rebinding monitor to updated device");
                    stop_and_reclaim_render(&mut mon_stream, &mut mon_cons_opt, &mon_connected);
                }
            }

            if capture_stream.is_none() {
                if let (Some(dev_id), Some(prod)) = (bindings.capture_id, mic_prod_opt.take()) {
                    backend_watchdog.begin_rebind();
                    let w_stop = Arc::new(AtomicBool::new(false));
                    let w_wd = Arc::new(CallbackWatchdog::new(DEFAULT_WATCHDOG_STALL_MS));
                    w_wd.record_heartbeat();
                    let w_stop_clone = Arc::clone(&w_stop);
                    let w_wd_clone = Arc::clone(&w_wd);
                    let sd_clone = Arc::clone(&silent_detector);
                    let dev_clone = dev_id.clone();
                    match thread::Builder::new()
                        .name("wasapi-mic-cap".to_string())
                        .spawn(move || {
                            run_capture_worker(dev_clone, prod, w_wd_clone, sd_clone, w_stop_clone)
                        }) {
                        Ok(join) => {
                            capture_stream = Some(ActiveStreamHandle {
                                device_id: dev_id,
                                stop_flag: w_stop,
                                watchdog: w_wd,
                                join,
                            });
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "Failed to spawn mic capture thread");
                        }
                    }
                }
            }

            if vmic_stream.is_none() {
                if let (Some(dev_id), Some(cons)) = (bindings.vmic_id, vmic_cons_opt.take()) {
                    let w_stop = Arc::new(AtomicBool::new(false));
                    let w_wd = Arc::new(CallbackWatchdog::new(DEFAULT_WATCHDOG_STALL_MS));
                    w_wd.record_heartbeat();
                    let w_stop_clone = Arc::clone(&w_stop);
                    let w_wd_clone = Arc::clone(&w_wd);
                    let dev_clone = dev_id.clone();
                    vmic_connected.store(true, Ordering::Release);
                    match thread::Builder::new()
                        .name("wasapi-vmic-ren".to_string())
                        .spawn(move || {
                            run_render_worker("vmic-render", dev_clone, cons, w_wd_clone, w_stop_clone)
                        }) {
                        Ok(join) => {
                            vmic_stream = Some(ActiveStreamHandle {
                                device_id: dev_id,
                                stop_flag: w_stop,
                                watchdog: w_wd,
                                join,
                            });
                        }
                        Err(err) => {
                            vmic_connected.store(false, Ordering::Release);
                            tracing::warn!(error = %err, "Failed to spawn VB-Cable render thread");
                        }
                    }
                }
            }

            if mon_stream.is_none() {
                if let (Some(dev_id), Some(cons)) = (bindings.monitor_id, mon_cons_opt.take()) {
                    let w_stop = Arc::new(AtomicBool::new(false));
                    let w_wd = Arc::new(CallbackWatchdog::new(DEFAULT_WATCHDOG_STALL_MS));
                    w_wd.record_heartbeat();
                    let w_stop_clone = Arc::clone(&w_stop);
                    let w_wd_clone = Arc::clone(&w_wd);
                    let dev_clone = dev_id.clone();
                    mon_connected.store(true, Ordering::Release);
                    match thread::Builder::new()
                        .name("wasapi-mon-ren".to_string())
                        .spawn(move || {
                            run_render_worker(
                                "monitor-render",
                                dev_clone,
                                cons,
                                w_wd_clone,
                                w_stop_clone,
                            )
                        }) {
                        Ok(join) => {
                            mon_stream = Some(ActiveStreamHandle {
                                device_id: dev_id,
                                stop_flag: w_stop,
                                watchdog: w_wd,
                                join,
                            });
                        }
                        Err(err) => {
                            mon_connected.store(false, Ordering::Release);
                            tracing::warn!(error = %err, "Failed to spawn monitor render thread");
                        }
                    }
                }
            }

            if loopback_stream.is_none() {
                if let Some(ref target) = config.loopback_target {
                    if clipper_tap_opt.is_some() {
                        let tap = clipper_tap_opt.take();
                        let l_stop = Arc::new(AtomicBool::new(false));
                        let l_stop_clone = Arc::clone(&l_stop);
                        let t_clone = target.clone();
                        match thread::Builder::new()
                            .name("wasapi-proc-loop".to_string())
                            .spawn(move || {
                                run_process_loopback_worker(t_clone, tap, l_stop_clone)
                            }) {
                            Ok(join) => {
                                loopback_stream = Some(LoopbackHandle {
                                    target: target.clone(),
                                    stop_flag: l_stop,
                                    join,
                                });
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "Failed to spawn process loopback thread");
                            }
                        }
                    }
                }
            }
        }

        // 4. Update aggregate backend watchdog status (including VB-Cable virtual mic health).
        let capture_healthy = capture_stream
            .as_ref()
            .is_some_and(|h| h.watchdog.evaluate() == WatchdogStatus::Active);
        let vmic_healthy = vmic_stream
            .as_ref()
            .is_some_and(|h| h.watchdog.evaluate() == WatchdogStatus::Active);
        let mon_healthy = mon_stream
            .as_ref()
            .is_some_and(|h| h.watchdog.evaluate() == WatchdogStatus::Active);
        if evaluate_supervisor_health(
            expected_capture_device,
            capture_healthy,
            expected_vmic_device,
            vmic_healthy,
            expected_mon_device,
            mon_healthy,
        ) {
            backend_watchdog.record_heartbeat();
        } else {
            let _ = backend_watchdog.evaluate();
        }

        thread::sleep(Duration::from_millis(SUPERVISOR_POLL_MS));
    }

    stop_and_reclaim_capture(&mut capture_stream, &mut mic_prod_opt);
    stop_and_reclaim_render(&mut vmic_stream, &mut vmic_cons_opt, &vmic_connected);
    stop_and_reclaim_render(&mut mon_stream, &mut mon_cons_opt, &mon_connected);
    stop_and_reclaim_loopback(&mut loopback_stream, &mut clipper_tap_opt);

    clipper_tap_opt
}

// ============================================================================
// WasapiBackend Public Implementation
// ============================================================================

struct RunningHandles {
    stop_flag: Arc<AtomicBool>,
    mixer_join: JoinHandle<(Box<AudioMixer>, HeapCons<f32>, HeapProd<f32>, HeapProd<f32>)>,
    supervisor_join: JoinHandle<Option<ClipperTap>>,
}

struct BackendState {
    mixer: Option<Box<AudioMixer>>,
    mixer_control: Option<MixerControl>,
    clipper_tap: Option<ClipperTap>,
    running: Option<RunningHandles>,
}

/// Windows WASAPI implementation of `AudioBackend`.
pub struct WasapiBackend {
    state: Mutex<BackendState>,
    watchdog: Arc<CallbackWatchdog>,
    silent_zero: Arc<SilentZeroDetector>,
}

impl WasapiBackend {
    pub fn new() -> Self {
        let (mixer, control) = AudioMixer::new_pair();
        Self {
            state: Mutex::new(BackendState {
                mixer: Some(Box::new(mixer)),
                mixer_control: Some(control),
                clipper_tap: None,
                running: None,
            }),
            watchdog: Arc::new(CallbackWatchdog::new(DEFAULT_WATCHDOG_STALL_MS)),
            silent_zero: Arc::new(SilentZeroDetector::new(SILENT_ZERO_FRAMES_THRESHOLD)),
        }
    }

    pub fn with_mixer_and_clipper(mixer: AudioMixer, clipper_tap: Option<ClipperTap>) -> Self {
        Self {
            state: Mutex::new(BackendState {
                mixer: Some(Box::new(mixer)),
                mixer_control: None,
                clipper_tap,
                running: None,
            }),
            watchdog: Arc::new(CallbackWatchdog::new(DEFAULT_WATCHDOG_STALL_MS)),
            silent_zero: Arc::new(SilentZeroDetector::new(SILENT_ZERO_FRAMES_THRESHOLD)),
        }
    }

    /// Returns the lock-free callback watchdog for health monitoring.
    pub fn watchdog(&self) -> &Arc<CallbackWatchdog> {
        &self.watchdog
    }

    /// Returns the lock-free 500 ms silent-zero privacy mic detector.
    pub fn silent_zero_detector(&self) -> &Arc<SilentZeroDetector> {
        &self.silent_zero
    }

    /// Takes ownership of the `MixerControl` created by `WasapiBackend::new()` for command/telemetry routing.
    pub fn take_mixer_control(&self) -> Option<MixerControl> {
        self.state
            .lock()
            .ok()
            .and_then(|mut guard| guard.mixer_control.take())
    }

    /// Attaches a `ClipperTap` to receive 48 kHz stereo frames from the Process Loopback stream.
    pub fn set_clipper_tap(&self, tap: ClipperTap) -> Result<(), BackendError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| BackendError::StreamError("backend state lock poisoned".to_string()))?;
        if guard.running.is_some() {
            return Err(BackendError::StreamError(
                "cannot replace clipper tap while WASAPI backend is running".to_string(),
            ));
        }
        guard.clipper_tap = Some(tap);
        Ok(())
    }
}

impl Default for WasapiBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WasapiBackend {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl AudioBackend for WasapiBackend {
    fn start(&mut self, config: AudioBackendConfig) -> Result<(), BackendError> {
        if config.sample_rate_hz == 0 || config.channels == 0 {
            return Err(BackendError::StreamError(format!(
                "invalid AudioBackendConfig: rate={} channels={}",
                config.sample_rate_hz, config.channels
            )));
        }

        // Stop any existing session cleanly before restarting.
        {
            let is_running = self
                .state
                .lock()
                .map_err(|_| BackendError::StreamError("backend state lock poisoned".to_string()))?
                .running
                .is_some();
            if is_running {
                self.stop()?;
            }
        }

        let (mixer, clipper_tap) = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| BackendError::StreamError("backend state lock poisoned".to_string()))?;
            let mixer = guard
                .mixer
                .take()
                .unwrap_or_else(|| Box::new(AudioMixer::new_pair().0));
            let tap = guard.clipper_tap.take();
            (mixer, tap)
        };

        let (mic_prod, mic_cons) = HeapRb::<f32>::new(SPSC_CAPACITY_SAMPLES).split();
        let (vmic_prod, vmic_cons) = HeapRb::<f32>::new(SPSC_CAPACITY_SAMPLES).split();
        let (mon_prod, mon_cons) = HeapRb::<f32>::new(SPSC_CAPACITY_SAMPLES).split();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let vmic_connected = Arc::new(AtomicBool::new(false));
        let mon_connected = Arc::new(AtomicBool::new(false));
        let block_frames = (config.buffer_frames as usize).clamp(128, 1024);

        self.silent_zero.reset();
        self.watchdog.begin_rebind();

        let mixer_stop = Arc::clone(&stop_flag);
        let mixer_vmic = Arc::clone(&vmic_connected);
        let mixer_mon = Arc::clone(&mon_connected);
        let mixer_join = thread::Builder::new()
            .name("klipdeck-wasapi-mixer".to_string())
            .spawn(move || {
                run_mixer_thread(
                    mixer,
                    mic_cons,
                    vmic_prod,
                    mon_prod,
                    block_frames,
                    mixer_vmic,
                    mixer_mon,
                    mixer_stop,
                )
            })
            .map_err(|e| BackendError::StreamError(format!("spawn mixer thread failed: {e}")))?;

        let sup_stop = Arc::clone(&stop_flag);
        let sup_wd = Arc::clone(&self.watchdog);
        let sup_sd = Arc::clone(&self.silent_zero);
        let sup_vmic = Arc::clone(&vmic_connected);
        let sup_mon = Arc::clone(&mon_connected);
        let supervisor_join = thread::Builder::new()
            .name("klipdeck-wasapi-sup".to_string())
            .spawn(move || {
                run_supervisor_thread(
                    config,
                    mic_prod,
                    vmic_cons,
                    mon_cons,
                    clipper_tap,
                    sup_wd,
                    sup_sd,
                    sup_vmic,
                    sup_mon,
                    sup_stop,
                )
            })
            .map_err(|e| {
                stop_flag.store(true, Ordering::Release);
                BackendError::StreamError(format!("spawn supervisor thread failed: {e}"))
            })?;

        let mut guard = self
            .state
            .lock()
            .map_err(|_| BackendError::StreamError("backend state lock poisoned".to_string()))?;
        guard.running = Some(RunningHandles {
            stop_flag,
            mixer_join,
            supervisor_join,
        });

        Ok(())
    }

    fn stop(&mut self) -> Result<(), BackendError> {
        let running = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| BackendError::StreamError("backend state lock poisoned".to_string()))?;
            guard.running.take()
        };
        let Some(handles) = running else {
            return Err(BackendError::NotStarted);
        };

        handles.stop_flag.store(true, Ordering::Release);
        let recovered_tap = handles.supervisor_join.join().unwrap_or(None);
        let recovered_mixer = handles.mixer_join.join().ok().map(|(m, _, _, _)| m);
        self.silent_zero.reset();

        if let Ok(mut guard) = self.state.lock() {
            if let Some(m) = recovered_mixer {
                guard.mixer = Some(m);
            }
            if recovered_tap.is_some() {
                guard.clipper_tap = recovered_tap;
            }
        }
        Ok(())
    }

    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>, BackendError> {
        enumerate_devices(Direction::Capture)
    }

    fn list_output_devices(&self) -> Result<Vec<AudioDeviceInfo>, BackendError> {
        enumerate_devices(Direction::Render)
    }

    fn watchdog_status(&self) -> WatchdogStatus {
        self.watchdog.evaluate()
    }

    fn silent_zero_mic_detected(&self) -> bool {
        self.silent_zero.is_detected()
    }
}

// ============================================================================
// Unit & Windows Smoke Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_devices() -> (Vec<AudioDeviceInfo>, Vec<AudioDeviceInfo>) {
        let inputs = vec![
            AudioDeviceInfo {
                id: "mic-usb".to_string(),
                name: "Microphone (FIFINE USB Audio)".to_string(),
                is_default: true,
                is_virtual: false,
                sample_rate_hz: 48_000,
                channels: 2,
            },
            AudioDeviceInfo {
                id: "vb-out".to_string(),
                name: "CABLE Output (VB-Audio Virtual Cable)".to_string(),
                is_default: false,
                is_virtual: true,
                sample_rate_hz: 48_000,
                channels: 2,
            },
            AudioDeviceInfo {
                id: "bt-hfp".to_string(),
                name: "Headset (WH-1000XM5 Hands-Free AG Audio)".to_string(),
                is_default: false,
                is_virtual: false,
                sample_rate_hz: 16_000,
                channels: 1,
            },
        ];
        let outputs = vec![
            AudioDeviceInfo {
                id: "dp-mon".to_string(),
                name: "DELL U2723QE (NVIDIA High Definition Audio)".to_string(),
                is_default: true,
                is_virtual: false,
                sample_rate_hz: 48_000,
                channels: 2,
            },
            AudioDeviceInfo {
                id: "vb-in".to_string(),
                name: "CABLE Input (VB-Audio Virtual Cable)".to_string(),
                is_default: false,
                is_virtual: true,
                sample_rate_hz: 48_000,
                channels: 2,
            },
        ];
        (inputs, outputs)
    }

    #[test]
    fn classifies_vbcable_bt_hfp_and_exclusive_mode_conflicts() {
        assert!(is_virtual_cable_name("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(is_virtual_cable_name("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(!is_virtual_cable_name("Speakers (Realtek High Definition Audio)"));

        assert!(is_vbcable_render_endpoint("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(!is_vbcable_render_endpoint("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(is_vbcable_capture_endpoint("CABLE Output (VB-Audio Virtual Cable)"));

        assert!(is_bluetooth_hfp_endpoint("Headset (AirPods Hands-Free AG Audio)", 16_000, 1));
        assert!(is_bluetooth_hfp_endpoint("Generic BT Mono", 8_000, 1));
        assert!(!is_bluetooth_hfp_endpoint("Headphones (AirPods Stereo)", 48_000, 2));

        assert_eq!(
            classify_wasapi_hresult(HRESULT_AUDCLNT_E_DEVICE_IN_USE),
            WasapiErrorKind::ExclusiveModeConflict
        );
        assert_eq!(
            classify_wasapi_hresult(HRESULT_AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED),
            WasapiErrorKind::ExclusiveModeConflict
        );
        assert_eq!(
            classify_wasapi_hresult(HRESULT_AUDCLNT_E_DEVICE_INVALIDATED),
            WasapiErrorKind::DeviceInvalidated
        );
        assert_eq!(
            classify_wasapi_hresult(HRESULT_AUDCLNT_E_SERVICE_NOT_RUNNING),
            WasapiErrorKind::AudioServiceStopped
        );

        let (inputs, outputs) = sample_devices();
        assert_eq!(select_capture_device_id(&inputs, None).as_deref(), Some("mic-usb"));
        let vmic = select_virtual_mic_device_id(&outputs, "KlipDeck Virtual Mic");
        assert_eq!(vmic.as_deref(), Some("vb-in"));
        assert_eq!(
            select_monitor_device_id(&outputs, None, vmic.as_deref()).as_deref(),
            Some("dp-mon")
        );
    }

    #[test]
    fn resolves_root_process_pid_for_multiprocess_discord() {
        let procs = vec![
            (1010, 400, "explorer.exe"),
            (2200, 1010, "Discord.exe"),
            (2250, 2200, "Discord.exe"),
            (2280, 2200, "Discord.exe"),
        ];
        assert_eq!(select_root_process_pid(&procs, "Discord.exe"), Some(2200));
        assert_eq!(select_root_process_pid(&procs, "discord"), Some(2200));
        assert_eq!(select_root_process_pid(&procs, "4567"), Some(4567));
        assert_eq!(select_root_process_pid(&procs, "nonexistent.exe"), None);
    }

    #[test]
    fn adaptive_drift_controller_converges_without_underrun_or_overrun() {
        let mut ctrl = AdaptiveDriftController::new(AdaptiveDriftConfig::default());
        let mut fill_frames = TARGET_RING_FRAMES as f64;
        let crystal_drift = 1.0003; // +300 ppm clock drift
        let nominal_in_frames = 128.0;
        let dt_sec = nominal_in_frames / 48_000.0;

        for _ in 0..8_000 {
            let rel_ratio = ctrl.update(fill_frames.round().max(0.0) as usize, dt_sec);
            let produced = nominal_in_frames * rel_ratio * crystal_drift;
            let consumed = nominal_in_frames;
            fill_frames = (fill_frames + produced - consumed).clamp(0.0, SPSC_CAPACITY_FRAMES as f64);
            assert!(fill_frames > 100.0 && fill_frames < (SPSC_CAPACITY_FRAMES - 100) as f64);
        }

        assert!(
            (fill_frames - TARGET_RING_FRAMES as f64).abs() < 120.0,
            "drift loop did not stay centered near target: fill={fill_frames}"
        );
        assert!(
            (ctrl.current_rel_ratio() - (1.0 / crystal_drift)).abs() < 0.0005,
            "controller did not track crystal drift: rel_ratio={}",
            ctrl.current_rel_ratio()
        );
    }

    #[test]
    fn sample_decode_encode_handles_mono_hfp_pcm16_and_f32_cleanly() {
        let mono_fmt = SampleFormatDesc {
            sample_rate_hz: 16_000,
            channels: 1,
            block_align: 2,
            encoding: SampleEncoding::I16,
        };
        let mut raw_in = Vec::new();
        raw_in.extend_from_slice(&16_384_i16.to_le_bytes());
        raw_in.extend_from_slice(&(-16_384_i16).to_le_bytes());

        let mut stereo_out = [0.0_f32; 4];
        let frames = decode_wasapi_bytes_to_stereo_f32(&raw_in, &mono_fmt, &mut stereo_out);
        assert_eq!(frames, 2);
        assert!((stereo_out[0] - 0.5).abs() < 1e-3);
        assert!((stereo_out[1] - 0.5).abs() < 1e-3);
        assert!((stereo_out[2] + 0.5).abs() < 1e-3);
        assert!((stereo_out[3] + 0.5).abs() < 1e-3);

        let stereo_f32_fmt = SampleFormatDesc {
            sample_rate_hz: 48_000,
            channels: 2,
            block_align: 8,
            encoding: SampleEncoding::F32,
        };
        let mut raw_roundtrip = [0_u8; 16];
        let written =
            encode_stereo_f32_to_wasapi_bytes(&stereo_out, 2, &stereo_f32_fmt, &mut raw_roundtrip);
        assert_eq!(written, 16);
        let mut decoded_back = [0.0_f32; 4];
        let frames_back =
            decode_wasapi_bytes_to_stereo_f32(&raw_roundtrip, &stereo_f32_fmt, &mut decoded_back);
        assert_eq!(frames_back, 2);
        for (a, b) in stereo_out.iter().zip(decoded_back.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn fixed_ring_f32_wraps_without_overflow_or_allocation() {
        let mut ring = FixedRingF32::with_power_of_two_capacity(16);
        assert_eq!(ring.capacity(), 16);
        let a = [1.0_f32; 12];
        assert_eq!(ring.push_slice(&a), 12);
        let mut out = [0.0_f32; 10];
        assert_eq!(ring.pop_slice(&mut out), 10);
        assert_eq!(ring.len(), 2);

        let b = [2.0_f32; 20];
        assert_eq!(ring.push_slice(&b), 14);
        assert_eq!(ring.len(), 16);
    }

    #[test]
    fn async_resampler_handles_bt_hfp_8k_16k_44k_48k_96k_and_ratio_adjustments() {
        for &rate in &[8_000_u32, 16_000, 44_100, 48_000, 96_000] {
            let mut resampler = build_async_resampler(rate, 48_000, CAPTURE_RESAMPLER_CHUNK_FRAMES)
                .expect("build capture resampler");
            let in_frames = resampler.input_frames_next();
            let out_max = resampler.output_frames_max();
            assert!(in_frames > 0 && out_max > 0);
            let input_buf = vec![0.25_f32; in_frames * 2];
            let mut output_buf = vec![0.0_f32; out_max * 2];
            let in_adp = InterleavedSlice::new(&input_buf, 2, in_frames).expect("in adapter");
            let mut out_adp =
                InterleavedSlice::new_mut(&mut output_buf, 2, out_max).expect("out adapter");
            let (_consumed, produced) = resampler
                .process_into_buffer(&in_adp, &mut out_adp, None)
                .expect("process resample");
            assert!(produced > 0, "produced 0 frames for rate={rate}");
            resampler
                .set_resample_ratio_relative(1.001, true)
                .expect("adjust relative ratio");
        }
    }

    #[test]
    fn wasapi_backend_lifecycle_and_device_enumeration_smoke() {
        let mut backend = WasapiBackend::new();
        assert!(backend.take_mixer_control().is_some());
        assert!(!backend.silent_zero_mic_detected());

        let _inputs = backend.list_input_devices();
        let _outputs = backend.list_output_devices();

        backend
            .start(AudioBackendConfig::default())
            .expect("start WasapiBackend");
        std::thread::sleep(Duration::from_millis(80));
        let _status = backend.watchdog_status();
        backend.stop().expect("stop WasapiBackend");
        assert!(matches!(backend.stop(), Err(BackendError::NotStarted)));
    }

    #[test]
    fn supervisor_triggers_rebind_and_flags_unhealthy_when_virtual_mic_stalls() {
        // Virtual mic expected (VB-Cable installed) + torn down on >500ms stall:
        assert!(supervisor_has_missing_stream(
            false, // capture alive
            true,  // expected_vmic_device
            true,  // vmic_stream torn down
            false, // mon alive
            false,
            false,
        ));
        assert!(!evaluate_supervisor_health(
            true,  // expected capture
            true,  // capture healthy
            true,  // expected vmic
            false, // vmic stalled/missing!
            true,  // expected mon
            true,  // mon healthy
        ));

        // Once vmic rebinds and records heartbeat, aggregate health recovers cleanly:
        assert!(!supervisor_has_missing_stream(false, true, false, false, false, false));
        assert!(evaluate_supervisor_health(true, true, true, true, true, true));

        // If VB-Cable is not installed on host, capture + monitor alone can be healthy:
        assert!(!supervisor_has_missing_stream(false, false, true, false, false, false));
        assert!(evaluate_supervisor_health(true, true, false, false, true, true));
    }
}
