//! Linux PipeWire audio backend (Milestone 3).
//!
//! Runs `pipewire 0.10.1` (`MainLoopBox`, `ContextBox`, `pipewire::channel`) on a dedicated OS
//! thread (`std::thread::spawn`, never Tokio). Registers a real PipeWire virtual microphone
//! `adapter` node (`factory.name = support.null-audio-sink`, `node.name = klipdeck_virtual_mic`,
//! `media.class = Audio/Source/Virtual`, `FL,FR`) fed by a playback stream (`Direction::Output`,
//! `target.object = klipdeck_virtual_mic`, `node.dont-reconnect = true`), decouples physical mic,
//! local monitor, and optional target-app loopback streams at the I/O boundary via `rubato`
//! asynchronous resampling into the locked 48 kHz `AudioMixer` graph, drives `SilentZeroDetector`
//! and `CallbackWatchdog` (>500 ms stall -> dummy silent clock fallback + automatic hot-rebind),
//! and guarantees zero orphaned PipeWire nodes on `Drop`.

use std::cell::{Cell, RefCell};
use std::io::Cursor;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::channel as pw_channel;
use pw::context::ContextBox;
use pw::core::{Core, PW_ID_CORE};
use pw::loop_::Timeout;
use pw::main_loop::MainLoopBox;
use pw::properties::properties;
use pw::proxy::ProxyT;
use pw::registry::RegistryBox;
use pw::spa;
use pw::spa::param::format::{MediaSubtype, MediaType};
use pw::spa::param::format_utils;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Pod, Value};
use pw::stream::{StreamBox, StreamFlags, StreamListener};
use pw::types::ObjectType;
use ringbuf::traits::*;
use ringbuf::{HeapCons, HeapProd, HeapRb};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable, Async, FixedAsync, PolynomialDegree, Resampler, SincInterpolationParameters,
    SincInterpolationType, WindowFunction,
};

use crate::backend::{
    AudioBackend, AudioBackendConfig, AudioDeviceInfo, BackendError, CallbackWatchdog,
    SilentZeroDetector, WatchdogStatus, DEFAULT_WATCHDOG_STALL_MS, SILENT_ZERO_FRAMES_THRESHOLD,
};
use crate::clipper::ClipperTap;
use crate::denoise::enable_ftz_daz;
use crate::mixer::{AudioMixer, MixerControl, MixerTelemetry};
use crate::{INTERNAL_CHANNELS, INTERNAL_SAMPLE_RATE_HZ};

const MAX_CALLBACK_FRAMES: usize = 8192;
const BOUNDARY_STAGING_FRAMES: usize = 16_384;
const RINGBUF_FRAME_CAP: usize = 16_384;
const TARGET_DRIFT_RING_FRAMES: usize = 1_024;
const MAX_MIC_RING_BACKLOG_FRAMES: usize = 2_048;
const TRIM_MIC_RING_TARGET_FRAMES: usize = 512;
const DUMMY_CLOCK_FRAMES_10MS: usize = 480;
const WATCHDOG_POLL_INTERVAL_MS: u64 = 100;
const HOT_REBIND_RETRY_MS: u64 = 500;
const REBIND_GRACE_MS: u64 = 750;
const DEVICE_ENUM_TIMEOUT_MS: u64 = 1500;
const PIPEWIRE_NODE_GROUP: &str = "klipdeck.audio.group";

/// Lightweight PI clock-drift controller keeping hardware USB mics and virtual/monitor endpoints
/// phase-locked to the 48 kHz internal graph without hard sample drops or zero-padding clicks.
#[derive(Debug, Clone)]
pub struct PipeWireDriftController {
    target_frames: f64,
    kp: f64,
    ki: f64,
    integral: f64,
    rel_ratio: f64,
    max_dev: f64,
}

impl PipeWireDriftController {
    pub fn new(target_frames: usize, max_dev: f64) -> Self {
        Self {
            target_frames: target_frames as f64,
            kp: 1.5e-5,
            ki: 3.0e-6,
            integral: 0.0,
            rel_ratio: 1.0,
            max_dev: max_dev.clamp(0.0005, 0.01),
        }
    }

    pub fn update(&mut self, fill_frames: usize, dt_sec: f64) -> f64 {
        let err = self.target_frames - (fill_frames as f64);
        self.integral = (self.integral + err * dt_sec).clamp(-2000.0, 2000.0);
        let adj = (self.kp * err + self.ki * self.integral).clamp(-self.max_dev, self.max_dev);
        self.rel_ratio = (1.0 + adj).clamp(1.0 - self.max_dev, 1.0 + self.max_dev);
        self.rel_ratio
    }

    pub fn current_rel_ratio(&self) -> f64 {
        self.rel_ratio
    }
}

/// Pops bounded stereo frames from `mic_cons` so neither 48 kHz nor resampled paths accumulate >40 ms lag.
#[inline]
fn pop_mic_frames_bounded(mic_cons: &mut HeapCons<f32>, dst: &mut [f32]) {
    let n_samples = dst.len() & !1;
    let max_backlog = n_samples + (MAX_MIC_RING_BACKLOG_FRAMES * 2);
    let occ = mic_cons.occupied_len();
    if occ > max_backlog {
        let target_keep = n_samples + (TRIM_MIC_RING_TARGET_FRAMES * 2);
        let skip_count = occ.saturating_sub(target_keep) & !1;
        mic_cons.skip(skip_count);
    }

    let even_avail = mic_cons.occupied_len() & !1;
    let pop_count = even_avail.min(n_samples);
    let popped = if pop_count > 0 {
        mic_cons.pop_slice(&mut dst[..pop_count])
    } else {
        0
    };
    if popped < dst.len() {
        if let Some(tail) = dst.get_mut(popped..) {
            tail.fill(0.0);
        }
    }
}

const VMIC_NODE_NAME_FALLBACK: &str = "KlipDeck Virtual Mic";
const VIRTUAL_MIC_NODE_NAME: &str = "klipdeck_virtual_mic";
const VMIC_FEED_NODE_NAME: &str = "klipdeck-virtual-mic-feed";
const MIC_CAPTURE_NODE_NAME: &str = "klipdeck-mic-capture";
const MONITOR_OUT_NODE_NAME: &str = "klipdeck-monitor";
const APP_CAPTURE_NODE_NAME: &str = "klipdeck-app-capture";
const LINK_RETRY_INTERVAL_MS: u64 = 250;

fn is_unsafe_mic_target(raw_id: &str, vmic_desc: &str) -> bool {
    let trimmed = raw_id.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    let desc_lower = vmic_desc.trim().to_ascii_lowercase();
    trimmed == VIRTUAL_MIC_NODE_NAME
        || trimmed == VMIC_FEED_NODE_NAME
        || trimmed == MIC_CAPTURE_NODE_NAME
        || trimmed == MONITOR_OUT_NODE_NAME
        || trimmed == APP_CAPTURE_NODE_NAME
        || lower.ends_with(".monitor")
        || lower.contains("klipdeck_virtual_mic")
        || lower.contains("klipdeck virtual mic")
        || (!desc_lower.is_empty() && lower == desc_lower)
}

fn parse_metadata_default_node_name(raw_value: &str) -> Option<String> {
    let trimmed = raw_value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(key_pos) = trimmed.find("\"name\"") {
        let after_key = trimmed.get(key_pos + 6..)?;
        let colon_pos = after_key.find(':')?;
        let after_colon = after_key.get(colon_pos + 1..)?.trim_start();
        if let Some(rest) = after_colon.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = rest.chars();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    if let Some(esc) = chars.next() {
                        out.push(esc);
                    }
                } else if ch == '"' {
                    break;
                } else {
                    out.push(ch);
                }
            }
            let name = out.trim();
            return if name.is_empty() {
                None
            } else {
                Some(name.to_string())
            };
        }
        return None;
    }
    if trimmed.starts_with('{') {
        return None;
    }
    Some(trimmed.trim_matches('"').to_string()).filter(|s| !s.is_empty())
}

fn device_source_fallback_rank(id: &str, name: &str) -> i32 {
    let id_lower = id.to_ascii_lowercase();
    let name_lower = name.to_ascii_lowercase();
    let mut score = 0i32;

    if id_lower.contains(".usb-") || id_lower.starts_with("bluez_input.") {
        score += 200;
    } else if id_lower.starts_with("alsa_input.pci-") {
        score -= 200;
    }

    if name_lower.contains("usb")
        || name_lower.contains("headset")
        || name_lower.contains("earpods")
        || name_lower.contains("airpods")
    {
        score += 100;
    } else if name_lower.contains("built-in") || name_lower.contains("internal") {
        score -= 50;
    }

    score
}

fn select_real_physical_mic_target(
    config: &AudioBackendConfig,
    inputs: &[AudioDeviceInfo],
) -> Option<(String, Option<AudioDeviceInfo>)> {
    let vmic_desc = if config.virtual_mic_name.trim().is_empty() {
        VMIC_NODE_NAME_FALLBACK
    } else {
        config.virtual_mic_name.as_str()
    };

    if let Some(ref requested) = config.input_device_id {
        let req_trimmed = requested.trim();
        if !req_trimmed.is_empty() {
            if is_unsafe_mic_target(req_trimmed, vmic_desc) {
                eprintln!(
                    "[klipdeck-audio] ignoring unsafe mic target '{req_trimmed}' (virtual/monitor self-capture risk); selecting real hardware source"
                );
            } else {
                let matched = inputs.iter().find(|d| d.id == req_trimmed).cloned();
                return Some((req_trimmed.to_string(), matched));
            }
        }
    }

    // 1. Always respect the active PipeWire default source when it is a safe hardware mic.
    if let Some(default_dev) = inputs.iter().find(|d| d.is_default) {
        if !default_dev.is_virtual
            && !is_unsafe_mic_target(&default_dev.id, vmic_desc)
            && !is_unsafe_mic_target(&default_dev.name, vmic_desc)
        {
            return Some((default_dev.id.clone(), Some(default_dev.clone())));
        }
        eprintln!(
            "[klipdeck-audio] active default source '{}' (id='{}') is virtual/monitor; falling back to best hardware source",
            default_dev.name, default_dev.id
        );
    }

    // 2. Fallback when default is klipdeck_virtual_mic or missing: prefer USB/headset sources
    //    over internal PCI analog-stereo mics while preserving priority.session order on ties.
    let candidate = inputs
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            !d.is_virtual
                && !is_unsafe_mic_target(&d.id, vmic_desc)
                && !is_unsafe_mic_target(&d.name, vmic_desc)
        })
        .max_by_key(|(idx, d)| {
            (
                device_source_fallback_rank(&d.id, &d.name),
                std::cmp::Reverse(*idx),
            )
        })
        .map(|(_, d)| d)?;
    Some((candidate.id.clone(), Some(candidate.clone())))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VmicPortSlot {
    FeedFl,
    FeedFr,
    VmicFl,
    VmicFr,
}

#[derive(Default)]
struct VmicLinkState {
    feed_node_id: Option<u32>,
    vmic_node_id: Option<u32>,
    feed_port_fl: Option<u32>,
    feed_port_fr: Option<u32>,
    vmic_port_fl: Option<u32>,
    vmic_port_fr: Option<u32>,
    link_fl: Option<pw::link::Link>,
    link_fr: Option<pw::link::Link>,
    stale_links: Vec<pw::link::Link>,
    next_retry: Option<Instant>,
}

fn classify_vmic_port(
    feed_node_id: Option<u32>,
    vmic_node_id: Option<u32>,
    node_id: u32,
    port_direction: Option<&str>,
    port_name: Option<&str>,
    audio_channel: Option<&str>,
) -> Option<VmicPortSlot> {
    if Some(node_id) == feed_node_id && port_direction == Some("out") {
        if port_name == Some("output_FL") || audio_channel == Some("FL") {
            return Some(VmicPortSlot::FeedFl);
        }
        if port_name == Some("output_FR") || audio_channel == Some("FR") {
            return Some(VmicPortSlot::FeedFr);
        }
    } else if Some(node_id) == vmic_node_id && port_direction == Some("in") {
        if port_name == Some("input_FL") || audio_channel == Some("FL") {
            return Some(VmicPortSlot::VmicFl);
        }
        if port_name == Some("input_FR") || audio_channel == Some("FR") {
            return Some(VmicPortSlot::VmicFr);
        }
    }
    None
}

impl VmicLinkState {
    fn queue_destroy_link(slot: &mut Option<pw::link::Link>, stale: &mut Vec<pw::link::Link>) {
        if let Some(link) = slot.take() {
            stale.push(link);
        }
    }

    fn handle_global_remove(&mut self, id: u32) {
        if self.feed_node_id == Some(id) {
            self.feed_node_id = None;
            self.feed_port_fl = None;
            self.feed_port_fr = None;
            Self::queue_destroy_link(&mut self.link_fl, &mut self.stale_links);
            Self::queue_destroy_link(&mut self.link_fr, &mut self.stale_links);
            self.next_retry = None;
        } else if self.vmic_node_id == Some(id) {
            self.vmic_node_id = None;
            self.vmic_port_fl = None;
            self.vmic_port_fr = None;
            Self::queue_destroy_link(&mut self.link_fl, &mut self.stale_links);
            Self::queue_destroy_link(&mut self.link_fr, &mut self.stale_links);
            self.next_retry = None;
        } else if self.feed_port_fl == Some(id) {
            self.feed_port_fl = None;
            Self::queue_destroy_link(&mut self.link_fl, &mut self.stale_links);
            self.next_retry = None;
        } else if self.feed_port_fr == Some(id) {
            self.feed_port_fr = None;
            Self::queue_destroy_link(&mut self.link_fr, &mut self.stale_links);
            self.next_retry = None;
        } else if self.vmic_port_fl == Some(id) {
            self.vmic_port_fl = None;
            Self::queue_destroy_link(&mut self.link_fl, &mut self.stale_links);
            self.next_retry = None;
        } else if self.vmic_port_fr == Some(id) {
            self.vmic_port_fr = None;
            Self::queue_destroy_link(&mut self.link_fr, &mut self.stale_links);
            self.next_retry = None;
        }
    }

    fn drain_stale_links(&mut self, core: &Core) {
        for link in self.stale_links.drain(..) {
            let id = link.upcast_ref().id();
            eprintln!("[klipdeck-audio] destroying stale virtual mic link id={id}");
            let _ = core.destroy_object(link);
        }
    }

    fn try_create_links(&mut self, core: &Core) {
        self.drain_stale_links(core);

        let (Some(feed_node_id), Some(vmic_node_id)) = (self.feed_node_id, self.vmic_node_id) else {
            return;
        };
        if self.link_fl.is_some() && self.link_fr.is_some() {
            return;
        }
        let now = Instant::now();
        if let Some(retry_at) = self.next_retry {
            if now < retry_at {
                return;
            }
        }

        let mut failed = false;

        if self.link_fl.is_none() {
            if let (Some(out_port), Some(in_port)) = (self.feed_port_fl, self.vmic_port_fl) {
                let props = properties! {
                    *pw::keys::LINK_OUTPUT_NODE => feed_node_id.to_string(),
                    *pw::keys::LINK_OUTPUT_PORT => out_port.to_string(),
                    *pw::keys::LINK_INPUT_NODE => vmic_node_id.to_string(),
                    *pw::keys::LINK_INPUT_PORT => in_port.to_string(),
                    *pw::keys::OBJECT_LINGER => "false",
                };
                match core.create_object::<pw::link::Link>("link-factory", &props) {
                    Ok(link) => {
                        let link_id = link.upcast_ref().id();
                        eprintln!(
                            "[klipdeck-audio] linked {VMIC_FEED_NODE_NAME}:output_FL ({feed_node_id}:{out_port}) -> {VIRTUAL_MIC_NODE_NAME}:input_FL ({vmic_node_id}:{in_port}) link_id={link_id}"
                        );
                        self.link_fl = Some(link);
                    }
                    Err(e) => {
                        eprintln!(
                            "[klipdeck-audio] failed creating virtual mic FL link ({feed_node_id}:{out_port} -> {vmic_node_id}:{in_port}): {e}"
                        );
                        failed = true;
                    }
                }
            }
        }

        if self.link_fr.is_none() {
            if let (Some(out_port), Some(in_port)) = (self.feed_port_fr, self.vmic_port_fr) {
                let props = properties! {
                    *pw::keys::LINK_OUTPUT_NODE => feed_node_id.to_string(),
                    *pw::keys::LINK_OUTPUT_PORT => out_port.to_string(),
                    *pw::keys::LINK_INPUT_NODE => vmic_node_id.to_string(),
                    *pw::keys::LINK_INPUT_PORT => in_port.to_string(),
                    *pw::keys::OBJECT_LINGER => "false",
                };
                match core.create_object::<pw::link::Link>("link-factory", &props) {
                    Ok(link) => {
                        let link_id = link.upcast_ref().id();
                        eprintln!(
                            "[klipdeck-audio] linked {VMIC_FEED_NODE_NAME}:output_FR ({feed_node_id}:{out_port}) -> {VIRTUAL_MIC_NODE_NAME}:input_FR ({vmic_node_id}:{in_port}) link_id={link_id}"
                        );
                        self.link_fr = Some(link);
                    }
                    Err(e) => {
                        eprintln!(
                            "[klipdeck-audio] failed creating virtual mic FR link ({feed_node_id}:{out_port} -> {vmic_node_id}:{in_port}): {e}"
                        );
                        failed = true;
                    }
                }
            }
        }

        self.next_retry = if failed {
            Some(now + Duration::from_millis(LINK_RETRY_INTERVAL_MS))
        } else {
            None
        };
    }

    fn destroy_all(&mut self, core: &Core) {
        self.drain_stale_links(core);
        if let Some(link) = self.link_fl.take() {
            let link_id = link.upcast_ref().id();
            eprintln!("[klipdeck-audio] destroying virtual mic FL link id={link_id}");
            let _ = core.destroy_object(link);
        }
        if let Some(link) = self.link_fr.take() {
            let link_id = link.upcast_ref().id();
            eprintln!("[klipdeck-audio] destroying virtual mic FR link id={link_id}");
            let _ = core.destroy_object(link);
        }
    }
}

/// I/O boundary asynchronous resampler converting arbitrary hardware/app sample rates and channel
/// counts (`8/16 kHz` Bluetooth HFP mono, `44.1/96 kHz` interfaces, etc.) into locked 48 kHz
/// stereo `f32` with zero heap allocations inside audio callbacks.
pub struct BoundaryResampler {
    src_rate: u32,
    dst_rate: u32,
    src_channels: usize,
    resampler: Option<Async<f32>>,
    staging_in: Vec<f32>,
    staging_frames: usize,
    out_scratch: Vec<f32>,
}

impl BoundaryResampler {
    pub fn new(
        src_rate: u32,
        dst_rate: u32,
        src_channels: usize,
        max_relative_ratio: f64,
    ) -> Result<Self, BackendError> {
        let src_rate = src_rate.max(1);
        let dst_rate = dst_rate.max(1);
        let src_channels = src_channels.max(1);
        let rel_limit = max_relative_ratio.max(1.0);

        let (resampler, out_frames_max) = if src_rate == dst_rate && rel_limit <= 1.0001 {
            (None, MAX_CALLBACK_FRAMES)
        } else {
            let chunk_size = if src_rate <= 16_000 { 64 } else { 128 };
            let ratio = f64::from(dst_rate) / f64::from(src_rate);
            let params = SincInterpolationParameters {
                sinc_len: 64,
                f_cutoff: None,
                interpolation: SincInterpolationType::Linear,
                oversampling_factor: 16,
                window: WindowFunction::BlackmanHarris2,
            };
            let r = Async::<f32>::new_sinc(
                ratio,
                rel_limit,
                &params,
                chunk_size,
                usize::from(INTERNAL_CHANNELS),
                FixedAsync::Input,
            )
            .map_err(|e| BackendError::StreamError(format!("rubato resampler init: {e}")))?;
            let max_out = r.output_frames_max().max(MAX_CALLBACK_FRAMES);
            (Some(r), max_out)
        };

        Ok(Self {
            src_rate,
            dst_rate,
            src_channels,
            resampler,
            staging_in: vec![0.0_f32; BOUNDARY_STAGING_FRAMES * 2],
            staging_frames: 0,
            out_scratch: vec![0.0_f32; out_frames_max * 2],
        })
    }

    pub fn src_rate(&self) -> u32 {
        self.src_rate
    }

    pub fn dst_rate(&self) -> u32 {
        self.dst_rate
    }

    pub fn src_channels(&self) -> usize {
        self.src_channels
    }

    pub fn set_resample_ratio_relative(&mut self, rel_ratio: f64) {
        if let Some(r) = self.resampler.as_mut() {
            let _ = r.set_resample_ratio_relative(rel_ratio, true);
        }
    }

    /// Processes interleaved input samples at `(src_rate, src_channels)` into `dst_rate` stereo
    /// `f32` chunks, invoking `on_stereo` with zero heap allocations and zero locks.
    pub fn process_interleaved<F>(&mut self, input: &[f32], mut on_stereo: F)
    where
        F: FnMut(&[f32]),
    {
        let ch = self.src_channels;
        if ch == 0 {
            return;
        }
        let max_stage_frames = self.staging_in.len() / 2;

        for frame in input.chunks_exact(ch) {
            let l = frame.first().copied().unwrap_or(0.0);
            let r = if ch == 1 {
                l
            } else {
                frame.get(1).copied().unwrap_or(l)
            };

            let write_idx = self.staging_frames * 2;
            if let Some([dst_l, dst_r]) = self.staging_in.get_mut(write_idx..write_idx + 2) {
                *dst_l = l;
                *dst_r = r;
                self.staging_frames += 1;
            }

            if self.resampler.is_some() {
                self.drain_resampler_chunks(&mut on_stereo);
            } else if self.staging_frames >= max_stage_frames {
                let sample_len = self.staging_frames * 2;
                if let Some(slice) = self.staging_in.get(..sample_len) {
                    on_stereo(slice);
                }
                self.staging_frames = 0;
            }
        }

        if self.resampler.is_some() {
            self.drain_resampler_chunks(&mut on_stereo);
        } else if self.staging_frames > 0 {
            let sample_len = self.staging_frames * 2;
            if let Some(slice) = self.staging_in.get(..sample_len) {
                on_stereo(slice);
            }
            self.staging_frames = 0;
        }
    }

    fn drain_resampler_chunks<F>(&mut self, on_stereo: &mut F)
    where
        F: FnMut(&[f32]),
    {
        let Some(resampler) = self.resampler.as_mut() else {
            return;
        };
        let out_cap_frames = self.out_scratch.len() / 2;
        loop {
            let in_req = resampler.input_frames_next();
            if in_req == 0 || self.staging_frames < in_req {
                break;
            }
            let out_need = resampler.output_frames_next();
            if out_need > out_cap_frames {
                break;
            }
            let Some(in_slice) = self.staging_in.get(..in_req * 2) else {
                break;
            };
            let Ok(in_adapter) = InterleavedSlice::new(in_slice, 2, in_req) else {
                break;
            };
            let Ok(mut out_adapter) =
                InterleavedSlice::new_mut(&mut self.out_scratch, 2, out_cap_frames)
            else {
                break;
            };

            if let Ok((consumed, produced)) =
                resampler.process_into_buffer(&in_adapter, &mut out_adapter, None)
            {
                if produced > 0 {
                    if let Some(out_slice) = self.out_scratch.get(..produced * 2) {
                        on_stereo(out_slice);
                    }
                }
                let rem_frames = self.staging_frames.saturating_sub(consumed);
                if rem_frames > 0 && consumed > 0 {
                    let src_start = consumed * 2;
                    let src_end = self.staging_frames * 2;
                    if src_end <= self.staging_in.len() {
                        self.staging_in.copy_within(src_start..src_end, 0);
                    }
                }
                self.staging_frames = rem_frames;
            } else {
                break;
            }
        }
    }
}

/// Output-side boundary resampler for Local Monitor Out (`48_000 Hz` stereo -> hardware output
/// rate/channels) with adaptive clock-drift compensation and zero audio-thread allocations.
struct MonitorOutputResampler {
    dst_rate: u32,
    dst_channels: usize,
    resampler: Async<f32>,
    out_scratch: Vec<f32>,
    out_staging: Vec<f32>,
    out_staging_frames: usize,
}

impl MonitorOutputResampler {
    fn new(dst_rate: u32, dst_channels: usize) -> Result<Self, BackendError> {
        let dst_rate = dst_rate.max(1);
        let dst_channels = dst_channels.max(1);
        let ratio = f64::from(dst_rate) / f64::from(INTERNAL_SAMPLE_RATE_HZ);
        let chunk_size = 128;

        let resampler = if dst_rate == INTERNAL_SAMPLE_RATE_HZ {
            Async::<f32>::new_poly(
                ratio,
                1.02,
                PolynomialDegree::Cubic,
                chunk_size,
                2,
                FixedAsync::Input,
            )
            .map_err(|e| BackendError::StreamError(format!("monitor poly resampler: {e}")))?
        } else {
            let params = SincInterpolationParameters {
                sinc_len: 64,
                f_cutoff: None,
                interpolation: SincInterpolationType::Linear,
                oversampling_factor: 16,
                window: WindowFunction::BlackmanHarris2,
            };
            Async::<f32>::new_sinc(
                ratio,
                1.05,
                &params,
                chunk_size,
                2,
                FixedAsync::Input,
            )
            .map_err(|e| BackendError::StreamError(format!("monitor sinc resampler: {e}")))?
        };

        let out_cap = resampler.output_frames_max().max(MAX_CALLBACK_FRAMES);

        Ok(Self {
            dst_rate,
            dst_channels,
            resampler,
            out_scratch: vec![0.0_f32; out_cap * 2],
            out_staging: vec![0.0_f32; BOUNDARY_STAGING_FRAMES * 2],
            out_staging_frames: 0,
        })
    }

    fn dst_rate(&self) -> u32 {
        self.dst_rate
    }

    fn dst_channels(&self) -> usize {
        self.dst_channels
    }

    fn input_frames_next(&self) -> usize {
        self.resampler.input_frames_next()
    }

    fn staged_frames(&self) -> usize {
        self.out_staging_frames
    }

    fn push_48k_chunk(&mut self, stereo_48k: &[f32]) -> bool {
        let in_req = self.resampler.input_frames_next();
        let out_need = self.resampler.output_frames_next();
        let stage_cap_frames = self.out_staging.len() / 2;
        let out_cap_frames = self.out_scratch.len() / 2;
        if in_req == 0
            || stereo_48k.len() < in_req * 2
            || out_need > out_cap_frames
            || self.out_staging_frames + out_need > stage_cap_frames
        {
            return false;
        }
        let Ok(in_adapter) = InterleavedSlice::new(&stereo_48k[..in_req * 2], 2, in_req) else {
            return false;
        };
        let Ok(mut out_adapter) =
            InterleavedSlice::new_mut(&mut self.out_scratch, 2, out_cap_frames)
        else {
            return false;
        };
        let Ok((_, produced)) =
            self.resampler
                .process_into_buffer(&in_adapter, &mut out_adapter, None)
        else {
            return false;
        };
        if produced > 0 {
            let dst_start = self.out_staging_frames * 2;
            let dst_end = dst_start + produced * 2;
            if let (Some(src), Some(dst)) = (
                self.out_scratch.get(..produced * 2),
                self.out_staging.get_mut(dst_start..dst_end),
            ) {
                dst.copy_from_slice(src);
                self.out_staging_frames += produced;
            } else {
                return false;
            }
        }
        true
    }

    fn drain_to_bytes(&mut self, dst_bytes: &mut [u8], max_frames: usize, gain: f32) -> usize {
        let frames_to_write = max_frames.min(dst_bytes.len() / (self.dst_channels * 4));
        let available = self.out_staging_frames.min(frames_to_write);
        let frame_bytes = self.dst_channels * 4;

        for (frame_idx, frame_bytes_out) in dst_bytes
            .chunks_exact_mut(frame_bytes)
            .take(frames_to_write)
            .enumerate()
        {
            let (l, r) = if frame_idx < available {
                let s_idx = frame_idx * 2;
                (
                    self.out_staging.get(s_idx).copied().unwrap_or(0.0) * gain,
                    self.out_staging.get(s_idx + 1).copied().unwrap_or(0.0) * gain,
                )
            } else {
                (0.0, 0.0)
            };

            match self.dst_channels {
                1 => {
                    let mono = 0.5 * (l + r);
                    if let Some(slot) = frame_bytes_out.get_mut(..4) {
                        slot.copy_from_slice(&mono.to_le_bytes());
                    }
                }
                _ => {
                    for (ch_idx, ch_bytes) in frame_bytes_out.chunks_exact_mut(4).enumerate() {
                        let sample = match ch_idx {
                            0 => l,
                            1 => r,
                            _ => 0.0,
                        };
                        ch_bytes.copy_from_slice(&sample.to_le_bytes());
                    }
                }
            }
        }

        if available > 0 {
            let rem_frames = self.out_staging_frames.saturating_sub(available);
            if rem_frames > 0 {
                let src_start = available * 2;
                let src_end = self.out_staging_frames * 2;
                if src_end <= self.out_staging.len() {
                    self.out_staging.copy_within(src_start..src_end, 0);
                }
            }
            self.out_staging_frames = rem_frames;
        }

        frames_to_write
    }
}

/// Dummy silent fallback clock driving `AudioMixer::process_block` at 10 ms (480 frames @ 48 kHz)
/// whenever hardware/PipeWire callbacks stall >500 ms so UI meters, fades, and previews stay alive.
pub struct DummySilentClock {
    silent_in: Vec<f32>,
    dummy_vmic: Vec<f32>,
    dummy_mon: Vec<f32>,
}

impl DummySilentClock {
    pub fn new() -> Self {
        let samples = DUMMY_CLOCK_FRAMES_10MS * usize::from(INTERNAL_CHANNELS);
        Self {
            silent_in: vec![0.0_f32; samples],
            dummy_vmic: vec![0.0_f32; samples],
            dummy_mon: vec![0.0_f32; samples],
        }
    }

    /// Advances the 48 kHz `AudioMixer` by 10 ms (480 stereo frames) using pure digital silence
    /// on the mic input while keeping voice playback, de-click fades, and telemetry alive.
    pub fn step_10ms(&mut self, mixer: &mut AudioMixer) {
        mixer.process_block(&self.silent_in, &mut self.dummy_vmic, &mut self.dummy_mon);
    }

    /// Advances the 48 kHz `AudioMixer` by 10 ms while hardware Monitor Out is torn down,
    /// reading live physical mic audio and pushing mixed audio into the still-running Virtual Mic.
    pub fn step_10ms_live(
        &mut self,
        mixer: &mut AudioMixer,
        mic_cons: &mut HeapCons<f32>,
        vmic_prod: &mut HeapProd<f32>,
    ) {
        pop_mic_frames_bounded(mic_cons, &mut self.silent_in);
        mixer.process_block(&self.silent_in, &mut self.dummy_vmic, &mut self.dummy_mon);
        let even_vacant = vmic_prod.vacant_len() & !1;
        let push_len = even_vacant.min(self.dummy_vmic.len());
        if push_len > 0 {
            let _ = vmic_prod.push_slice(&self.dummy_vmic[..push_len]);
        }
    }
}

impl Default for DummySilentClock {
    fn default() -> Self {
        Self::new()
    }
}

/// Evaluates watchdog stall & rebind grace transitions deterministically.
pub fn evaluate_watchdog_transition(
    watchdog: &CallbackWatchdog,
    now_ns: u64,
    rebind_grace_deadline_ns: Option<u64>,
) -> WatchdogStatus {
    if watchdog.status() == WatchdogStatus::Rebinding {
        if let Some(deadline) = rebind_grace_deadline_ns {
            if now_ns < deadline {
                return WatchdogStatus::Rebinding;
            }
        }
    }
    watchdog.evaluate_at(now_ns)
}

/// Probes whether a live PipeWire daemon socket is reachable in the current environment.
pub fn is_pipewire_available() -> bool {
    pw::init();
    let Ok(mainloop) = MainLoopBox::new(None) else {
        return false;
    };
    let Ok(context) = ContextBox::new(mainloop.loop_(), None) else {
        return false;
    };
    let ok = context.connect(None).is_ok();
    ok
}

enum PwControlMsg {
    Shutdown,
}

struct IdleAudioResources {
    mixer: Option<Box<AudioMixer>>,
    clipper_tap: Option<ClipperTap>,
}

struct WorkerHandle {
    tx: pw_channel::Sender<PwControlMsg>,
    stop_flag: Arc<AtomicBool>,
    join_handle: JoinHandle<IdleAudioResources>,
}

/// Native Linux PipeWire backend implementing `AudioBackend`.
pub struct PipeWireBackend {
    watchdog: Arc<CallbackWatchdog>,
    silent_zero_detector: Arc<SilentZeroDetector>,
    monitor_trim_bits: Arc<AtomicU32>,
    telemetry: Option<Arc<MixerTelemetry>>,
    mixer_control: Mutex<Option<MixerControl>>,
    // Control-plane only (locked on start/stop/drop, never inside audio callbacks).
    idle_resources: Mutex<IdleAudioResources>,
    worker: Option<WorkerHandle>,
}

impl PipeWireBackend {
    /// Creates a new `PipeWireBackend` with an internal `AudioMixer` pair.
    pub fn new() -> Self {
        let (mixer, control) = AudioMixer::new_pair();
        Self::with_mixer(mixer, Some(control), None)
    }

    /// Creates a `PipeWireBackend` bound to an external `AudioMixer` and optional `ClipperTap`.
    pub fn with_mixer(
        mixer: AudioMixer,
        control: Option<MixerControl>,
        clipper_tap: Option<ClipperTap>,
    ) -> Self {
        let telemetry = control.as_ref().map(|c| Arc::clone(&c.telemetry));
        Self {
            watchdog: Arc::new(CallbackWatchdog::new(DEFAULT_WATCHDOG_STALL_MS)),
            silent_zero_detector: Arc::new(SilentZeroDetector::new(SILENT_ZERO_FRAMES_THRESHOLD)),
            monitor_trim_bits: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            telemetry,
            mixer_control: Mutex::new(control),
            idle_resources: Mutex::new(IdleAudioResources {
                mixer: Some(Box::new(mixer)),
                clipper_tap,
            }),
            worker: None,
        }
    }

    /// Extracts the `MixerControl` if this backend was constructed via `PipeWireBackend::new()`.
    pub fn take_mixer_control(&mut self) -> Option<MixerControl> {
        self.mixer_control.lock().ok().and_then(|mut g| g.take())
    }

    /// Returns a handle to the lock-free `MixerTelemetry` atomics if available.
    pub fn mixer_telemetry(&self) -> Option<Arc<MixerTelemetry>> {
        self.telemetry.clone()
    }

    /// Updates an optional lock-free linear trim gain on Local Monitor Output (independent of
    /// `AudioMixer`'s monitor bus gain).
    pub fn set_monitor_trim_linear(&self, gain: f32) {
        let clamped = if gain.is_finite() {
            gain.clamp(0.0, 2.0)
        } else {
            1.0
        };
        self.monitor_trim_bits
            .store(clamped.to_bits(), Ordering::Release);
    }

    /// Returns a shared reference to the underlying `CallbackWatchdog`.
    pub fn watchdog(&self) -> &Arc<CallbackWatchdog> {
        &self.watchdog
    }

    /// Returns a shared reference to the underlying `SilentZeroDetector`.
    pub fn silent_zero_detector(&self) -> &Arc<SilentZeroDetector> {
        &self.silent_zero_detector
    }
}

impl Default for PipeWireBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioBackend for PipeWireBackend {
    fn start(&mut self, config: AudioBackendConfig) -> Result<(), BackendError> {
        if self.worker.is_some() {
            return Ok(());
        }

        let resources = {
            let mut guard = self
                .idle_resources
                .lock()
                .map_err(|_| BackendError::StreamError("backend state lock poisoned".to_string()))?;
            let mixer = guard
                .mixer
                .take()
                .ok_or_else(|| BackendError::StreamError("audio mixer unavailable".to_string()))?;
            let clipper_tap = guard.clipper_tap.take();
            IdleAudioResources {
                mixer: Some(mixer),
                clipper_tap,
            }
        };

        self.silent_zero_detector.reset();
        self.watchdog.record_heartbeat();

        let (pw_tx, pw_rx) = pw_channel::channel::<PwControlMsg>();
        let (startup_tx, startup_rx) = mpsc::sync_channel::<Result<(), BackendError>>(1);
        let stop_flag = Arc::new(AtomicBool::new(false));

        let watchdog = Arc::clone(&self.watchdog);
        let silent_zero = Arc::clone(&self.silent_zero_detector);
        let monitor_trim = Arc::clone(&self.monitor_trim_bits);
        let stop_flag_thread = Arc::clone(&stop_flag);

        let join_handle = thread::Builder::new()
            .name("klipdeck-pipewire".to_string())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                run_pipewire_thread(
                    config,
                    resources,
                    watchdog,
                    silent_zero,
                    monitor_trim,
                    stop_flag_thread,
                    pw_rx,
                    startup_tx,
                )
            })
            .map_err(|e| BackendError::StreamError(format!("failed to spawn PipeWire thread: {e}")))?;

        match startup_rx.recv() {
            Ok(Ok(())) => {
                self.worker = Some(WorkerHandle {
                    tx: pw_tx,
                    stop_flag,
                    join_handle,
                });
                Ok(())
            }
            Ok(Err(err)) => {
                stop_flag.store(true, Ordering::Release);
                if let Ok(returned) = join_handle.join() {
                    if let Ok(mut guard) = self.idle_resources.lock() {
                        *guard = returned;
                    }
                }
                Err(err)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Release);
                if let Ok(returned) = join_handle.join() {
                    if let Ok(mut guard) = self.idle_resources.lock() {
                        *guard = returned;
                    }
                }
                Err(BackendError::StreamError(
                    "PipeWire worker exited during startup".to_string(),
                ))
            }
        }
    }

    fn stop(&mut self) -> Result<(), BackendError> {
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        worker.stop_flag.store(true, Ordering::Release);
        let _ = worker.tx.send(PwControlMsg::Shutdown);
        match worker.join_handle.join() {
            Ok(returned) => {
                if let Ok(mut guard) = self.idle_resources.lock() {
                    *guard = returned;
                }
                Ok(())
            }
            Err(_) => Err(BackendError::StreamError(
                "PipeWire worker thread panicked during shutdown".to_string(),
            )),
        }
    }

    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>, BackendError> {
        enumerate_pipewire_devices(DeviceDirectionFilter::Input)
    }

    fn list_output_devices(&self) -> Result<Vec<AudioDeviceInfo>, BackendError> {
        enumerate_pipewire_devices(DeviceDirectionFilter::Output)
    }

    fn watchdog_status(&self) -> WatchdogStatus {
        self.watchdog.status()
    }

    fn silent_zero_mic_detected(&self) -> bool {
        self.silent_zero_detector.is_detected()
    }
}

impl Drop for PipeWireBackend {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceDirectionFilter {
    Input,
    Output,
}

fn enumerate_pipewire_devices(
    filter: DeviceDirectionFilter,
) -> Result<Vec<AudioDeviceInfo>, BackendError> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)
        .map_err(|e| BackendError::DeviceUnavailable(format!("PipeWire MainLoop init: {e}")))?;
    let context = pw::context::ContextRc::new(&mainloop, None)
        .map_err(|e| BackendError::DeviceUnavailable(format!("PipeWire Context init: {e}")))?;
    let core = context
        .connect_rc(None)
        .map_err(|e| BackendError::DeviceUnavailable(format!("PipeWire daemon unavailable: {e}")))?;
    let registry = core
        .get_registry_rc()
        .map_err(|e| BackendError::DeviceUnavailable(format!("PipeWire registry failed: {e}")))?;

    let devices: Rc<RefCell<Vec<(i32, AudioDeviceInfo)>>> = Rc::new(RefCell::new(Vec::new()));
    let default_active: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let default_configured: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let meta_proxies: Rc<RefCell<Vec<(pw::metadata::Metadata, pw::metadata::MetadataListener)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let done = Rc::new(Cell::new(false));
    let pending_seq: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(core.sync(0).ok().map(|s| s.raw())));

    if pending_seq.get().is_none() {
        return Err(BackendError::DeviceUnavailable(
            "PipeWire sync failed".to_string(),
        ));
    }

    let _core_listener = core
        .add_listener_local()
        .done({
            let done = Rc::clone(&done);
            let pending_seq = Rc::clone(&pending_seq);
            let ml = mainloop.downgrade();
            move |id, seq| {
                if id == PW_ID_CORE && pending_seq.get() == Some(seq.raw()) {
                    done.set(true);
                    if let Some(ml) = ml.upgrade() {
                        ml.quit();
                    }
                }
            }
        })
        .error({
            let done = Rc::clone(&done);
            let ml = mainloop.downgrade();
            move |id, _seq, _res, _msg| {
                if id == PW_ID_CORE {
                    done.set(true);
                    if let Some(ml) = ml.upgrade() {
                        ml.quit();
                    }
                }
            }
        })
        .register();

    let (active_meta_key, configured_meta_key) = match filter {
        DeviceDirectionFilter::Input => ("default.audio.source", "default.configured.audio.source"),
        DeviceDirectionFilter::Output => ("default.audio.sink", "default.configured.audio.sink"),
    };

    let _reg_listener = registry
        .add_listener_local()
        .global({
            let devices = Rc::clone(&devices);
            let default_active = Rc::clone(&default_active);
            let default_configured = Rc::clone(&default_configured);
            let meta_proxies = Rc::clone(&meta_proxies);
            let pending_seq = Rc::clone(&pending_seq);
            let registry_weak = registry.downgrade();
            let core_weak = core.downgrade();
            move |global| {
                let Some(props) = global.props else {
                    return;
                };

                if global.type_ == ObjectType::Metadata
                    && props.get("metadata.name") == Some("default")
                {
                    if let (Some(reg), Some(c)) = (registry_weak.upgrade(), core_weak.upgrade()) {
                        if let Ok(meta) = reg.bind::<pw::metadata::Metadata, _>(global) {
                            let listener = meta
                                .add_listener_local()
                                .property({
                                    let default_active = Rc::clone(&default_active);
                                    let default_configured = Rc::clone(&default_configured);
                                    move |_subject, key, _type, value| {
                                        let Some(key) = key else {
                                            return 0;
                                        };
                                        let parsed =
                                            value.and_then(parse_metadata_default_node_name);
                                        if key == active_meta_key {
                                            *default_active.borrow_mut() = parsed;
                                        } else if key == configured_meta_key {
                                            *default_configured.borrow_mut() = parsed;
                                        }
                                        0
                                    }
                                })
                                .register();
                            meta_proxies.borrow_mut().push((meta, listener));
                            // Bump sync sequence so metadata property callbacks drain before exit.
                            if let Ok(seq) = c.sync(0) {
                                pending_seq.set(Some(seq.raw()));
                            }
                        }
                    }
                    return;
                }

                if global.type_ != ObjectType::Node {
                    return;
                }
                let Some(media_class) = props.get(*pw::keys::MEDIA_CLASS) else {
                    return;
                };
                let matches = match filter {
                    DeviceDirectionFilter::Input => {
                        media_class.starts_with("Audio/Source") || media_class == "Audio/Duplex"
                    }
                    DeviceDirectionFilter::Output => {
                        media_class.starts_with("Audio/Sink") || media_class == "Audio/Duplex"
                    }
                };
                if !matches {
                    return;
                }

                let node_name = props.get(*pw::keys::NODE_NAME);
                let id = node_name
                    .map(str::to_string)
                    .unwrap_or_else(|| global.id.to_string());
                let name = props
                    .get(*pw::keys::NODE_DESCRIPTION)
                    .or_else(|| props.get(*pw::keys::NODE_NICK))
                    .or(node_name)
                    .unwrap_or("PipeWire Audio Device")
                    .to_string();

                let sample_rate_hz = props
                    .get("audio.rate")
                    .and_then(|s| s.parse::<u32>().ok())
                    .or_else(|| {
                        props
                            .get("node.rate")
                            .and_then(|s| s.split('/').nth(1))
                            .and_then(|s| s.parse::<u32>().ok())
                    })
                    .unwrap_or(INTERNAL_SAMPLE_RATE_HZ);

                let channels = props
                    .get(*pw::keys::AUDIO_CHANNELS)
                    .and_then(|s| s.parse::<u16>().ok())
                    .unwrap_or(INTERNAL_CHANNELS);

                let priority = props
                    .get(*pw::keys::PRIORITY_SESSION)
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or(0);

                let is_virtual = media_class.contains("Virtual")
                    || props.get(*pw::keys::NODE_VIRTUAL) == Some("true");

                devices.borrow_mut().push((
                    priority,
                    AudioDeviceInfo {
                        id,
                        name,
                        is_default: false,
                        is_virtual,
                        sample_rate_hz,
                        channels,
                    },
                ));
            }
        })
        .register();

    let timeout_timer = mainloop.loop_().add_timer({
        let done = Rc::clone(&done);
        let ml = mainloop.downgrade();
        move |_| {
            done.set(true);
            if let Some(ml) = ml.upgrade() {
                ml.quit();
            }
        }
    });
    let _ = timeout_timer.update_timer(Some(Duration::from_millis(DEVICE_ENUM_TIMEOUT_MS)), None);

    if !done.get() {
        mainloop.run();
    }

    drop(_reg_listener);
    drop(meta_proxies);

    let meta_default_id = default_active
        .borrow()
        .clone()
        .or_else(|| default_configured.borrow().clone());
    if filter == DeviceDirectionFilter::Input {
        if let Some(ref def_id) = meta_default_id {
            eprintln!("[klipdeck-audio] PipeWire default.audio.source metadata='{def_id}'");
        }
    }

    let mut list = devices.borrow().clone();
    list.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| {
                device_source_fallback_rank(&b.1.id, &b.1.name)
                    .cmp(&device_source_fallback_rank(&a.1.id, &a.1.name))
            })
            .then_with(|| a.1.name.cmp(&b.1.name))
    });

    let mut matched_meta_default = false;
    if let Some(ref def_id) = meta_default_id {
        for (_, info) in list.iter_mut() {
            if info.id == *def_id {
                info.is_default = true;
                matched_meta_default = true;
                break;
            }
        }
    }

    let out = list
        .into_iter()
        .map(|(_, mut info)| {
            if !matched_meta_default && !info.is_virtual {
                info.is_default = true;
                matched_meta_default = true;
            }
            info
        })
        .collect();
    Ok(out)
}

// ============================================================================
// Dedicated PipeWire Thread, Stream Graph & Dummy-Clock Watchdog Supervisor
// ============================================================================

struct VirtualMicUserData {
    vmic_cons: HeapCons<f32>,
    vmic_resampler: BoundaryResampler,
    drift_ctrl: PipeWireDriftController,
    ftz_configured: bool,
    vmic_in_scratch: Vec<f32>,
    vmic_staging: Vec<f32>,
    vmic_staging_frames: usize,
}

struct MicCaptureUserData {
    resampler: BoundaryResampler,
    swap_cons: HeapCons<BoundaryResampler>,
    retire_prod: HeapProd<BoundaryResampler>,
    drift_ctrl: PipeWireDriftController,
    ftz_configured: bool,
    mic_prod: HeapProd<f32>,
    silent_zero_detector: Arc<SilentZeroDetector>,
    decode_scratch: Vec<f32>,
}

struct MonitorOutUserData {
    mixer: Option<Box<AudioMixer>>,
    mixer_return_prod: HeapProd<Box<AudioMixer>>,
    mic_cons: Option<HeapCons<f32>>,
    mic_cons_return_prod: HeapProd<HeapCons<f32>>,
    vmic_prod: Option<HeapProd<f32>>,
    vmic_prod_return_prod: HeapProd<HeapProd<f32>>,
    watchdog: Arc<CallbackWatchdog>,
    resampler: MonitorOutputResampler,
    swap_cons: HeapCons<MonitorOutputResampler>,
    retire_prod: HeapProd<MonitorOutputResampler>,
    trim_bits: Arc<AtomicU32>,
    ftz_configured: bool,
    mic_scratch: Vec<f32>,
    vmic_scratch: Vec<f32>,
    mon_scratch: Vec<f32>,
}

impl Drop for MonitorOutUserData {
    fn drop(&mut self) {
        if let Some(mixer) = self.mixer.take() {
            let _ = self.mixer_return_prod.try_push(mixer);
        }
        if let Some(mic_cons) = self.mic_cons.take() {
            let _ = self.mic_cons_return_prod.try_push(mic_cons);
        }
        if let Some(vmic_prod) = self.vmic_prod.take() {
            let _ = self.vmic_prod_return_prod.try_push(vmic_prod);
        }
    }
}

struct AppCaptureUserData {
    resampler: BoundaryResampler,
    swap_cons: HeapCons<BoundaryResampler>,
    retire_prod: HeapProd<BoundaryResampler>,
    ftz_configured: bool,
    clipper_tap: Option<ClipperTap>,
    clipper_return_prod: HeapProd<ClipperTap>,
    decode_scratch: Vec<f32>,
}

impl Drop for AppCaptureUserData {
    fn drop(&mut self) {
        if let Some(tap) = self.clipper_tap.take() {
            let _ = self.clipper_return_prod.try_push(tap);
        }
    }
}

struct VmicNodeGuard<'c> {
    core: &'c Core,
    node: Option<pw::node::Node>,
}

impl<'c> VmicNodeGuard<'c> {
    fn take(mut self) -> pw::node::Node {
        match self.node.take() {
            Some(node) => node,
            None => unreachable!("VmicNodeGuard consumed once"),
        }
    }
}

impl Drop for VmicNodeGuard<'_> {
    fn drop(&mut self) {
        if let Some(node) = self.node.take() {
            let _ = self.core.destroy_object(node);
        }
    }
}

struct PersistentStreams<'c> {
    vmic_node: Option<pw::node::Node>,
    vmic_listener: Option<StreamListener<VirtualMicUserData>>,
    vmic_stream: StreamBox<'c>,
    mic_listener: Option<StreamListener<MicCaptureUserData>>,
    mic_stream: StreamBox<'c>,
    app_listener: Option<StreamListener<AppCaptureUserData>>,
    app_stream: Option<StreamBox<'c>>,
    clipper_return_cons: HeapCons<ClipperTap>,
    mic_retire_cons: Rc<RefCell<HeapCons<BoundaryResampler>>>,
    app_retire_cons: Rc<RefCell<HeapCons<BoundaryResampler>>>,
}

impl<'c> PersistentStreams<'c> {
    fn drain_retired_resamplers(&self) {
        if let Ok(mut cons) = self.mic_retire_cons.try_borrow_mut() {
            while cons.try_pop().is_some() {}
        }
        if let Ok(mut cons) = self.app_retire_cons.try_borrow_mut() {
            while cons.try_pop().is_some() {}
        }
    }

    fn teardown(mut self, core: &Core) -> Option<ClipperTap> {
        let _ = self.vmic_stream.set_active(false);
        let _ = self.vmic_stream.disconnect();
        let _ = self.mic_stream.set_active(false);
        let _ = self.mic_stream.disconnect();
        if let Some(ref app_stream) = self.app_stream {
            let _ = app_stream.set_active(false);
            let _ = app_stream.disconnect();
        }

        drop(self.vmic_listener.take());
        drop(self.mic_listener.take());
        drop(self.app_listener.take());

        self.drain_retired_resamplers();

        drop(self.app_stream.take());
        drop(self.mic_stream);
        drop(self.vmic_stream);

        // Destroy the virtual mic adapter node AFTER disconnecting its feed stream so
        // WirePlumber never attempts a fallback reconnect, leaving zero orphaned nodes.
        if let Some(node) = self.vmic_node.take() {
            let _ = core.destroy_object(node);
        }

        self.clipper_return_cons.try_pop()
    }
}

struct MonitorStreamHandle<'c> {
    mon_listener: Option<StreamListener<MonitorOutUserData>>,
    mon_stream: StreamBox<'c>,
    mixer_return_cons: HeapCons<Box<AudioMixer>>,
    mic_cons_return_cons: HeapCons<HeapCons<f32>>,
    vmic_prod_return_cons: HeapCons<HeapProd<f32>>,
    mon_retire_cons: Rc<RefCell<HeapCons<MonitorOutputResampler>>>,
}

impl<'c> MonitorStreamHandle<'c> {
    fn drain_retired_resamplers(&self) {
        if let Ok(mut cons) = self.mon_retire_cons.try_borrow_mut() {
            while cons.try_pop().is_some() {}
        }
    }

    fn teardown(
        mut self,
    ) -> (
        Option<Box<AudioMixer>>,
        Option<HeapCons<f32>>,
        Option<HeapProd<f32>>,
    ) {
        let _ = self.mon_stream.set_active(false);
        let _ = self.mon_stream.disconnect();
        drop(self.mon_listener.take());
        self.drain_retired_resamplers();
        drop(self.mon_stream);

        (
            self.mixer_return_cons.try_pop(),
            self.mic_cons_return_cons.try_pop(),
            self.vmic_prod_return_cons.try_pop(),
        )
    }
}

fn serialize_audio_format_pod(
    rate: Option<u32>,
    channels: Option<u32>,
    stereo_fl_fr: bool,
) -> Result<Vec<u8>, BackendError> {
    let mut audio_info = spa::param::audio::AudioInfoRaw::new();
    audio_info.set_format(spa::param::audio::AudioFormat::F32LE);
    if let Some(r) = rate {
        audio_info.set_rate(r);
    }
    if let Some(ch) = channels {
        audio_info.set_channels(ch);
        if stereo_fl_fr && ch == 2 {
            let mut position = [0; spa::param::audio::MAX_CHANNELS];
            position[0] = pw::spa::sys::SPA_AUDIO_CHANNEL_FL;
            position[1] = pw::spa::sys::SPA_AUDIO_CHANNEL_FR;
            audio_info.set_position(position);
        }
    }

    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: audio_info.into(),
    };
    let (cursor, _) = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj))
        .map_err(|e| BackendError::StreamError(format!("SPA pod serialize error: {e:?}")))?;
    Ok(cursor.into_inner())
}

fn build_persistent_streams<'c>(
    core: &'c Core,
    config: &AudioBackendConfig,
    resolved_mic_target: Option<&str>,
    initial_mic_channels: usize,
    clipper_tap: Option<ClipperTap>,
    silent_zero_detector: &Arc<SilentZeroDetector>,
) -> Result<(PersistentStreams<'c>, HeapCons<f32>, HeapProd<f32>), (BackendError, Option<ClipperTap>)>
{
    let (clipper_return_prod, mut clipper_return_cons) = HeapRb::<ClipperTap>::new(1).split();

    let (mic_prod, mic_cons) = HeapRb::<f32>::new(RINGBUF_FRAME_CAP * 2).split();
    let (vmic_prod, vmic_cons) = HeapRb::<f32>::new(RINGBUF_FRAME_CAP * 2).split();

    let (mic_swap_prod, mic_swap_cons) = HeapRb::<BoundaryResampler>::new(4).split();
    let (mic_retire_prod, mic_retire_cons) = HeapRb::<BoundaryResampler>::new(4).split();
    let mic_swap_prod = Rc::new(RefCell::new(mic_swap_prod));
    let mic_retire_cons = Rc::new(RefCell::new(mic_retire_cons));

    let (app_swap_prod, app_swap_cons) = HeapRb::<BoundaryResampler>::new(4).split();
    let (app_retire_prod, app_retire_cons) = HeapRb::<BoundaryResampler>::new(4).split();
    let app_swap_prod = Rc::new(RefCell::new(app_swap_prod));
    let app_retire_cons = Rc::new(RefCell::new(app_retire_cons));

    let mut recover_clipper = clipper_tap;

    // ------------------------------------------------------------------------
    // 1a. Real PipeWire Virtual Mic Adapter Node (`support.null-audio-sink`)
    //     Provides PipeWire's adapter format-conversion layer so pipewire-pulse,
    //     Linux Mint Sound Settings, Google Meet, Chrome, and Discord WebRTC can
    //     select and open "KlipDeck Virtual Mic" reliably.
    // ------------------------------------------------------------------------
    let vmic_desc = if config.virtual_mic_name.trim().is_empty() {
        VMIC_NODE_NAME_FALLBACK
    } else {
        config.virtual_mic_name.as_str()
    };
    let vmic_adapter_props = properties! {
        *pw::keys::FACTORY_NAME => "support.null-audio-sink",
        *pw::keys::NODE_NAME => VIRTUAL_MIC_NODE_NAME,
        *pw::keys::NODE_DESCRIPTION => vmic_desc,
        *pw::keys::MEDIA_CLASS => "Audio/Source/Virtual",
        *pw::keys::AUDIO_CHANNELS => "2",
        "audio.position" => "FL,FR",
        "monitor.channel-volumes" => "true",
        *pw::keys::OBJECT_LINGER => "false",
    };

    let vmic_node = match core.create_object::<pw::node::Node>("adapter", &vmic_adapter_props) {
        Ok(node) => node,
        Err(e) => {
            return Err((
                BackendError::StreamError(format!("virtual mic adapter creation: {e}")),
                recover_clipper.take(),
            ));
        }
    };
    let vmic_node_guard = VmicNodeGuard {
        core,
        node: Some(vmic_node),
    };
    eprintln!(
        "[klipdeck-audio] created virtual mic adapter '{VIRTUAL_MIC_NODE_NAME}' (desc='{vmic_desc}')"
    );
    let _ = core.sync(0);

    // ------------------------------------------------------------------------
    // 1b. Virtual Mic Playback Feed Stream (Direction::Output -> explicit link)
    //     "node.autoconnect = false" and "node.dont-reconnect = true" guarantee
    //     this feed links ONLY to klipdeck_virtual_mic via explicit link-factory
    //     Link objects and NEVER falls back to the user's speakers.
    // ------------------------------------------------------------------------
    let latency_frac = "1024/48000";
    let node_rate = "1/48000";
    let vmic_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Production",
        *pw::keys::NODE_NAME => VMIC_FEED_NODE_NAME,
        *pw::keys::NODE_DESCRIPTION => "KlipDeck Virtual Mic Feed",
        *pw::keys::NODE_AUTOCONNECT => "false",
        *pw::keys::NODE_DONT_RECONNECT => "true",
        *pw::keys::NODE_ALWAYS_PROCESS => "true",
        *pw::keys::NODE_PAUSE_ON_IDLE => "false",
        *pw::keys::NODE_GROUP => PIPEWIRE_NODE_GROUP,
        *pw::keys::NODE_LATENCY => latency_frac,
        *pw::keys::NODE_RATE => node_rate,
    };

    let vmic_stream = match StreamBox::new(core, VMIC_FEED_NODE_NAME, vmic_props) {
        Ok(s) => s,
        Err(e) => {
            return Err((
                BackendError::StreamError(format!("virtual mic stream creation: {e}")),
                recover_clipper.take(),
            ));
        }
    };

    let initial_vmic_resampler = match BoundaryResampler::new(
        INTERNAL_SAMPLE_RATE_HZ,
        INTERNAL_SAMPLE_RATE_HZ,
        usize::from(INTERNAL_CHANNELS),
        1.005,
    ) {
        Ok(r) => r,
        Err(err) => {
            drop(vmic_stream);
            return Err((err, recover_clipper.take()));
        }
    };

    let vmic_user_data = VirtualMicUserData {
        vmic_cons,
        vmic_resampler: initial_vmic_resampler,
        drift_ctrl: PipeWireDriftController::new(TARGET_DRIFT_RING_FRAMES, 0.004),
        ftz_configured: false,
        vmic_in_scratch: vec![0.0_f32; MAX_CALLBACK_FRAMES * 2],
        vmic_staging: vec![0.0_f32; BOUNDARY_STAGING_FRAMES * 2],
        vmic_staging_frames: 0,
    };

    let vmic_listener = match vmic_stream
        .add_local_listener_with_user_data(vmic_user_data)
        .state_changed(|_, _, old, new| {
            eprintln!("[klipdeck-audio] virtual mic stream state: {old:?} -> {new:?}");
        })
        .process(|stream, data| {
            // Strictly zero locks, zero allocs, zero logging, zero panics.
            if !data.ftz_configured {
                enable_ftz_daz();
                data.ftz_configured = true;
            }
            let Some(mut pw_buf) = stream.dequeue_buffer() else {
                return;
            };
            let requested_frames = pw_buf.requested() as usize;
            let stride = std::mem::size_of::<f32>() * usize::from(INTERNAL_CHANNELS);
            let Some(pw_data) = pw_buf.datas_mut().first_mut() else {
                drop(pw_buf);
                return;
            };
            let Some(out_bytes) = pw_data.data() else {
                let chunk = pw_data.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = stride as i32;
                *chunk.size_mut() = 0;
                drop(pw_buf);
                return;
            };

            out_bytes.fill(0);
            let max_buf_frames = (out_bytes.len() / stride).min(MAX_CALLBACK_FRAMES);
            let n_frames = if requested_frames > 0 {
                requested_frames.min(max_buf_frames)
            } else {
                max_buf_frames
            };
            let n_samples = n_frames * 2;
            if n_samples == 0 {
                let chunk = pw_data.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = stride as i32;
                *chunk.size_mut() = 0;
                drop(pw_buf);
                return;
            }

            // Soft trim only on extreme surge (>8x target) while PI resampler tracks steady clock drift.
            let max_backlog = n_samples + (4096 * 2);
            let occ = data.vmic_cons.occupied_len();
            if occ > max_backlog {
                let skip_count = occ.saturating_sub(n_samples + (TARGET_DRIFT_RING_FRAMES * 2)) & !1;
                data.vmic_cons.skip(skip_count);
            }

            let dt_sec = (n_frames as f64) / f64::from(INTERNAL_SAMPLE_RATE_HZ);
            let fill_frames = data.vmic_cons.occupied_len() / 2;
            // When ring builds >target, slightly speed consumption (>1.0); when low, slow down (<1.0).
            let rel_prod = data.drift_ctrl.update(fill_frames, dt_sec);
            let consume_ratio = (2.0 - rel_prod).clamp(0.996, 1.004);
            data.vmic_resampler.set_resample_ratio_relative(consume_ratio);

            let mut guard = 0usize;
            while data.vmic_staging_frames < n_frames && guard < 16 {
                guard += 1;
                let even_avail = data.vmic_cons.occupied_len() & !1;
                if even_avail == 0 {
                    break;
                }
                let in_chunk = even_avail.min(data.vmic_in_scratch.len());
                let Some(in_slice) = data.vmic_in_scratch.get_mut(..in_chunk) else {
                    break;
                };
                let popped = data.vmic_cons.pop_slice(in_slice);
                if popped == 0 {
                    break;
                }
                let staging = &mut data.vmic_staging;
                let staged_frames = &mut data.vmic_staging_frames;
                data.vmic_resampler
                    .process_interleaved(&in_slice[..popped], |stereo_48k| {
                        let out_frames = stereo_48k.len() / 2;
                        let cap_frames = staging.len() / 2;
                        let room_frames = cap_frames.saturating_sub(*staged_frames);
                        let copy_frames = out_frames.min(room_frames);
                        if copy_frames > 0 {
                            let start = *staged_frames * 2;
                            let end = start + copy_frames * 2;
                            if let (Some(src), Some(dst)) = (
                                stereo_48k.get(..copy_frames * 2),
                                staging.get_mut(start..end),
                            ) {
                                dst.copy_from_slice(src);
                                *staged_frames += copy_frames;
                            }
                        }
                    });
            }

            let available_frames = data.vmic_staging_frames.min(n_frames);
            if let Some(out_slice) = out_bytes.get_mut(..n_frames * stride) {
                for (f_idx, frame_bytes) in out_slice.chunks_exact_mut(stride).enumerate() {
                    let (l, r) = if f_idx < available_frames {
                        let base = f_idx * 2;
                        let sl = data.vmic_staging.get(base).copied().unwrap_or(0.0);
                        let sr = data.vmic_staging.get(base + 1).copied().unwrap_or(0.0);
                        (
                            if sl.is_finite() { sl } else { 0.0 },
                            if sr.is_finite() { sr } else { 0.0 },
                        )
                    } else {
                        (0.0, 0.0)
                    };
                    if let Some(c0) = frame_bytes.get_mut(0..4) {
                        c0.copy_from_slice(&l.to_le_bytes());
                    }
                    if let Some(c1) = frame_bytes.get_mut(4..8) {
                        c1.copy_from_slice(&r.to_le_bytes());
                    }
                }
            }

            if available_frames > 0 {
                let rem = data.vmic_staging_frames.saturating_sub(available_frames);
                if rem > 0 {
                    let src_start = available_frames * 2;
                    let src_end = data.vmic_staging_frames * 2;
                    if src_end <= data.vmic_staging.len() {
                        data.vmic_staging.copy_within(src_start..src_end, 0);
                    }
                }
                data.vmic_staging_frames = rem;
            }

            let chunk = pw_data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = stride as i32;
            *chunk.size_mut() = (stride * n_frames) as u32;
            drop(pw_buf);
        })
        .register()
    {
        Ok(l) => l,
        Err(e) => {
            drop(vmic_stream);
            return Err((
                BackendError::StreamError(format!("virtual mic listener registration: {e}")),
                recover_clipper.take(),
            ));
        }
    };

    let vmic_pod_bytes = match serialize_audio_format_pod(
        Some(INTERNAL_SAMPLE_RATE_HZ),
        Some(u32::from(INTERNAL_CHANNELS)),
        true,
    ) {
        Ok(b) => b,
        Err(err) => {
            drop(vmic_listener);
            drop(vmic_stream);
            return Err((err, recover_clipper.take()));
        }
    };
    let Some(vmic_pod) = Pod::from_bytes(&vmic_pod_bytes) else {
        drop(vmic_listener);
        drop(vmic_stream);
        return Err((
            BackendError::StreamError("invalid virtual mic SPA pod".to_string()),
            recover_clipper.take(),
        ));
    };
    let mut vmic_params = [vmic_pod];
    if let Err(e) = vmic_stream.connect(
        spa::utils::Direction::Output,
        None,
        StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut vmic_params,
    ) {
        drop(vmic_listener);
        drop(vmic_stream);
        return Err((
            BackendError::StreamError(format!("virtual mic connect failed: {e}")),
            recover_clipper.take(),
        ));
    }
    eprintln!(
        "[klipdeck-audio] connected virtual mic feed stream '{VMIC_FEED_NODE_NAME}' (48kHz F32LE FL/FR, explicit link mode)"
    );

    // ------------------------------------------------------------------------
    // 2. Physical Mic Capture Stream (Direction::Input -> BoundaryResampler + PI Drift -> 48kHz mixer)
    // ------------------------------------------------------------------------
    let mut mic_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::NODE_NAME => MIC_CAPTURE_NODE_NAME,
        *pw::keys::NODE_DESCRIPTION => "KlipDeck Physical Mic Capture",
        *pw::keys::NODE_GROUP => PIPEWIRE_NODE_GROUP,
        *pw::keys::NODE_LATENCY => latency_frac,
    };
    if let Some(input_id) = resolved_mic_target {
        mic_props.insert("target.object", input_id);
    }

    let mic_stream = match StreamBox::new(core, MIC_CAPTURE_NODE_NAME, mic_props) {
        Ok(s) => s,
        Err(e) => {
            let _ = vmic_stream.disconnect();
            drop(vmic_listener);
            drop(vmic_stream);
            return Err((
                BackendError::StreamError(format!("mic capture stream creation: {e}")),
                recover_clipper.take(),
            ));
        }
    };

    let init_mic_ch = initial_mic_channels.max(1);
    let initial_mic_resampler = match BoundaryResampler::new(
        INTERNAL_SAMPLE_RATE_HZ,
        INTERNAL_SAMPLE_RATE_HZ,
        init_mic_ch,
        1.005,
    ) {
        Ok(r) => r,
        Err(err) => {
            let _ = vmic_stream.disconnect();
            drop(vmic_listener);
            drop(vmic_stream);
            return Err((err, recover_clipper.take()));
        }
    };

    let mic_user_data = MicCaptureUserData {
        resampler: initial_mic_resampler,
        swap_cons: mic_swap_cons,
        retire_prod: mic_retire_prod,
        drift_ctrl: PipeWireDriftController::new(TARGET_DRIFT_RING_FRAMES, 0.004),
        ftz_configured: false,
        mic_prod,
        silent_zero_detector: Arc::clone(silent_zero_detector),
        decode_scratch: vec![0.0_f32; MAX_CALLBACK_FRAMES * 8],
    };

    let mic_swap_prod_param = Rc::clone(&mic_swap_prod);
    let mic_retire_cons_param = Rc::clone(&mic_retire_cons);
    let mic_last_format = Cell::new((INTERNAL_SAMPLE_RATE_HZ, init_mic_ch));

    let mic_listener = match mic_stream
        .add_local_listener_with_user_data(mic_user_data)
        .state_changed(|_, _, old, new| {
            eprintln!("[klipdeck-audio] mic capture stream state: {old:?} -> {new:?}");
        })
        .param_changed(move |_, _data, id, param| {
            let Some(param) = param else {
                return;
            };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let Ok((media_type, media_subtype)) = format_utils::parse_format(param) else {
                return;
            };
            if media_type != MediaType::Audio || media_subtype != MediaSubtype::Raw {
                return;
            }
            let mut info = spa::param::audio::AudioInfoRaw::new();
            if info.parse(param).is_err() {
                return;
            }
            let new_rate = info.rate().max(1);
            let new_channels = (info.channels() as usize).max(1);
            eprintln!(
                "[klipdeck-audio] mic capture format negotiated: rate={new_rate}Hz, channels={new_channels}, format={:?}",
                info.format()
            );
            if (new_rate, new_channels) != mic_last_format.get() {
                mic_last_format.set((new_rate, new_channels));
                if let Ok(new_resampler) =
                    BoundaryResampler::new(new_rate, INTERNAL_SAMPLE_RATE_HZ, new_channels, 1.05)
                {
                    if let Ok(mut prod) = mic_swap_prod_param.try_borrow_mut() {
                        let _ = prod.try_push(new_resampler);
                    }
                }
            }
            if let Ok(mut cons) = mic_retire_cons_param.try_borrow_mut() {
                while cons.try_pop().is_some() {}
            }
        })
        .process(|stream, data| {
            // Strictly zero locks, zero allocs, zero logging, zero panics.
            if !data.ftz_configured {
                enable_ftz_daz();
                data.ftz_configured = true;
            }
            while let Some(next_resampler) = data.swap_cons.try_pop() {
                let old = std::mem::replace(&mut data.resampler, next_resampler);
                let _ = data.retire_prod.try_push(old);
            }

            let Some(mut pw_buf) = stream.dequeue_buffer() else {
                return;
            };
            let Some(pw_data) = pw_buf.datas_mut().first_mut() else {
                return;
            };
            let chunk_size = pw_data.chunk().size() as usize;
            // Never count empty startup/unready buffers as digital microphone silence.
            if chunk_size == 0 {
                return;
            }
            let chunk_offset = pw_data.chunk().offset() as usize;
            let chunk_stride = pw_data.chunk().stride().max(0) as usize;
            let Some(raw_bytes) = pw_data.data() else {
                return;
            };
            let end = chunk_offset.saturating_add(chunk_size).min(raw_bytes.len());
            let Some(valid_bytes) = raw_bytes.get(chunk_offset..end) else {
                return;
            };

            let src_ch = data.resampler.src_channels().max(1);
            let src_rate = data.resampler.src_rate().max(1);
            let sample_bytes = src_ch * 4;
            let frame_bytes = if chunk_stride >= sample_bytes {
                chunk_stride
            } else {
                sample_bytes
            };
            if valid_bytes.len() < frame_bytes {
                return;
            }
            let max_chunk_frames = (data.decode_scratch.len() / src_ch).max(1);

            let mut byte_pos = 0usize;
            while byte_pos + frame_bytes <= valid_bytes.len() {
                let remaining_frames = (valid_bytes.len() - byte_pos) / frame_bytes;
                let batch_frames = remaining_frames.min(max_chunk_frames);
                let batch_samples = batch_frames * src_ch;
                let batch_bytes = batch_frames * frame_bytes;
                let Some(slice_bytes) = valid_bytes.get(byte_pos..byte_pos + batch_bytes) else {
                    break;
                };
                let Some(dst_floats) = data.decode_scratch.get_mut(..batch_samples) else {
                    break;
                };

                let mut out_idx = 0usize;
                for frame_slice in slice_bytes.chunks_exact(frame_bytes) {
                    for ch_idx in 0..src_ch {
                        let off = ch_idx * 4;
                        if let (Some(bytes4), Some(dst)) = (
                            frame_slice.get(off..off + 4),
                            dst_floats.get_mut(out_idx),
                        ) {
                            if let [b0, b1, b2, b3] = *bytes4 {
                                let sample = f32::from_le_bytes([b0, b1, b2, b3]);
                                *dst = if sample.is_finite() { sample } else { 0.0 };
                            }
                        }
                        out_idx += 1;
                    }
                }

                let fill_frames = data.mic_prod.occupied_len() / 2;
                let dt_sec = (batch_frames as f64) / f64::from(src_rate);
                let rel = data.drift_ctrl.update(fill_frames, dt_sec);
                data.resampler.set_resample_ratio_relative(rel);

                let detector = &data.silent_zero_detector;
                let mic_prod = &mut data.mic_prod;
                data.resampler.process_interleaved(dst_floats, |stereo_48k| {
                    detector.observe_stereo_block(stereo_48k);
                    let _ = mic_prod.push_slice(stereo_48k);
                });

                byte_pos += batch_bytes;
            }
        })
        .register()
    {
        Ok(l) => l,
        Err(e) => {
            let _ = vmic_stream.disconnect();
            drop(vmic_listener);
            drop(vmic_stream);
            return Err((
                BackendError::StreamError(format!("mic capture listener registration: {e}")),
                recover_clipper.take(),
            ));
        }
    };

    let mic_pod_bytes = match serialize_audio_format_pod(None, None, false) {
        Ok(b) => b,
        Err(err) => {
            drop(mic_listener);
            drop(mic_stream);
            let _ = vmic_stream.disconnect();
            drop(vmic_listener);
            drop(vmic_stream);
            return Err((err, recover_clipper.take()));
        }
    };
    let Some(mic_pod) = Pod::from_bytes(&mic_pod_bytes) else {
        drop(mic_listener);
        drop(mic_stream);
        let _ = vmic_stream.disconnect();
        drop(vmic_listener);
        drop(vmic_stream);
        return Err((
            BackendError::StreamError("invalid mic SPA pod".to_string()),
            recover_clipper.take(),
        ));
    };
    let mut mic_params = [mic_pod];
    if let Err(e) = mic_stream.connect(
        spa::utils::Direction::Input,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut mic_params,
    ) {
        drop(mic_listener);
        drop(mic_stream);
        let _ = vmic_stream.disconnect();
        drop(vmic_listener);
        drop(vmic_stream);
        return Err((
            BackendError::StreamError(format!("mic capture connect failed: {e}")),
            recover_clipper.take(),
        ));
    }

    // ------------------------------------------------------------------------
    // 3. Optional Target-App Capture Stream (Discord/Chromium -> ClipperTap)
    // ------------------------------------------------------------------------
    let (app_listener, app_stream) = if let Some(ref target) = config.loopback_target {
        let mut app_props = properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Communication",
            *pw::keys::NODE_NAME => APP_CAPTURE_NODE_NAME,
            *pw::keys::NODE_DESCRIPTION => "KlipDeck App Clipper Capture",
            *pw::keys::NODE_GROUP => PIPEWIRE_NODE_GROUP,
            *pw::keys::STREAM_CAPTURE_SINK => "true",
        };
        app_props.insert("target.object", target.as_str());

        let stream = match StreamBox::new(core, APP_CAPTURE_NODE_NAME, app_props) {
            Ok(s) => s,
            Err(e) => {
                let _ = mic_stream.disconnect();
                drop(mic_listener);
                drop(mic_stream);
                let _ = vmic_stream.disconnect();
                drop(vmic_listener);
                drop(vmic_stream);
                return Err((
                    BackendError::StreamError(format!("app capture stream creation: {e}")),
                    recover_clipper.take(),
                ));
            }
        };

        let initial_app_resampler = match BoundaryResampler::new(
            INTERNAL_SAMPLE_RATE_HZ,
            INTERNAL_SAMPLE_RATE_HZ,
            usize::from(INTERNAL_CHANNELS),
            1.0,
        ) {
            Ok(r) => r,
            Err(err) => {
                drop(stream);
                let _ = mic_stream.disconnect();
                drop(mic_listener);
                drop(mic_stream);
                let _ = vmic_stream.disconnect();
                drop(vmic_listener);
                drop(vmic_stream);
                return Err((err, recover_clipper.take()));
            }
        };

        let app_user_data = AppCaptureUserData {
            resampler: initial_app_resampler,
            swap_cons: app_swap_cons,
            retire_prod: app_retire_prod,
            ftz_configured: false,
            clipper_tap: recover_clipper.take(),
            clipper_return_prod,
            decode_scratch: vec![0.0_f32; MAX_CALLBACK_FRAMES * 8],
        };

        let app_swap_prod_param = Rc::clone(&app_swap_prod);
        let app_retire_cons_param = Rc::clone(&app_retire_cons);
        let app_last_format = Cell::new((INTERNAL_SAMPLE_RATE_HZ, usize::from(INTERNAL_CHANNELS)));

        let listener = match stream
            .add_local_listener_with_user_data(app_user_data)
            .param_changed(move |_, _data, id, param| {
                let Some(param) = param else {
                    return;
                };
                if id != spa::param::ParamType::Format.as_raw() {
                    return;
                }
                let Ok((media_type, media_subtype)) = format_utils::parse_format(param) else {
                    return;
                };
                if media_type != MediaType::Audio || media_subtype != MediaSubtype::Raw {
                    return;
                }
                let mut info = spa::param::audio::AudioInfoRaw::new();
                if info.parse(param).is_err() {
                    return;
                }
                let new_rate = info.rate().max(1);
                let new_channels = (info.channels() as usize).max(1);
                if (new_rate, new_channels) != app_last_format.get() {
                    app_last_format.set((new_rate, new_channels));
                    if let Ok(new_resampler) =
                        BoundaryResampler::new(new_rate, INTERNAL_SAMPLE_RATE_HZ, new_channels, 1.05)
                    {
                        if let Ok(mut prod) = app_swap_prod_param.try_borrow_mut() {
                            let _ = prod.try_push(new_resampler);
                        }
                    }
                }
                if let Ok(mut cons) = app_retire_cons_param.try_borrow_mut() {
                    while cons.try_pop().is_some() {}
                }
            })
            .process(|stream, data| {
                if !data.ftz_configured {
                    enable_ftz_daz();
                    data.ftz_configured = true;
                }
                while let Some(next_resampler) = data.swap_cons.try_pop() {
                    let old = std::mem::replace(&mut data.resampler, next_resampler);
                    let _ = data.retire_prod.try_push(old);
                }

                let Some(mut pw_buf) = stream.dequeue_buffer() else {
                    return;
                };
                let Some(pw_data) = pw_buf.datas_mut().first_mut() else {
                    return;
                };
                let chunk_size = pw_data.chunk().size() as usize;
                let chunk_offset = pw_data.chunk().offset() as usize;
                let Some(raw_bytes) = pw_data.data() else {
                    return;
                };
                let end = chunk_offset.saturating_add(chunk_size).min(raw_bytes.len());
                let Some(valid_bytes) = raw_bytes.get(chunk_offset..end) else {
                    return;
                };

                let src_ch = data.resampler.src_channels().max(1);
                let frame_bytes = src_ch * 4;
                let max_chunk_frames = (data.decode_scratch.len() / src_ch).max(1);

                let mut byte_pos = 0usize;
                while byte_pos + frame_bytes <= valid_bytes.len() {
                    let remaining_frames = (valid_bytes.len() - byte_pos) / frame_bytes;
                    let batch_frames = remaining_frames.min(max_chunk_frames);
                    let batch_samples = batch_frames * src_ch;
                    let batch_bytes = batch_frames * frame_bytes;
                    let Some(slice_bytes) = valid_bytes.get(byte_pos..byte_pos + batch_bytes)
                    else {
                        break;
                    };
                    let Some(dst_floats) = data.decode_scratch.get_mut(..batch_samples) else {
                        break;
                    };

                    for (chunk, dst) in slice_bytes.chunks_exact(4).zip(dst_floats.iter_mut()) {
                        if let [b0, b1, b2, b3] = *chunk {
                            *dst = f32::from_le_bytes([b0, b1, b2, b3]);
                        }
                    }

                    if let Some(tap) = data.clipper_tap.as_mut() {
                        data.resampler.process_interleaved(dst_floats, |stereo_48k| {
                            tap.push_interleaved(stereo_48k);
                        });
                    }

                    byte_pos += batch_bytes;
                }
            })
            .register()
        {
            Ok(l) => l,
            Err(e) => {
                drop(stream);
                let _ = mic_stream.disconnect();
                drop(mic_listener);
                drop(mic_stream);
                let _ = vmic_stream.disconnect();
                drop(vmic_listener);
                drop(vmic_stream);
                return Err((
                    BackendError::StreamError(format!("app capture listener registration: {e}")),
                    clipper_return_cons.try_pop(),
                ));
            }
        };

        let app_pod_bytes = match serialize_audio_format_pod(None, None, false) {
            Ok(b) => b,
            Err(err) => {
                drop(listener);
                drop(stream);
                let _ = mic_stream.disconnect();
                drop(mic_listener);
                drop(mic_stream);
                let _ = vmic_stream.disconnect();
                drop(vmic_listener);
                drop(vmic_stream);
                return Err((err, clipper_return_cons.try_pop()));
            }
        };
        let Some(app_pod) = Pod::from_bytes(&app_pod_bytes) else {
            drop(listener);
            drop(stream);
            let _ = mic_stream.disconnect();
            drop(mic_listener);
            drop(mic_stream);
            let _ = vmic_stream.disconnect();
            drop(vmic_listener);
            drop(vmic_stream);
            return Err((
                BackendError::StreamError("invalid app capture SPA pod".to_string()),
                clipper_return_cons.try_pop(),
            ));
        };
        let mut app_params = [app_pod];
        if let Err(e) = stream.connect(
            spa::utils::Direction::Input,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
            &mut app_params,
        ) {
            drop(listener);
            drop(stream);
            let _ = mic_stream.disconnect();
            drop(mic_listener);
            drop(mic_stream);
            let _ = vmic_stream.disconnect();
            drop(vmic_listener);
            drop(vmic_stream);
            return Err((
                BackendError::StreamError(format!("app capture connect failed: {e}")),
                clipper_return_cons.try_pop(),
            ));
        }

        (Some(listener), Some(stream))
    } else {
        (None, None)
    };

    Ok((
        PersistentStreams {
            vmic_node: Some(vmic_node_guard.take()),
            vmic_listener: Some(vmic_listener),
            vmic_stream,
            mic_listener: Some(mic_listener),
            mic_stream,
            app_listener,
            app_stream,
            clipper_return_cons,
            mic_retire_cons,
            app_retire_cons,
        },
        mic_cons,
        vmic_prod,
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_monitor_stream<'c>(
    core: &'c Core,
    config: &AudioBackendConfig,
    mixer: Box<AudioMixer>,
    mic_cons: HeapCons<f32>,
    vmic_prod: HeapProd<f32>,
    watchdog: &Arc<CallbackWatchdog>,
    monitor_trim_bits: &Arc<AtomicU32>,
) -> Result<
    MonitorStreamHandle<'c>,
    (
        BackendError,
        Option<Box<AudioMixer>>,
        Option<HeapCons<f32>>,
        Option<HeapProd<f32>>,
    ),
> {
    let (mixer_return_prod, mut mixer_return_cons) = HeapRb::<Box<AudioMixer>>::new(1).split();
    let (mic_cons_return_prod, mut mic_cons_return_cons) = HeapRb::<HeapCons<f32>>::new(1).split();
    let (vmic_prod_return_prod, mut vmic_prod_return_cons) = HeapRb::<HeapProd<f32>>::new(1).split();

    let (mon_swap_prod, mon_swap_cons) = HeapRb::<MonitorOutputResampler>::new(4).split();
    let (mon_retire_prod, mon_retire_cons) = HeapRb::<MonitorOutputResampler>::new(4).split();
    let mon_swap_prod = Rc::new(RefCell::new(mon_swap_prod));
    let mon_retire_cons = Rc::new(RefCell::new(mon_retire_cons));

    let mut recover_mixer = Some(mixer);
    let mut recover_mic_cons = Some(mic_cons);
    let mut recover_vmic_prod = Some(vmic_prod);

    let latency_frac = "1024/48000";
    let node_rate = "1/48000";
    let mut mon_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Music",
        *pw::keys::NODE_NAME => MONITOR_OUT_NODE_NAME,
        *pw::keys::NODE_DESCRIPTION => "KlipDeck Monitor Out",
        *pw::keys::NODE_ALWAYS_PROCESS => "true",
        *pw::keys::NODE_PAUSE_ON_IDLE => "false",
        *pw::keys::NODE_GROUP => PIPEWIRE_NODE_GROUP,
        *pw::keys::NODE_LATENCY => latency_frac,
        *pw::keys::NODE_RATE => node_rate,
        *pw::keys::AUDIO_CHANNELS => "2",
        "audio.rate" => "48000",
    };
    if let Some(ref output_id) = config.output_device_id {
        mon_props.insert("target.object", output_id.as_str());
    }

    let mon_stream = match StreamBox::new(core, MONITOR_OUT_NODE_NAME, mon_props) {
        Ok(s) => s,
        Err(e) => {
            return Err((
                BackendError::StreamError(format!("monitor stream creation: {e}")),
                recover_mixer.take(),
                recover_mic_cons.take(),
                recover_vmic_prod.take(),
            ));
        }
    };

    let initial_mon_resampler =
        match MonitorOutputResampler::new(INTERNAL_SAMPLE_RATE_HZ, usize::from(INTERNAL_CHANNELS)) {
            Ok(r) => r,
            Err(err) => {
                drop(mon_stream);
                return Err((
                    err,
                    recover_mixer.take(),
                    recover_mic_cons.take(),
                    recover_vmic_prod.take(),
                ));
            }
        };

    let mon_user_data = MonitorOutUserData {
        mixer: recover_mixer.take(),
        mixer_return_prod,
        mic_cons: recover_mic_cons.take(),
        mic_cons_return_prod,
        vmic_prod: recover_vmic_prod.take(),
        vmic_prod_return_prod,
        watchdog: Arc::clone(watchdog),
        resampler: initial_mon_resampler,
        swap_cons: mon_swap_cons,
        retire_prod: mon_retire_prod,
        trim_bits: Arc::clone(monitor_trim_bits),
        ftz_configured: false,
        mic_scratch: vec![0.0_f32; MAX_CALLBACK_FRAMES * 2],
        vmic_scratch: vec![0.0_f32; MAX_CALLBACK_FRAMES * 2],
        mon_scratch: vec![0.0_f32; MAX_CALLBACK_FRAMES * 2],
    };

    let mon_swap_prod_param = Rc::clone(&mon_swap_prod);
    let mon_retire_cons_param = Rc::clone(&mon_retire_cons);
    let mon_last_format = Cell::new((INTERNAL_SAMPLE_RATE_HZ, usize::from(INTERNAL_CHANNELS)));

    let mon_listener = match mon_stream
        .add_local_listener_with_user_data(mon_user_data)
        .state_changed(|_, data, old, new| {
            eprintln!("[klipdeck-audio] monitor stream state: {old:?} -> {new:?}");
            if matches!(new, pw::stream::StreamState::Streaming) {
                data.watchdog.record_heartbeat();
            }
        })
        .param_changed(move |_, _data, id, param| {
            let Some(param) = param else {
                return;
            };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let Ok((media_type, media_subtype)) = format_utils::parse_format(param) else {
                return;
            };
            if media_type != MediaType::Audio || media_subtype != MediaSubtype::Raw {
                return;
            }
            let mut info = spa::param::audio::AudioInfoRaw::new();
            if info.parse(param).is_err() {
                return;
            }
            let new_rate = info.rate().max(1);
            let new_channels = (info.channels() as usize).max(1);
            if (new_rate, new_channels) != mon_last_format.get() {
                mon_last_format.set((new_rate, new_channels));
                eprintln!(
                    "[klipdeck-audio] monitor stream negotiated format: {} Hz, {} ch",
                    new_rate, new_channels
                );
                if let Ok(new_resampler) = MonitorOutputResampler::new(new_rate, new_channels) {
                    if let Ok(mut prod) = mon_swap_prod_param.try_borrow_mut() {
                        let _ = prod.try_push(new_resampler);
                    }
                }
            }
            if let Ok(mut cons) = mon_retire_cons_param.try_borrow_mut() {
                while cons.try_pop().is_some() {}
            }
        })
        .process(|stream, data| {
            // Strictly zero locks, zero allocs, zero logging, zero panics.
            if !data.ftz_configured {
                enable_ftz_daz();
                data.ftz_configured = true;
            }
            data.watchdog.record_heartbeat();

            while let Some(next_resampler) = data.swap_cons.try_pop() {
                let old = std::mem::replace(&mut data.resampler, next_resampler);
                let _ = data.retire_prod.try_push(old);
            }

            let Some(mut pw_buf) = stream.dequeue_buffer() else {
                return;
            };
            let requested_frames = pw_buf.requested() as usize;
            let dst_rate = data.resampler.dst_rate();
            let dst_channels = data.resampler.dst_channels().max(1);
            let stride = std::mem::size_of::<f32>() * dst_channels;
            let Some(pw_data) = pw_buf.datas_mut().first_mut() else {
                drop(pw_buf);
                return;
            };
            let Some(out_bytes) = pw_data.data() else {
                let chunk = pw_data.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = stride as i32;
                *chunk.size_mut() = 0;
                drop(pw_buf);
                return;
            };

            out_bytes.fill(0);
            let max_buf_frames = (out_bytes.len() / stride).min(MAX_CALLBACK_FRAMES);
            let n_frames = if requested_frames > 0 {
                requested_frames.min(max_buf_frames)
            } else {
                max_buf_frames
            };
            if n_frames == 0 {
                let chunk = pw_data.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = stride as i32;
                *chunk.size_mut() = 0;
                drop(pw_buf);
                return;
            }
            let trim_gain = f32::from_bits(data.trim_bits.load(Ordering::Acquire));

            if dst_rate == INTERNAL_SAMPLE_RATE_HZ && dst_channels == usize::from(INTERNAL_CHANNELS) {
                let n_samples = n_frames * 2;
                let (Some(mic_in), Some(vmic_out), Some(mon_out)) = (
                    data.mic_scratch.get_mut(..n_samples),
                    data.vmic_scratch.get_mut(..n_samples),
                    data.mon_scratch.get_mut(..n_samples),
                ) else {
                    let chunk = pw_data.chunk_mut();
                    *chunk.offset_mut() = 0;
                    *chunk.stride_mut() = stride as i32;
                    *chunk.size_mut() = 0;
                    drop(pw_buf);
                    return;
                };

                if let Some(mic_cons) = data.mic_cons.as_mut() {
                    pop_mic_frames_bounded(mic_cons, mic_in);
                } else {
                    mic_in.fill(0.0);
                }

                if let Some(mixer) = data.mixer.as_mut() {
                    mixer.process_block(mic_in, vmic_out, mon_out);
                } else {
                    vmic_out.fill(0.0);
                    mon_out.fill(0.0);
                }

                if let Some(vmic_prod) = data.vmic_prod.as_mut() {
                    let even_vacant = vmic_prod.vacant_len() & !1;
                    let vmic_push = even_vacant.min(vmic_out.len());
                    if vmic_push > 0 {
                        let _ = vmic_prod.push_slice(&vmic_out[..vmic_push]);
                    }
                }

                if let Some(out_slice) = out_bytes.get_mut(..n_frames * stride) {
                    for (dst_chunk, &sample) in out_slice.chunks_exact_mut(4).zip(mon_out.iter()) {
                        let scaled = sample * trim_gain;
                        let clean = if scaled.is_finite() { scaled } else { 0.0 };
                        dst_chunk.copy_from_slice(&clean.to_le_bytes());
                    }
                }

                let chunk = pw_data.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = stride as i32;
                *chunk.size_mut() = (stride * n_frames) as u32;
                drop(pw_buf);
            } else {
                let mut guard = 0usize;
                while data.resampler.staged_frames() < n_frames && guard < 32 {
                    guard += 1;
                    let in_req = data.resampler.input_frames_next().min(MAX_CALLBACK_FRAMES);
                    if in_req == 0 {
                        break;
                    }
                    let req_samples = in_req * 2;
                    let (Some(mic_in), Some(vmic_out), Some(mon_out)) = (
                        data.mic_scratch.get_mut(..req_samples),
                        data.vmic_scratch.get_mut(..req_samples),
                        data.mon_scratch.get_mut(..req_samples),
                    ) else {
                        break;
                    };
                    if let Some(mic_cons) = data.mic_cons.as_mut() {
                        pop_mic_frames_bounded(mic_cons, mic_in);
                    } else {
                        mic_in.fill(0.0);
                    }
                    if let Some(mixer) = data.mixer.as_mut() {
                        mixer.process_block(mic_in, vmic_out, mon_out);
                    } else {
                        vmic_out.fill(0.0);
                        mon_out.fill(0.0);
                    }
                    if let Some(vmic_prod) = data.vmic_prod.as_mut() {
                        let even_vacant = vmic_prod.vacant_len() & !1;
                        let vmic_push = even_vacant.min(vmic_out.len());
                        if vmic_push > 0 {
                            let _ = vmic_prod.push_slice(&vmic_out[..vmic_push]);
                        }
                    }
                    if !data.resampler.push_48k_chunk(mon_out) {
                        break;
                    }
                }

                let written_frames = data.resampler.drain_to_bytes(out_bytes, n_frames, trim_gain);
                let chunk = pw_data.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = stride as i32;
                *chunk.size_mut() = (stride * written_frames) as u32;
                drop(pw_buf);
            }
        })
        .register()
    {
        Ok(l) => l,
        Err(e) => {
            drop(mon_stream);
            return Err((
                BackendError::StreamError(format!("monitor listener registration: {e}")),
                mixer_return_cons.try_pop(),
                mic_cons_return_cons.try_pop(),
                vmic_prod_return_cons.try_pop(),
            ));
        }
    };

    let mon_pod_bytes = match serialize_audio_format_pod(
        Some(INTERNAL_SAMPLE_RATE_HZ),
        Some(u32::from(INTERNAL_CHANNELS)),
        true,
    ) {
        Ok(b) => b,
        Err(err) => {
            drop(mon_listener);
            drop(mon_stream);
            return Err((
                err,
                mixer_return_cons.try_pop(),
                mic_cons_return_cons.try_pop(),
                vmic_prod_return_cons.try_pop(),
            ));
        }
    };
    let Some(mon_pod) = Pod::from_bytes(&mon_pod_bytes) else {
        drop(mon_listener);
        drop(mon_stream);
        return Err((
            BackendError::StreamError("invalid monitor SPA pod".to_string()),
            mixer_return_cons.try_pop(),
            mic_cons_return_cons.try_pop(),
            vmic_prod_return_cons.try_pop(),
        ));
    };
    let mut mon_params = [mon_pod];
    if let Err(e) = mon_stream.connect(
        spa::utils::Direction::Output,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut mon_params,
    ) {
        drop(mon_listener);
        drop(mon_stream);
        return Err((
            BackendError::StreamError(format!("monitor connect failed: {e}")),
            mixer_return_cons.try_pop(),
            mic_cons_return_cons.try_pop(),
            vmic_prod_return_cons.try_pop(),
        ));
    }

    Ok(MonitorStreamHandle {
        mon_listener: Some(mon_listener),
        mon_stream,
        mixer_return_cons,
        mic_cons_return_cons,
        vmic_prod_return_cons,
        mon_retire_cons,
    })
}

enum SessionExitReason {
    Shutdown(Option<Box<AudioMixer>>, Option<ClipperTap>),
    CoreError(Option<Box<AudioMixer>>, Option<ClipperTap>),
}

#[allow(clippy::too_many_arguments)]
fn run_pipewire_thread(
    config: AudioBackendConfig,
    mut resources: IdleAudioResources,
    watchdog: Arc<CallbackWatchdog>,
    silent_zero_detector: Arc<SilentZeroDetector>,
    monitor_trim_bits: Arc<AtomicU32>,
    stop_flag: Arc<AtomicBool>,
    mut pw_rx: pw_channel::Receiver<PwControlMsg>,
    startup_tx: mpsc::SyncSender<Result<(), BackendError>>,
) -> IdleAudioResources {
    pw::init();
    let mut startup_tx_opt = Some(startup_tx);
    let mut dummy_clock = DummySilentClock::new();

    loop {
        if stop_flag.load(Ordering::Acquire) {
            return resources;
        }

        let mainloop = match MainLoopBox::new(None) {
            Ok(ml) => ml,
            Err(e) => {
                if let Some(tx) = startup_tx_opt.take() {
                    let _ = tx.send(Err(BackendError::DeviceUnavailable(format!(
                        "PipeWire MainLoopBox init failed: {e}"
                    ))));
                    return resources;
                }
                run_offline_dummy_clock(
                    &mut resources,
                    &mut dummy_clock,
                    &watchdog,
                    &stop_flag,
                    Duration::from_millis(HOT_REBIND_RETRY_MS),
                );
                continue;
            }
        };

        let context = match ContextBox::new(mainloop.loop_(), None) {
            Ok(ctx) => ctx,
            Err(e) => {
                if let Some(tx) = startup_tx_opt.take() {
                    let _ = tx.send(Err(BackendError::DeviceUnavailable(format!(
                        "PipeWire ContextBox init failed: {e}"
                    ))));
                    return resources;
                }
                run_offline_dummy_clock(
                    &mut resources,
                    &mut dummy_clock,
                    &watchdog,
                    &stop_flag,
                    Duration::from_millis(HOT_REBIND_RETRY_MS),
                );
                continue;
            }
        };

        let core = match context.connect(None) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[klipdeck-audio] PipeWire daemon connection failed: {e}");
                if let Some(tx) = startup_tx_opt.take() {
                    let _ = tx.send(Err(BackendError::DeviceUnavailable(format!(
                        "PipeWire daemon unavailable: {e}"
                    ))));
                    return resources;
                }
                // PipeWire restarted or temporarily absent: keep dummy clock alive and retry.
                run_offline_dummy_clock(
                    &mut resources,
                    &mut dummy_clock,
                    &watchdog,
                    &stop_flag,
                    Duration::from_millis(HOT_REBIND_RETRY_MS),
                );
                watchdog.begin_rebind();
                continue;
            }
        };

        let exit_reason;
        {
            let registry: Option<RegistryBox<'_>> = core.get_registry().ok();

            let Some(mixer) = resources.mixer.take() else {
                if let Some(tx) = startup_tx_opt.take() {
                    let _ = tx.send(Err(BackendError::StreamError(
                        "audio mixer missing".to_string(),
                    )));
                }
                return resources;
            };
            let clipper_tap = resources.clipper_tap.take();

            let vmic_match_name = if config.virtual_mic_name.trim().is_empty() {
                VMIC_NODE_NAME_FALLBACK.to_string()
            } else {
                config.virtual_mic_name.clone()
            };

            let inputs_snapshot = enumerate_pipewire_devices(DeviceDirectionFilter::Input)
                .unwrap_or_default();
            let (resolved_mic_target, initial_mic_channels) =
                match select_real_physical_mic_target(&config, &inputs_snapshot) {
                    Some((target_id, Some(info))) => {
                        eprintln!(
                            "[klipdeck-audio] selected physical mic source: '{}' (id='{}', {}ch, {}Hz)",
                            info.name, info.id, info.channels, info.sample_rate_hz
                        );
                        (Some(target_id), usize::from(info.channels.max(1)))
                    }
                    Some((target_id, None)) => {
                        eprintln!(
                            "[klipdeck-audio] selected configured physical mic target id='{target_id}'"
                        );
                        (Some(target_id), usize::from(INTERNAL_CHANNELS))
                    }
                    None => {
                        eprintln!(
                            "[klipdeck-audio] no non-virtual hardware mic found during pre-scan; relying on PipeWire default"
                        );
                        (None, usize::from(INTERNAL_CHANNELS))
                    }
                };

            let device_returned = Rc::new(Cell::new(false));
            let sync_done = Rc::new(Cell::new(false));
            let vmic_links = Rc::new(RefCell::new(VmicLinkState::default()));

            // Register the Registry listener BEFORE creating vmic_node / vmic_stream so
            // every node and port global for klipdeck_virtual_mic and
            // klipdeck-virtual-mic-feed is captured reliably for explicit link-factory wiring.
            let _reg_listener = registry.as_ref().map(|reg| {
                reg.add_listener_local()
                    .global({
                        let sync_done = Rc::clone(&sync_done);
                        let device_returned = Rc::clone(&device_returned);
                        let vmic_links = Rc::clone(&vmic_links);
                        let vmic_match_name = vmic_match_name.clone();
                        move |global| {
                            let Some(props) = global.props else {
                                return;
                            };

                            if global.type_ == ObjectType::Node {
                                if let Some(node_name) = props.get(*pw::keys::NODE_NAME) {
                                    if node_name == VIRTUAL_MIC_NODE_NAME {
                                        if let Ok(mut st) = vmic_links.try_borrow_mut() {
                                            st.vmic_node_id = Some(global.id);
                                        }
                                        eprintln!(
                                            "[klipdeck-audio] discovered node '{VIRTUAL_MIC_NODE_NAME}' id={}",
                                            global.id
                                        );
                                        return;
                                    }
                                    if node_name == VMIC_FEED_NODE_NAME {
                                        if let Ok(mut st) = vmic_links.try_borrow_mut() {
                                            st.feed_node_id = Some(global.id);
                                        }
                                        eprintln!(
                                            "[klipdeck-audio] discovered node '{VMIC_FEED_NODE_NAME}' id={}",
                                            global.id
                                        );
                                        return;
                                    }
                                    if node_name == vmic_match_name
                                        || node_name == MIC_CAPTURE_NODE_NAME
                                        || node_name == MONITOR_OUT_NODE_NAME
                                        || node_name == APP_CAPTURE_NODE_NAME
                                    {
                                        return;
                                    }
                                }
                                if sync_done.get() {
                                    if let Some(mc) = props.get(*pw::keys::MEDIA_CLASS) {
                                        if mc.starts_with("Audio/Source")
                                            || mc.starts_with("Audio/Sink")
                                            || mc == "Audio/Duplex"
                                        {
                                            device_returned.set(true);
                                        }
                                    }
                                }
                            } else if global.type_ == ObjectType::Port {
                                let Some(node_id) = props
                                    .get(*pw::keys::NODE_ID)
                                    .and_then(|s| s.parse::<u32>().ok())
                                else {
                                    return;
                                };
                                if let Ok(mut st) = vmic_links.try_borrow_mut() {
                                    let dir = props.get(*pw::keys::PORT_DIRECTION);
                                    let pname = props.get(*pw::keys::PORT_NAME);
                                    let ach = props.get(*pw::keys::AUDIO_CHANNEL);
                                    if let Some(slot) = classify_vmic_port(
                                        st.feed_node_id,
                                        st.vmic_node_id,
                                        node_id,
                                        dir,
                                        pname,
                                        ach,
                                    ) {
                                        match slot {
                                            VmicPortSlot::FeedFl => {
                                                st.feed_port_fl = Some(global.id);
                                            }
                                            VmicPortSlot::FeedFr => {
                                                st.feed_port_fr = Some(global.id);
                                            }
                                            VmicPortSlot::VmicFl => {
                                                st.vmic_port_fl = Some(global.id);
                                            }
                                            VmicPortSlot::VmicFr => {
                                                st.vmic_port_fr = Some(global.id);
                                            }
                                        }
                                        eprintln!(
                                            "[klipdeck-audio] discovered port {slot:?} node={node_id} port_id={} name={:?} dir={:?}",
                                            global.id, pname, dir
                                        );
                                    }
                                }
                            }
                        }
                    })
                    .global_remove({
                        let vmic_links = Rc::clone(&vmic_links);
                        move |id| {
                            if let Ok(mut st) = vmic_links.try_borrow_mut() {
                                st.handle_global_remove(id);
                            }
                        }
                    })
                    .register()
            });

            let (persistent_streams, mic_cons, vmic_prod) = match build_persistent_streams(
                &core,
                &config,
                resolved_mic_target.as_deref(),
                initial_mic_channels,
                clipper_tap,
                &silent_zero_detector,
            ) {
                Ok(v) => v,
                Err((err, returned_clipper)) => {
                    eprintln!("[klipdeck-audio] PipeWire persistent streams failed: {err}");
                    vmic_links.borrow_mut().destroy_all(&core);
                    drop(_reg_listener);
                    resources.mixer = Some(mixer);
                    resources.clipper_tap = returned_clipper;
                    if let Some(tx) = startup_tx_opt.take() {
                        let _ = tx.send(Err(err));
                        return resources;
                    }
                    run_offline_dummy_clock(
                        &mut resources,
                        &mut dummy_clock,
                        &watchdog,
                        &stop_flag,
                        Duration::from_millis(HOT_REBIND_RETRY_MS),
                    );
                    watchdog.begin_rebind();
                    continue;
                }
            };

            let mut monitor_stream = match build_monitor_stream(
                &core,
                &config,
                mixer,
                mic_cons,
                vmic_prod,
                &watchdog,
                &monitor_trim_bits,
            ) {
                Ok(mon) => {
                    watchdog.record_heartbeat();
                    eprintln!(
                        "[klipdeck-audio] PipeWire active: monitor='{MONITOR_OUT_NODE_NAME}' (AUTOCONNECT 48kHz F32LE FL/FR), vmic='{VIRTUAL_MIC_NODE_NAME}' (desc='{vmic_match_name}')"
                    );
                    if let Some(tx) = startup_tx_opt.take() {
                        let _ = tx.send(Ok(()));
                    }
                    Some(mon)
                }
                Err((err, ret_mixer, ret_mic, ret_vmic)) => {
                    eprintln!("[klipdeck-audio] PipeWire monitor stream failed: {err}");
                    vmic_links.borrow_mut().destroy_all(&core);
                    drop(_reg_listener);
                    let c_ret = persistent_streams.teardown(&core);
                    resources.mixer = ret_mixer;
                    resources.clipper_tap = c_ret;
                    drop(ret_mic);
                    drop(ret_vmic);
                    if let Some(tx) = startup_tx_opt.take() {
                        let _ = tx.send(Err(err));
                        return resources;
                    }
                    run_offline_dummy_clock(
                        &mut resources,
                        &mut dummy_clock,
                        &watchdog,
                        &stop_flag,
                        Duration::from_millis(HOT_REBIND_RETRY_MS),
                    );
                    watchdog.begin_rebind();
                    continue;
                }
            };

            let mut fallback_mixer: Option<Box<AudioMixer>> = None;
            let mut fallback_mic_cons: Option<HeapCons<f32>> = None;
            let mut fallback_vmic_prod: Option<HeapProd<f32>> = None;
            let core_failed = Rc::new(Cell::new(false));
            let mut rebind_deadline: Option<Instant> =
                Some(Instant::now() + Duration::from_millis(REBIND_GRACE_MS));
            let mut last_rebind_attempt = Instant::now();
            let mut next_dummy_tick = Instant::now();

            let initial_sync = core.sync(0).ok();

            let _core_listener = core
                .add_listener_local()
                .done({
                    let sync_done = Rc::clone(&sync_done);
                    move |id, seq| {
                        if id == PW_ID_CORE && Some(seq) == initial_sync {
                            sync_done.set(true);
                        }
                    }
                })
                .error({
                    let core_failed = Rc::clone(&core_failed);
                    move |id, _seq, res, msg| {
                        eprintln!("[klipdeck-audio] PipeWire core error (id={id}, res={res}): {msg}");
                        if id == PW_ID_CORE {
                            core_failed.set(true);
                        }
                    }
                })
                .register();

            let shutdown_msg = Rc::new(Cell::new(false));
            let attached_rx = pw_rx.attach(mainloop.loop_(), {
                let shutdown_msg = Rc::clone(&shutdown_msg);
                move |msg| match msg {
                    PwControlMsg::Shutdown => {
                        shutdown_msg.set(true);
                    }
                }
            });

            while !stop_flag.load(Ordering::Acquire) && !shutdown_msg.get() && !core_failed.get() {
                let timeout_ms = if watchdog.status() == WatchdogStatus::Active {
                    WATCHDOG_POLL_INTERVAL_MS
                } else {
                    10
                };
                let _ = mainloop
                    .loop_()
                    .iterate(Timeout::Finite(Duration::from_millis(timeout_ms)));

                if stop_flag.load(Ordering::Acquire) || shutdown_msg.get() || core_failed.get() {
                    break;
                }

                vmic_links.borrow_mut().try_create_links(&core);
                persistent_streams.drain_retired_resamplers();
                if let Some(ref mon) = monitor_stream {
                    mon.drain_retired_resamplers();
                }

                let now = Instant::now();
                let in_grace = rebind_deadline.map(|deadline| now < deadline).unwrap_or(false);
                let status = if in_grace && watchdog.status() == WatchdogStatus::Rebinding {
                    WatchdogStatus::Rebinding
                } else {
                    watchdog.evaluate()
                };

                match status {
                    WatchdogStatus::Active => {
                        if rebind_deadline.take().is_some() {
                            eprintln!("[klipdeck-audio] PipeWire callback heartbeat active (Watchdog=Active)");
                        }
                    }
                    WatchdogStatus::FallbackDummyClock => {
                        // Tear down ONLY the stalled monitor stream so Virtual Mic and Physical Mic
                        // stay alive in PipeWire without dropping Discord/OBS routing.
                        if let Some(stale_mon) = monitor_stream.take() {
                            eprintln!("[klipdeck-audio] PipeWire monitor stalled >500ms; keeping Virtual Mic alive via DummySilentClock fallback");
                            let (m, mc, vp) = stale_mon.teardown();
                            fallback_mixer = m;
                            fallback_mic_cons = mc;
                            fallback_vmic_prod = vp;
                            next_dummy_tick = now;
                        }

                        if now >= next_dummy_tick {
                            if let (Some(mixer), Some(mc), Some(vp)) = (
                                fallback_mixer.as_mut(),
                                fallback_mic_cons.as_mut(),
                                fallback_vmic_prod.as_mut(),
                            ) {
                                dummy_clock.step_10ms_live(mixer, mc, vp);
                            } else if let Some(mixer) = fallback_mixer.as_mut() {
                                dummy_clock.step_10ms(mixer);
                            }
                            next_dummy_tick = now + Duration::from_millis(10);
                        }

                        let should_retry = device_returned.take()
                            || now.duration_since(last_rebind_attempt)
                                >= Duration::from_millis(HOT_REBIND_RETRY_MS);

                        if should_retry {
                            last_rebind_attempt = now;
                            if let (Some(mixer), Some(mc), Some(vp)) = (
                                fallback_mixer.take(),
                                fallback_mic_cons.take(),
                                fallback_vmic_prod.take(),
                            ) {
                                watchdog.begin_rebind();
                                rebind_deadline =
                                    Some(now + Duration::from_millis(REBIND_GRACE_MS));

                                match build_monitor_stream(
                                    &core,
                                    &config,
                                    mixer,
                                    mc,
                                    vp,
                                    &watchdog,
                                    &monitor_trim_bits,
                                ) {
                                    Ok(rebound_mon) => {
                                        monitor_stream = Some(rebound_mon);
                                    }
                                    Err((_, m, mc_back, vp_back)) => {
                                        fallback_mixer = m;
                                        fallback_mic_cons = mc_back;
                                        fallback_vmic_prod = vp_back;
                                        let _ = watchdog.evaluate();
                                    }
                                }
                            }
                        }
                    }
                    WatchdogStatus::Rebinding => {
                        if !in_grace {
                            let _ = watchdog.evaluate();
                        }
                    }
                }
            }

            // Tear down explicit links, registry listener, monitor stream, and persistent streams cleanly before detaching pw_rx.
            vmic_links.borrow_mut().destroy_all(&core);
            drop(_reg_listener);
            drop(_core_listener);

            let m1 = if let Some(mon) = monitor_stream.take() {
                let (m, _mc, _vp) = mon.teardown();
                m
            } else {
                None
            };
            let c1 = persistent_streams.teardown(&core);
            let final_mixer = m1.or_else(|| fallback_mixer.take());
            let final_clipper = c1;

            pw_rx = attached_rx.deattach();

            exit_reason = if core_failed.get() && !stop_flag.load(Ordering::Acquire) {
                SessionExitReason::CoreError(final_mixer, final_clipper)
            } else {
                SessionExitReason::Shutdown(final_mixer, final_clipper)
            };
        }

        drop(core);
        drop(context);
        drop(mainloop);

        match exit_reason {
            SessionExitReason::Shutdown(m, c) => {
                resources.mixer = m;
                resources.clipper_tap = c;
                return resources;
            }
            SessionExitReason::CoreError(m, c) => {
                resources.mixer = m;
                resources.clipper_tap = c;
                let _ = watchdog.evaluate();
                run_offline_dummy_clock(
                    &mut resources,
                    &mut dummy_clock,
                    &watchdog,
                    &stop_flag,
                    Duration::from_millis(HOT_REBIND_RETRY_MS),
                );
                watchdog.begin_rebind();
            }
        }
    }
}

fn run_offline_dummy_clock(
    resources: &mut IdleAudioResources,
    dummy_clock: &mut DummySilentClock,
    watchdog: &CallbackWatchdog,
    stop_flag: &AtomicBool,
    duration: Duration,
) {
    let _ = watchdog.evaluate();
    let start = Instant::now();
    while start.elapsed() < duration && !stop_flag.load(Ordering::Acquire) {
        if let Some(mixer) = resources.mixer.as_mut() {
            dummy_clock.step_10ms(mixer);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipper::LiveClipper;
    use crate::mixer::{hash_id, MixerCommand, TriggerVoicePayload};
    use klipdeck_core::protocol::{PadBus, PlayMode};
    use std::f32::consts::PI;

    #[test]
    fn boundary_resampler_converts_bluetooth_hfp_16khz_mono_and_44_1khz_to_48khz_stereo() {
        // 16 kHz mono Bluetooth HFP -> 48 kHz stereo (exact 3x upsample)
        let mut hfp = BoundaryResampler::new(16_000, INTERNAL_SAMPLE_RATE_HZ, 1, 1.0)
            .expect("16kHz mono resampler");
        let frames_16k = 1600; // 100 ms
        let mono_16k: Vec<f32> = (0..frames_16k)
            .map(|i| (2.0 * PI * 440.0 * (i as f32 / 16_000.0)).sin() * 0.5)
            .collect();
        let mut out_48k = Vec::new();
        hfp.process_interleaved(&mono_16k, |chunk| out_48k.extend_from_slice(chunk));

        // 100 ms @ 48 kHz stereo = 4800 frames * 2 samples (minus chunk alignment remainder)
        let out_frames = out_48k.len() / 2;
        assert!(
            out_frames >= 4500 && out_frames <= 4900,
            "unexpected 16k->48k frame count: {out_frames}"
        );
        // Mono duplicated identically to FL & FR
        for lr in out_48k.chunks_exact(2) {
            assert!((lr[0] - lr[1]).abs() < 1e-6);
        }

        // 44.1 kHz stereo -> 48 kHz stereo
        let mut r441 = BoundaryResampler::new(44_100, INTERNAL_SAMPLE_RATE_HZ, 2, 1.05)
            .expect("44.1kHz stereo resampler");
        let in_441 = vec![0.25_f32; 4410 * 2];
        let mut out_441_to_48 = Vec::new();
        r441.process_interleaved(&in_441, |chunk| out_441_to_48.extend_from_slice(chunk));
        let out_441_frames = out_441_to_48.len() / 2;
        assert!(
            out_441_frames >= 4500 && out_441_frames <= 4900,
            "unexpected 44.1k->48k frame count: {out_441_frames}"
        );
    }

    #[test]
    fn dummy_silent_clock_keeps_mixer_voices_and_telemetry_alive_without_hardware() {
        let (mut mixer, mut ctrl) = AudioMixer::new_pair();
        mixer.set_denoiser_enabled(false);

        let header: Arc<[f32]> = Arc::from(vec![0.4_f32; 4800 * 2]);
        assert!(ctrl.cmd_tx
            .try_push(MixerCommand::TriggerVoice(TriggerVoicePayload {
                pad_hash: hash_id("pad_dummy"),
                choke_hash: None,
                bus: PadBus::Sfx,
                mode: PlayMode::OneShot,
                gain_linear: 1.0,
                header_interleaved: header,
                tail_consumer: None,
                tail_finished: None,
                loop_start_frame: None,
                loop_end_frame: None,
            }))
            .is_ok());

        let mut clock = DummySilentClock::new();
        clock.step_10ms(&mut mixer);
        assert_eq!(ctrl.telemetry.active_voices.load(Ordering::Acquire), 1);
        let sfx_peak = f32::from_bits(ctrl.telemetry.sfx_peak_l_bits.load(Ordering::Acquire));
        assert!(sfx_peak > 0.1, "expected active SFX telemetry in dummy clock");

        // Advance past 100 ms clip end -> voice retires cleanly.
        for _ in 0..12 {
            clock.step_10ms(&mut mixer);
        }
        assert_eq!(ctrl.telemetry.active_voices.load(Ordering::Acquire), 0);

        // Live fallback mode drives physical mic -> mixer -> virtual mic without dropping vmic.
        let (mut mic_prod, mut mic_cons) = HeapRb::<f32>::new(8192).split();
        let (vmic_prod, vmic_cons) = HeapRb::<f32>::new(8192).split();
        let mut vmic_prod = vmic_prod;
        let mic_tone = vec![0.25_f32; DUMMY_CLOCK_FRAMES_10MS * 2];
        for _ in 0..4 {
            mic_prod.push_slice(&mic_tone);
            clock.step_10ms_live(&mut mixer, &mut mic_cons, &mut vmic_prod);
        }
        assert!(
            vmic_cons.occupied_len() >= DUMMY_CLOCK_FRAMES_10MS * 2,
            "live dummy fallback must continue feeding Virtual Mic while Monitor Out is down"
        );
    }

    #[test]
    fn pipewire_pi_drift_controller_keeps_48k_ring_locked_under_crystal_mismatch() {
        let mut ctrl = PipeWireDriftController::new(TARGET_DRIFT_RING_FRAMES, 0.004);
        let mut resampler = BoundaryResampler::new(48_000, 48_000, 2, 1.005)
            .expect("adjustable 48k boundary resampler");

        let mut fill_frames = TARGET_DRIFT_RING_FRAMES as f64;
        let drift = 1.0004; // +400 ppm USB mic drift
        let block_frames = 128.0;
        let dt_sec = block_frames / 48_000.0;
        for _ in 0..6_000 {
            let rel = ctrl.update(fill_frames.round().max(0.0) as usize, dt_sec);
            let produced = block_frames * rel * drift;
            fill_frames = (fill_frames + produced - block_frames).clamp(0.0, 16_384.0);
        }
        assert!(
            (fill_frames - TARGET_DRIFT_RING_FRAMES as f64).abs() < 150.0,
            "PI drift failed to lock fill: {fill_frames}"
        );
        resampler.set_resample_ratio_relative(ctrl.current_rel_ratio());
        let mut out = Vec::new();
        let inp = vec![0.2_f32; 512 * 2];
        resampler.process_interleaved(&inp, |chunk| out.extend_from_slice(chunk));
        assert!(!out.is_empty());
    }

    #[test]
    fn silent_zero_detector_and_clipper_tap_integration_work_end_to_end() {
        let detector = SilentZeroDetector::new(SILENT_ZERO_FRAMES_THRESHOLD);
        let mut passthrough =
            BoundaryResampler::new(INTERNAL_SAMPLE_RATE_HZ, INTERNAL_SAMPLE_RATE_HZ, 2, 1.0)
                .expect("48k passthrough");
        let zero_block = vec![0.0_f32; 480 * 2];
        for _ in 0..50 {
            passthrough.process_interleaved(&zero_block, |s| detector.observe_stereo_block(s));
        }
        assert!(detector.is_detected());

        let (mut clipper, mut tap) = LiveClipper::with_lockfree_tap();
        let tone_8k: Vec<f32> = vec![0.3_f32; 800]; // 100 ms @ 8 kHz mono
        let mut r8k = BoundaryResampler::new(8_000, INTERNAL_SAMPLE_RATE_HZ, 1, 1.0).expect("8k");
        r8k.process_interleaved(&tone_8k, |s| tap.push_interleaved(s));
        assert!(clipper.drain_tap() > 0);
        assert!(clipper.buffered_frames() > 4000);
    }

    #[test]
    fn parse_metadata_default_node_name_handles_pipewire_json() {
        assert_eq!(
            parse_metadata_default_node_name(
                r#"{"name":"alsa_input.usb-Apple__Inc._EarPods_CFQ9XT361T-00.mono-fallback"}"#
            )
            .as_deref(),
            Some("alsa_input.usb-Apple__Inc._EarPods_CFQ9XT361T-00.mono-fallback")
        );
        assert_eq!(
            parse_metadata_default_node_name(r#"{"name": "klipdeck_virtual_mic"}"#).as_deref(),
            Some("klipdeck_virtual_mic")
        );
        assert_eq!(parse_metadata_default_node_name(r#"{"name":""}"#), None);
        assert_eq!(parse_metadata_default_node_name(""), None);
    }

    #[test]
    fn select_real_physical_mic_target_avoids_virtual_mic_and_picks_usb_mono_source() {
        let pci_mic = AudioDeviceInfo {
            id: "alsa_input.pci-0000_00_1f.3.analog-stereo".to_string(),
            name: "Built-in Audio Analog Stereo".to_string(),
            is_default: false,
            is_virtual: false,
            sample_rate_hz: 48_000,
            channels: 2,
        };
        let earpods_mic = AudioDeviceInfo {
            id: "alsa_input.usb-Apple__Inc._EarPods_CFQ9XT361T-00.mono-fallback".to_string(),
            name: "EarPods Mono".to_string(),
            is_default: true,
            is_virtual: false,
            sample_rate_hz: 48_000,
            channels: 1,
        };
        let vmic = AudioDeviceInfo {
            id: "klipdeck_virtual_mic".to_string(),
            name: "KlipDeck Virtual Mic".to_string(),
            is_default: false,
            is_virtual: true,
            sample_rate_hz: 48_000,
            channels: 2,
        };
        let monitor = AudioDeviceInfo {
            id: "alsa_output.pci.analog-stereo.monitor".to_string(),
            name: "Monitor of Built-in Audio Analog Stereo".to_string(),
            is_default: false,
            is_virtual: false,
            sample_rate_hz: 48_000,
            channels: 2,
        };

        // 1. Internal PCI listed before USB EarPods, but EarPods is the active PipeWire default.
        let inputs_default_usb = vec![
            pci_mic.clone(),
            vmic.clone(),
            monitor.clone(),
            earpods_mic.clone(),
        ];
        let cfg = AudioBackendConfig::default();
        let (target_id, info) =
            select_real_physical_mic_target(&cfg, &inputs_default_usb).expect("USB mic selected");
        assert_eq!(target_id, earpods_mic.id);
        assert_eq!(info.expect("device info").channels, 1);

        // 2. klipdeck_virtual_mic is system default; fallback ranks USB EarPods over internal PCI.
        let inputs_default_vmic = vec![
            AudioDeviceInfo {
                is_default: true,
                ..vmic.clone()
            },
            pci_mic.clone(),
            monitor.clone(),
            AudioDeviceInfo {
                is_default: false,
                ..earpods_mic.clone()
            },
        ];
        let (fallback_id, fallback_info) =
            select_real_physical_mic_target(&cfg, &inputs_default_vmic)
                .expect("USB fallback selected over PCI");
        assert_eq!(fallback_id, earpods_mic.id);
        assert_eq!(fallback_info.expect("device info").channels, 1);

        // 3. Explicitly pointing at klipdeck_virtual_mic is rejected to prevent self-capture loops.
        let cfg_self = AudioBackendConfig {
            input_device_id: Some("klipdeck_virtual_mic".to_string()),
            ..AudioBackendConfig::default()
        };
        let (self_fallback_id, _) =
            select_real_physical_mic_target(&cfg_self, &inputs_default_vmic)
                .expect("safe fallback selected");
        assert_eq!(self_fallback_id, earpods_mic.id);

        // 4. When internal PCI is genuinely the active system default, respect the user's choice.
        let inputs_default_pci = vec![
            AudioDeviceInfo {
                is_default: true,
                ..pci_mic.clone()
            },
            AudioDeviceInfo {
                is_default: false,
                ..earpods_mic.clone()
            },
        ];
        let (pci_id, _) =
            select_real_physical_mic_target(&cfg, &inputs_default_pci).expect("default PCI kept");
        assert_eq!(pci_id, pci_mic.id);
    }

    #[test]
    fn classify_vmic_port_matches_feed_outputs_and_adapter_inputs_strictly() {
        assert_eq!(
            classify_vmic_port(Some(10), Some(20), 10, Some("out"), Some("output_FL"), Some("FL")),
            Some(VmicPortSlot::FeedFl)
        );
        assert_eq!(
            classify_vmic_port(Some(10), Some(20), 10, Some("out"), Some("output_FR"), Some("FR")),
            Some(VmicPortSlot::FeedFr)
        );
        assert_eq!(
            classify_vmic_port(Some(10), Some(20), 20, Some("in"), Some("input_FL"), Some("FL")),
            Some(VmicPortSlot::VmicFl)
        );
        assert_eq!(
            classify_vmic_port(Some(10), Some(20), 20, Some("in"), Some("input_FR"), Some("FR")),
            Some(VmicPortSlot::VmicFr)
        );
        // Reject wrong direction (never match monitor/capture ports).
        assert_eq!(
            classify_vmic_port(Some(10), Some(20), 20, Some("out"), Some("capture_FL"), Some("FL")),
            None
        );
        assert_eq!(
            classify_vmic_port(Some(10), Some(20), 10, Some("in"), Some("input_FL"), Some("FL")),
            None
        );
    }

    #[test]
    fn mono_48khz_mic_resampler_duplicates_to_stereo_and_clears_silent_zero_detector() {
        let detector = SilentZeroDetector::new(SILENT_ZERO_FRAMES_THRESHOLD);
        let mut mono_resampler =
            BoundaryResampler::new(INTERNAL_SAMPLE_RATE_HZ, INTERNAL_SAMPLE_RATE_HZ, 1, 1.05)
                .expect("48k mono resampler");

        let silence = vec![0.0_f32; 480];
        for _ in 0..60 {
            mono_resampler.process_interleaved(&silence, |s| detector.observe_stereo_block(s));
        }
        assert!(detector.is_detected());

        let mut captured = Vec::new();
        let active_mono = vec![0.25_f32; 480];
        mono_resampler.process_interleaved(&active_mono, |s| {
            detector.observe_stereo_block(s);
            captured.extend_from_slice(s);
        });
        assert!(!detector.is_detected());
        assert!(!captured.is_empty());
        assert!(captured.chunks_exact(2).all(|pair| (pair[0] - pair[1]).abs() < 1e-4));
        assert!(captured.iter().any(|&v| v.abs() > 0.05));
    }
}
