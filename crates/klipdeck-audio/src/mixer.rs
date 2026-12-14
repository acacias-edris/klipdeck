//! Lock-free 48 kHz stereo DSP mixer graph:
//! - Lock-free `ringbuf 0.6.0` command receiver
//! - 3 buses (Bus 1: Mic via `denoise.rs` + Speech Envelope Detector; Bus 2: Ambience/Loops w/ choke groups; Bus 3: up to 16 SFX voices)
//! - Exponential per-sample parameter smoothing
//! - 5 ms de-click fade-out (240 samples @ 48 kHz) on `PanicStopAll`, choke cut-offs, `StopPad`, and `ReleasePad`
//! - Sidechain auto-ducking (-10 dB)
//! - Dual output mix (Virtual Mic Out + Local Monitor Out with self-mic muted by default)
//! - `-1.0 dBTP` brickwall limiter

use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use klipdeck_core::protocol::{BusId, PadBus, PlayMode};
use ringbuf::traits::*;
use ringbuf::{HeapCons, HeapProd, HeapRb};

use crate::denoise::VocalDenoiser;

pub const MAX_SFX_VOICES: usize = 16;
pub const MAX_AMBIENCE_VOICES: usize = 4;
pub const MAX_TOTAL_VOICES: usize = MAX_SFX_VOICES + MAX_AMBIENCE_VOICES;

/// 5 ms de-click fade at 48 kHz = 240 samples.
pub const DECLICK_FADE_SAMPLES: usize = 240;

/// -1.0 dBTP brickwall ceiling: 10^(-1.0 / 20.0) = 0.89125094.
pub const BRICKWALL_CEILING_LINEAR: f32 = 0.891_250_94;

/// Default sidechain ducking attenuation (-10.0 dB).
pub const DEFAULT_DUCKING_DB: f32 = -10.0;

const MIC_CHUNK_FRAMES: usize = 4096;

#[inline]
pub fn db_to_linear(db: f32) -> f32 {
    if db <= -90.0 {
        0.0
    } else {
        10.0_f32.powf(db / 20.0)
    }
}

#[inline]
pub fn linear_to_db(lin: f32) -> f32 {
    if lin <= 1e-6 {
        -120.0
    } else {
        20.0 * lin.log10()
    }
}

/// Deterministic 64-bit FNV-1a ID hash so real-time audio never allocates or compares heap `String`s.
#[inline]
pub fn hash_id(id: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in id.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[inline]
fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample
    } else {
        0.0
    }
}

#[inline]
fn brickwall_limit(sample: f32) -> f32 {
    sanitize_sample(sample).clamp(-BRICKWALL_CEILING_LINEAR, BRICKWALL_CEILING_LINEAR)
}

pub struct TriggerVoicePayload {
    pub pad_hash: u64,
    pub choke_hash: Option<u64>,
    pub bus: PadBus,
    pub mode: PlayMode,
    pub gain_linear: f32,
    pub header_interleaved: Arc<[f32]>,
    pub tail_consumer: Option<HeapCons<f32>>,
    pub loop_start_frame: Option<usize>,
    pub loop_end_frame: Option<usize>,
}

pub enum MixerCommand {
    TriggerVoice(TriggerVoicePayload),
    ReleasePad { pad_hash: u64 },
    StopPad { pad_hash: u64 },
    PanicStopAll,
    SetBusGain { bus: BusId, gain_db: f32, muted: bool },
    SetAutoDucking { enabled: bool, attenuation_db: f32 },
    SetMonitorSelfMicMuted { muted: bool },
    /// Plays a short, soft confirmation tone strictly to Local Monitor Out (never Virtual Mic).
    PlayMonitorChime { ascending: bool },
}

pub struct RetiredVoiceResources {
    pub header: Option<Arc<[f32]>>,
    pub tail_consumer: Option<HeapCons<f32>>,
}

/// Lock-free atomic telemetry exported from the audio thread at ~20 Hz to UI/WS broadcasters.
pub struct MixerTelemetry {
    pub mic_peak_l_bits: AtomicU32,
    pub mic_peak_r_bits: AtomicU32,
    pub ambience_peak_l_bits: AtomicU32,
    pub ambience_peak_r_bits: AtomicU32,
    pub sfx_peak_l_bits: AtomicU32,
    pub sfx_peak_r_bits: AtomicU32,
    pub monitor_peak_l_bits: AtomicU32,
    pub monitor_peak_r_bits: AtomicU32,
    pub ducking_active: AtomicBool,
    pub active_voices: AtomicU32,
}

impl MixerTelemetry {
    pub fn new() -> Self {
        let zero = 0.0_f32.to_bits();
        Self {
            mic_peak_l_bits: AtomicU32::new(zero),
            mic_peak_r_bits: AtomicU32::new(zero),
            ambience_peak_l_bits: AtomicU32::new(zero),
            ambience_peak_r_bits: AtomicU32::new(zero),
            sfx_peak_l_bits: AtomicU32::new(zero),
            sfx_peak_r_bits: AtomicU32::new(zero),
            monitor_peak_l_bits: AtomicU32::new(zero),
            monitor_peak_r_bits: AtomicU32::new(zero),
            ducking_active: AtomicBool::new(false),
            active_voices: AtomicU32::new(0),
        }
    }
}

impl Default for MixerTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

struct SmoothedParam {
    current: f32,
    target: f32,
    coeff: f32,
}

impl SmoothedParam {
    fn new(initial: f32, time_ms: f32) -> Self {
        let samples = (crate::INTERNAL_SAMPLE_RATE_HZ as f32) * (time_ms * 0.001);
        let coeff = if samples <= 1.0 {
            1.0
        } else {
            1.0 - (-1.0 / samples).exp()
        };
        Self {
            current: initial,
            target: initial,
            coeff,
        }
    }

    #[inline]
    fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    #[inline]
    fn next_sample(&mut self) -> f32 {
        self.current += self.coeff * (self.target - self.current);
        self.current
    }
}

struct VoiceSlot {
    active: bool,
    pad_hash: u64,
    choke_hash: Option<u64>,
    bus: PadBus,
    mode: PlayMode,
    gain: SmoothedParam,
    header_interleaved: Option<Arc<[f32]>>,
    tail_consumer: Option<HeapCons<f32>>,
    header_cursor: usize,
    total_frames_played: usize,
    loop_start_frame: Option<usize>,
    loop_end_frame: Option<usize>,
    fading_out: bool,
    fade_samples_remaining: usize,
    fade_start_gain: f32,
}

impl VoiceSlot {
    fn empty() -> Self {
        Self {
            active: false,
            pad_hash: 0,
            choke_hash: None,
            bus: PadBus::Sfx,
            mode: PlayMode::OneShot,
            gain: SmoothedParam::new(1.0, 5.0),
            header_interleaved: None,
            tail_consumer: None,
            header_cursor: 0,
            total_frames_played: 0,
            loop_start_frame: None,
            loop_end_frame: None,
            fading_out: false,
            fade_samples_remaining: 0,
            fade_start_gain: 1.0,
        }
    }

    #[inline]
    fn start_declick_fade(&mut self) {
        if self.active && !self.fading_out {
            self.fading_out = true;
            self.fade_samples_remaining = DECLICK_FADE_SAMPLES;
            self.fade_start_gain = 1.0;
        }
    }

    #[inline]
    fn next_stereo_frame(&mut self) -> Option<(f32, f32)> {
        if !self.active {
            return None;
        }

        let Some(header) = self.header_interleaved.as_ref() else {
            self.active = false;
            return None;
        };

        // Handle loop wrap when playing from RAM header (or bounded loop window).
        if self.mode == PlayMode::Loop {
            if let Some(end_frame) = self.loop_end_frame {
                if self.total_frames_played >= end_frame && end_frame * 2 <= header.len() {
                    let start = self.loop_start_frame.unwrap_or(0).min(end_frame);
                    self.header_cursor = start * 2;
                    self.total_frames_played = start;
                }
            }
        }

        let (l, r) = if self.header_cursor + 1 < header.len() {
            let l = header.get(self.header_cursor).copied().unwrap_or(0.0);
            let r = header.get(self.header_cursor + 1).copied().unwrap_or(0.0);
            self.header_cursor += 2;
            self.total_frames_played += 1;
            (l, r)
        } else if let Some(tail) = self.tail_consumer.as_mut() {
            if tail.occupied_len() >= 2 {
                let l = tail.try_pop().unwrap_or(0.0);
                let r = tail.try_pop().unwrap_or(0.0);
                self.total_frames_played += 1;
                (l, r)
            } else if self.mode == PlayMode::Loop {
                let start = self.loop_start_frame.unwrap_or(0);
                let start_idx = start.saturating_mul(2);
                if start_idx + 1 < header.len() {
                    self.header_cursor = start_idx + 2;
                    self.total_frames_played = start + 1;
                    (
                        header.get(start_idx).copied().unwrap_or(0.0),
                        header.get(start_idx + 1).copied().unwrap_or(0.0),
                    )
                } else {
                    self.active = false;
                    return None;
                }
            } else {
                self.active = false;
                return None;
            }
        } else if self.mode == PlayMode::Loop && header.len() >= 2 {
            let start = self.loop_start_frame.unwrap_or(0);
            let start_idx = if start * 2 + 1 < header.len() {
                start * 2
            } else {
                0
            };
            let l = header.get(start_idx).copied().unwrap_or(0.0);
            let r = header.get(start_idx + 1).copied().unwrap_or(0.0);
            self.header_cursor = start_idx + 2;
            self.total_frames_played = start + 1;
            (l, r)
        } else {
            self.active = false;
            return None;
        };

        let g = self.gain.next_sample();
        let fade = if self.fading_out {
            if self.fade_samples_remaining == 0 {
                self.active = false;
                return None;
            }
            let elapsed = DECLICK_FADE_SAMPLES - self.fade_samples_remaining;
            let progress = (elapsed as f32) / (DECLICK_FADE_SAMPLES as f32);
            let env = 0.5 * (1.0 + (PI * progress).cos()) * self.fade_start_gain;
            self.fade_samples_remaining -= 1;
            if self.fade_samples_remaining == 0 {
                self.active = false;
            }
            env
        } else {
            1.0
        };

        Some((sanitize_sample(l * g * fade), sanitize_sample(r * g * fade)))
    }
}

/// Real-time 48 kHz stereo DSP mixer running strictly without locks, allocations, or panics.
pub struct AudioMixer {
    cmd_rx: HeapCons<MixerCommand>,
    retired_tx: HeapProd<RetiredVoiceResources>,
    telemetry: Arc<MixerTelemetry>,
    denoiser: VocalDenoiser,
    voices: [VoiceSlot; MAX_TOTAL_VOICES],
    mic_gain: SmoothedParam,
    ambience_gain: SmoothedParam,
    sfx_gain: SmoothedParam,
    monitor_gain: SmoothedParam,
    mic_mute_gain: SmoothedParam,
    ambience_mute_gain: SmoothedParam,
    sfx_mute_gain: SmoothedParam,
    monitor_mute_gain: SmoothedParam,
    duck_gain: SmoothedParam,
    mic_muted: bool,
    ambience_muted: bool,
    sfx_muted: bool,
    monitor_muted: bool,
    monitor_self_mic_muted: bool,
    auto_ducking_enabled: bool,
    ducking_attenuation_linear: f32,
    speech_envelope: f32,
    speech_hold_samples: usize,
    speech_attack_coeff: f32,
    speech_release_coeff: f32,
    chime_active: bool,
    chime_ascending: bool,
    chime_frame_idx: usize,
    mic_mono_in: [f32; MIC_CHUNK_FRAMES],
    mic_mono_out: [f32; MIC_CHUNK_FRAMES],
}

pub struct MixerControl {
    pub cmd_tx: HeapProd<MixerCommand>,
    pub retired_rx: HeapCons<RetiredVoiceResources>,
    pub telemetry: Arc<MixerTelemetry>,
}

impl AudioMixer {
    pub fn new_pair() -> (Self, MixerControl) {
        let sr = crate::INTERNAL_SAMPLE_RATE_HZ as f32;
        let cmd_rb = HeapRb::<MixerCommand>::new(256);
        let (cmd_tx, cmd_rx) = cmd_rb.split();
        let ret_rb = HeapRb::<RetiredVoiceResources>::new(256);
        let (retired_tx, retired_rx) = ret_rb.split();
        let telemetry = Arc::new(MixerTelemetry::new());

        let mixer = Self {
            cmd_rx,
            retired_tx,
            telemetry: Arc::clone(&telemetry),
            denoiser: VocalDenoiser::new(),
            voices: std::array::from_fn(|_| VoiceSlot::empty()),
            mic_gain: SmoothedParam::new(1.0, 10.0),
            ambience_gain: SmoothedParam::new(1.0, 10.0),
            sfx_gain: SmoothedParam::new(1.0, 10.0),
            monitor_gain: SmoothedParam::new(1.0, 10.0),
            mic_mute_gain: SmoothedParam::new(1.0, 1.0),
            ambience_mute_gain: SmoothedParam::new(1.0, 1.0),
            sfx_mute_gain: SmoothedParam::new(1.0, 1.0),
            monitor_mute_gain: SmoothedParam::new(1.0, 1.0),
            duck_gain: SmoothedParam::new(1.0, 25.0),
            mic_muted: false,
            ambience_muted: false,
            sfx_muted: false,
            monitor_muted: false,
            monitor_self_mic_muted: true, // Never cause speech-jammer feedback by default!
            auto_ducking_enabled: true,
            ducking_attenuation_linear: db_to_linear(DEFAULT_DUCKING_DB),
            speech_envelope: 0.0,
            speech_hold_samples: 0,
            speech_attack_coeff: 1.0 - (-1.0 / (sr * 0.005)).exp(),
            speech_release_coeff: 1.0 - (-1.0 / (sr * 0.120)).exp(),
            chime_active: false,
            chime_ascending: true,
            chime_frame_idx: 0,
            mic_mono_in: [0.0; MIC_CHUNK_FRAMES],
            mic_mono_out: [0.0; MIC_CHUNK_FRAMES],
        };

        let control = MixerControl {
            cmd_tx,
            retired_rx,
            telemetry,
        };
        (mixer, control)
    }

    #[inline]
    fn next_monitor_chime_sample(&mut self) -> f32 {
        if !self.chime_active {
            return 0.0;
        }
        const TOTAL_CHIME_FRAMES: usize = 6720; // 140 ms @ 48 kHz
        const HALF_CHIME_FRAMES: usize = TOTAL_CHIME_FRAMES / 2;
        const ATTACK_FRAMES: usize = 384; // 8 ms
        const RELEASE_FRAMES: usize = 576; // 12 ms
        const CHIME_PEAK_AMP: f32 = 0.10;

        let idx = self.chime_frame_idx;
        if idx >= TOTAL_CHIME_FRAMES {
            self.chime_active = false;
            self.chime_frame_idx = 0;
            return 0.0;
        }

        let (freq_hz, local_idx) = if idx < HALF_CHIME_FRAMES {
            let f = if self.chime_ascending { 587.33_f32 } else { 880.0_f32 };
            (f, idx)
        } else {
            let f = if self.chime_ascending { 880.0_f32 } else { 587.33_f32 };
            (f, idx - HALF_CHIME_FRAMES)
        };

        let attack = if local_idx < ATTACK_FRAMES {
            let p = local_idx as f32 / ATTACK_FRAMES as f32;
            0.5 * (1.0 - (PI * p).cos())
        } else {
            1.0
        };
        let release_start = HALF_CHIME_FRAMES - RELEASE_FRAMES;
        let release = if local_idx >= release_start {
            let rem = HALF_CHIME_FRAMES - local_idx;
            let p = rem as f32 / RELEASE_FRAMES as f32;
            0.5 * (1.0 - (PI * p).cos())
        } else {
            1.0
        };

        let t = local_idx as f32 / crate::INTERNAL_SAMPLE_RATE_HZ as f32;
        let sample = sanitize_sample((2.0 * PI * freq_hz * t).sin() * CHIME_PEAK_AMP * attack * release);
        self.chime_frame_idx = idx + 1;
        if self.chime_frame_idx >= TOTAL_CHIME_FRAMES {
            self.chime_active = false;
            self.chime_frame_idx = 0;
        }
        sample
    }

    pub fn set_denoiser_enabled(&mut self, enabled: bool) {
        self.denoiser.set_enabled(enabled);
    }

    #[inline]
    fn retire_slot(&mut self, idx: usize) {
        if let Some(slot) = self.voices.get_mut(idx) {
            if slot.header_interleaved.is_some() || slot.tail_consumer.is_some() {
                let res = RetiredVoiceResources {
                    header: slot.header_interleaved.take(),
                    tail_consumer: slot.tail_consumer.take(),
                };
                let _ = self.retired_tx.try_push(res);
            }
            slot.active = false;
            slot.fading_out = false;
            slot.fade_samples_remaining = 0;
        }
    }

    fn allocate_voice_slot(&mut self, bus: PadBus) -> usize {
        let (start, end) = match bus {
            PadBus::Sfx => (0, MAX_SFX_VOICES),
            PadBus::Ambience => (MAX_SFX_VOICES, MAX_TOTAL_VOICES),
        };

        // 1. Prefer an inactive empty slot.
        for idx in start..end {
            if let Some(slot) = self.voices.get(idx) {
                if !slot.active {
                    self.retire_slot(idx);
                    return idx;
                }
            }
        }

        // 2. Steal a slot currently fading out.
        for idx in start..end {
            if let Some(slot) = self.voices.get(idx) {
                if slot.fading_out {
                    self.retire_slot(idx);
                    return idx;
                }
            }
        }

        // 3. Fallback: steal the oldest voice in that bus range.
        let mut oldest_idx = start;
        let mut max_played = 0usize;
        for idx in start..end {
            if let Some(slot) = self.voices.get(idx) {
                if slot.total_frames_played >= max_played {
                    max_played = slot.total_frames_played;
                    oldest_idx = idx;
                }
            }
        }
        self.retire_slot(oldest_idx);
        oldest_idx
    }

    fn handle_trigger(&mut self, payload: TriggerVoicePayload) {
        // Handle choke group cut-offs with 5 ms de-click fade.
        if let Some(choke) = payload.choke_hash {
            for slot in &mut self.voices {
                if slot.active && slot.choke_hash == Some(choke) {
                    slot.start_declick_fade();
                }
            }
        }

        // Handle Toggle / Restart / Loop per-pad semantics.
        match payload.mode {
            PlayMode::Toggle => {
                let mut turned_off = false;
                for slot in &mut self.voices {
                    if slot.active && !slot.fading_out && slot.pad_hash == payload.pad_hash {
                        slot.start_declick_fade();
                        turned_off = true;
                    }
                }
                if turned_off {
                    let _ = self.retired_tx.try_push(RetiredVoiceResources {
                        header: Some(payload.header_interleaved),
                        tail_consumer: payload.tail_consumer,
                    });
                    return;
                }
            }
            PlayMode::Restart | PlayMode::Loop => {
                for slot in &mut self.voices {
                    if slot.active && !slot.fading_out && slot.pad_hash == payload.pad_hash {
                        slot.start_declick_fade();
                    }
                }
            }
            PlayMode::OneShot | PlayMode::Hold => {}
        }

        let slot_idx = self.allocate_voice_slot(payload.bus);
        if let Some(slot) = self.voices.get_mut(slot_idx) {
            slot.active = true;
            slot.pad_hash = payload.pad_hash;
            slot.choke_hash = payload.choke_hash;
            slot.bus = payload.bus;
            slot.mode = payload.mode;
            slot.gain = SmoothedParam::new(payload.gain_linear, 5.0);
            slot.header_interleaved = Some(payload.header_interleaved);
            slot.tail_consumer = payload.tail_consumer;
            slot.header_cursor = 0;
            slot.total_frames_played = 0;
            slot.loop_start_frame = payload.loop_start_frame;
            slot.loop_end_frame = payload.loop_end_frame;
            slot.fading_out = false;
            slot.fade_samples_remaining = 0;
            slot.fade_start_gain = 1.0;
        }
    }

    fn drain_commands(&mut self) {
        while let Some(cmd) = self.cmd_rx.try_pop() {
            match cmd {
                MixerCommand::TriggerVoice(payload) => self.handle_trigger(payload),
                MixerCommand::ReleasePad { pad_hash } => {
                    for slot in &mut self.voices {
                        if slot.active
                            && slot.pad_hash == pad_hash
                            && slot.mode == PlayMode::Hold
                        {
                            slot.start_declick_fade();
                        }
                    }
                }
                MixerCommand::StopPad { pad_hash } => {
                    for slot in &mut self.voices {
                        if slot.active && slot.pad_hash == pad_hash {
                            slot.start_declick_fade();
                        }
                    }
                }
                MixerCommand::PanicStopAll => {
                    for slot in &mut self.voices {
                        if slot.active {
                            slot.start_declick_fade();
                        }
                    }
                }
                MixerCommand::SetBusGain {
                    bus,
                    gain_db,
                    muted,
                } => {
                    let lin = db_to_linear(gain_db);
                    let mute_lin = if muted { 0.0 } else { 1.0 };
                    match bus {
                        BusId::Mic => {
                            self.mic_gain.set_target(lin);
                            self.mic_muted = muted;
                            self.mic_mute_gain.set_target(mute_lin);
                        }
                        BusId::Ambience => {
                            self.ambience_gain.set_target(lin);
                            self.ambience_muted = muted;
                            self.ambience_mute_gain.set_target(mute_lin);
                        }
                        BusId::Sfx => {
                            self.sfx_gain.set_target(lin);
                            self.sfx_muted = muted;
                            self.sfx_mute_gain.set_target(mute_lin);
                        }
                        BusId::Monitor => {
                            self.monitor_gain.set_target(lin);
                            self.monitor_muted = muted;
                            self.monitor_mute_gain.set_target(mute_lin);
                        }
                    }
                }
                MixerCommand::SetAutoDucking {
                    enabled,
                    attenuation_db,
                } => {
                    self.auto_ducking_enabled = enabled;
                    self.ducking_attenuation_linear = db_to_linear(attenuation_db);
                }
                MixerCommand::SetMonitorSelfMicMuted { muted } => {
                    self.monitor_self_mic_muted = muted;
                }
                MixerCommand::PlayMonitorChime { ascending } => {
                    self.chime_active = true;
                    self.chime_ascending = ascending;
                    self.chime_frame_idx = 0;
                }
            }
        }
    }

    /// Processes a block of 48 kHz stereo frames with zero allocations, zero locks, and zero panics.
    pub fn process_block(
        &mut self,
        mic_in_interleaved: &[f32],
        virtual_mic_out: &mut [f32],
        local_monitor_out: &mut [f32],
    ) {
        self.drain_commands();

        let total_frames = (mic_in_interleaved.len() / 2)
            .min(virtual_mic_out.len() / 2)
            .min(local_monitor_out.len() / 2);

        let mut mic_peak = 0.0_f32;
        let mut amb_peak_l = 0.0_f32;
        let mut amb_peak_r = 0.0_f32;
        let mut sfx_peak_l = 0.0_f32;
        let mut sfx_peak_r = 0.0_f32;
        let mut mon_peak_l = 0.0_f32;
        let mut mon_peak_r = 0.0_f32;
        let mut duck_was_active = false;

        let mut frame_offset = 0usize;
        while frame_offset < total_frames {
            let chunk_frames = (total_frames - frame_offset).min(MIC_CHUNK_FRAMES);

            // Downmix mic input chunk to mono in pre-allocated buffer.
            for f in 0..chunk_frames {
                let idx = (frame_offset + f) * 2;
                let l = mic_in_interleaved.get(idx).copied().unwrap_or(0.0);
                let r = mic_in_interleaved.get(idx + 1).copied().unwrap_or(0.0);
                if let Some(dst) = self.mic_mono_in.get_mut(f) {
                    *dst = 0.5 * (l + r);
                }
            }

            if let (Some(in_slice), Some(out_slice)) = (
                self.mic_mono_in.get(..chunk_frames),
                self.mic_mono_out.get_mut(..chunk_frames),
            ) {
                self.denoiser.process_block(in_slice, out_slice);
            }

            for f in 0..chunk_frames {
                let raw_mic = sanitize_sample(self.mic_mono_out.get(f).copied().unwrap_or(0.0));
                let mic_g = self.mic_gain.next_sample();
                let mic_mute_g = self.mic_mute_gain.next_sample();
                let mic_s = sanitize_sample(raw_mic * mic_g * mic_mute_g);
                mic_peak = mic_peak.max(mic_s.abs());

                // Speech Envelope Detector -> Sidechain Auto-Ducking (-10 dB).
                let abs_mic = mic_s.abs();
                let env_coeff = if abs_mic > self.speech_envelope {
                    self.speech_attack_coeff
                } else {
                    self.speech_release_coeff
                };
                self.speech_envelope += env_coeff * (abs_mic - self.speech_envelope);

                if self.speech_envelope > 0.015 {
                    self.speech_hold_samples = 4800; // 100 ms hang time
                } else if self.speech_hold_samples > 0 {
                    self.speech_hold_samples -= 1;
                }

                let speech_active = self.speech_hold_samples > 0;
                let duck_target = if self.auto_ducking_enabled && speech_active {
                    duck_was_active = true;
                    self.ducking_attenuation_linear
                } else {
                    1.0
                };
                self.duck_gain.set_target(duck_target);
                let duck_g = self.duck_gain.next_sample();

                let mut amb_l = 0.0_f32;
                let mut amb_r = 0.0_f32;
                let mut sfx_l = 0.0_f32;
                let mut sfx_r = 0.0_f32;

                for slot_idx in 0..MAX_TOTAL_VOICES {
                    let bus = match self.voices.get(slot_idx) {
                        Some(s) if s.active => s.bus,
                        _ => continue,
                    };
                    let frame = match self.voices.get_mut(slot_idx) {
                        Some(s) => s.next_stereo_frame(),
                        None => None,
                    };
                    if let Some((vl, vr)) = frame {
                        match bus {
                            PadBus::Ambience => {
                                amb_l += vl;
                                amb_r += vr;
                            }
                            PadBus::Sfx => {
                                sfx_l += vl;
                                sfx_r += vr;
                            }
                        }
                    } else {
                        self.retire_slot(slot_idx);
                    }
                }

                let amb_g = self.ambience_gain.next_sample();
                let amb_mute_g = self.ambience_mute_gain.next_sample();
                let sfx_g = self.sfx_gain.next_sample();
                let sfx_mute_g = self.sfx_mute_gain.next_sample();
                let mon_g = self.monitor_gain.next_sample();
                let mon_mute_g = self.monitor_mute_gain.next_sample();

                amb_l = sanitize_sample(amb_l * amb_g * duck_g * amb_mute_g);
                amb_r = sanitize_sample(amb_r * amb_g * duck_g * amb_mute_g);

                sfx_l = sanitize_sample(sfx_l * sfx_g * sfx_mute_g);
                sfx_r = sanitize_sample(sfx_r * sfx_g * sfx_mute_g);

                amb_peak_l = amb_peak_l.max(amb_l.abs());
                amb_peak_r = amb_peak_r.max(amb_r.abs());
                sfx_peak_l = sfx_peak_l.max(sfx_l.abs());
                sfx_peak_r = sfx_peak_r.max(sfx_r.abs());

                let vmic_l = brickwall_limit(mic_s + amb_l + sfx_l);
                let vmic_r = brickwall_limit(mic_s + amb_r + sfx_r);

                let chime_s = self.next_monitor_chime_sample();
                let mon_mic = if self.monitor_self_mic_muted {
                    0.0
                } else {
                    mic_s
                };
                let (mon_l, mon_r) = (
                    brickwall_limit((mon_mic + amb_l + sfx_l + chime_s) * mon_g * mon_mute_g),
                    brickwall_limit((mon_mic + amb_r + sfx_r + chime_s) * mon_g * mon_mute_g),
                );

                mon_peak_l = mon_peak_l.max(mon_l.abs());
                mon_peak_r = mon_peak_r.max(mon_r.abs());

                let out_idx = (frame_offset + f) * 2;
                if let Some([vl, vr]) = virtual_mic_out.get_mut(out_idx..out_idx + 2) {
                    *vl = vmic_l;
                    *vr = vmic_r;
                }
                if let Some([ml, mr]) = local_monitor_out.get_mut(out_idx..out_idx + 2) {
                    *ml = mon_l;
                    *mr = mon_r;
                }
            }

            frame_offset += chunk_frames;
        }

        let active_count = self.voices.iter().filter(|v| v.active).count() as u32;
        self.telemetry
            .mic_peak_l_bits
            .store(mic_peak.to_bits(), Ordering::Release);
        self.telemetry
            .mic_peak_r_bits
            .store(mic_peak.to_bits(), Ordering::Release);
        self.telemetry
            .ambience_peak_l_bits
            .store(amb_peak_l.to_bits(), Ordering::Release);
        self.telemetry
            .ambience_peak_r_bits
            .store(amb_peak_r.to_bits(), Ordering::Release);
        self.telemetry
            .sfx_peak_l_bits
            .store(sfx_peak_l.to_bits(), Ordering::Release);
        self.telemetry
            .sfx_peak_r_bits
            .store(sfx_peak_r.to_bits(), Ordering::Release);
        self.telemetry
            .monitor_peak_l_bits
            .store(mon_peak_l.to_bits(), Ordering::Release);
        self.telemetry
            .monitor_peak_r_bits
            .store(mon_peak_r.to_bits(), Ordering::Release);
        self.telemetry
            .ducking_active
            .store(duck_was_active, Ordering::Release);
        self.telemetry
            .active_voices
            .store(active_count, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    fn sine_stereo(frames: usize, freq_hz: f32, amp: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = (2.0 * PI * freq_hz * (i as f32 / 48_000.0)).sin() * amp;
            out.push(s);
            out.push(s);
        }
        out
    }

    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    #[test]
    fn auto_ducking_reduces_ambience_rms_when_mic_speech_injected() {
        let (mut mixer, mut ctrl) = AudioMixer::new_pair();
        mixer.set_denoiser_enabled(false); // Isolate sidechain envelope + ducking deterministically.
        ctrl.cmd_tx
            .try_push(MixerCommand::SetAutoDucking {
                enabled: true,
                attenuation_db: -10.0,
            })
            .ok();

        let amb_header: Arc<[f32]> = Arc::from(sine_stereo(48_000, 220.0, 0.5));
        ctrl.cmd_tx
            .try_push(MixerCommand::TriggerVoice(TriggerVoicePayload {
                pad_hash: hash_id("amb-1"),
                choke_hash: None,
                bus: PadBus::Ambience,
                mode: PlayMode::Loop,
                gain_linear: 1.0,
                header_interleaved: amb_header,
                tail_consumer: None,
                loop_start_frame: None,
                loop_end_frame: None,
            }))
            .ok();

        let frames = 480;
        let silent_mic = vec![0.0_f32; frames * 2];
        let mut vmic = vec![0.0_f32; frames * 2];
        let mut mon = vec![0.0_f32; frames * 2];

        // Warm up ambience without mic speech (200 ms).
        for _ in 0..20 {
            mixer.process_block(&silent_mic, &mut vmic, &mut mon);
        }
        let unducked_rms = rms(&mon);

        // Inject speech-level 300 Hz signal into Bus 1 mic; self-mic is muted in monitor,
        // so `mon` measures ONLY the ducked ambience bus!
        let speech_mic = sine_stereo(frames, 300.0, 0.25);
        for _ in 0..30 {
            mixer.process_block(&speech_mic, &mut vmic, &mut mon);
        }
        let ducked_rms = rms(&mon);

        assert!(
            ctrl.telemetry.ducking_active.load(Ordering::Acquire),
            "telemetry must report ducking_active=true"
        );
        let drop_db = 20.0 * (ducked_rms / unducked_rms).log10();
        assert!(
            drop_db <= -8.0 && drop_db >= -12.0,
            "expected ~ -10 dB ducking drop, got {drop_db:.2} dB (unducked={unducked_rms}, ducked={ducked_rms})"
        );
    }

    #[test]
    fn choke_group_and_panic_stop_apply_smooth_5ms_declick_ramp() {
        let (mut mixer, mut ctrl) = AudioMixer::new_pair();
        mixer.set_denoiser_enabled(false);

        let loud_const: Arc<[f32]> = Arc::from(vec![0.6_f32; 48_000 * 2]);
        ctrl.cmd_tx
            .try_push(MixerCommand::TriggerVoice(TriggerVoicePayload {
                pad_hash: hash_id("sfx-1"),
                choke_hash: Some(hash_id("stinger")),
                bus: PadBus::Sfx,
                mode: PlayMode::OneShot,
                gain_linear: 1.0,
                header_interleaved: Arc::clone(&loud_const),
                tail_consumer: None,
                loop_start_frame: None,
                loop_end_frame: None,
            }))
            .ok();

        let frames = 480;
        let mic = vec![0.0_f32; frames * 2];
        let mut vmic = vec![0.0_f32; frames * 2];
        let mut mon = vec![0.0_f32; frames * 2];

        mixer.process_block(&mic, &mut vmic, &mut mon);
        assert!(rms(&mon) > 0.4);

        // Trigger PanicStopAll -> must fade smoothly over 240 samples (5 ms) with no step > 0.05.
        ctrl.cmd_tx.try_push(MixerCommand::PanicStopAll).ok();
        mixer.process_block(&mic, &mut vmic, &mut mon);

        let mut max_step = 0.0_f32;
        for f in 1..frames {
            let prev = mon[(f - 1) * 2];
            let curr = mon[f * 2];
            max_step = max_step.max((curr - prev).abs());
        }
        assert!(
            max_step <= 0.05,
            "PanicStopAll caused step discontinuity > 0.05: {max_step}"
        );
        // After 240 samples, signal must hit zero.
        let tail_abs_max = mon[DECLICK_FADE_SAMPLES * 2..]
            .iter()
            .map(|s| s.abs())
            .fold(0.0_f32, f32::max);
        assert!(
            tail_abs_max < 1e-5,
            "voice did not reach zero after 5 ms de-click: tail_max={tail_abs_max}"
        );

        // Now test choke group cut-off smoothness when replacing a voice with silence-initial voice.
        ctrl.cmd_tx
            .try_push(MixerCommand::TriggerVoice(TriggerVoicePayload {
                pad_hash: hash_id("pad-a"),
                choke_hash: Some(hash_id("grp")),
                bus: PadBus::Sfx,
                mode: PlayMode::OneShot,
                gain_linear: 1.0,
                header_interleaved: loud_const,
                tail_consumer: None,
                loop_start_frame: None,
                loop_end_frame: None,
            }))
            .ok();
        mixer.process_block(&mic, &mut vmic, &mut mon);

        let silent_header: Arc<[f32]> = Arc::from(vec![0.0_f32; 4800 * 2]);
        ctrl.cmd_tx
            .try_push(MixerCommand::TriggerVoice(TriggerVoicePayload {
                pad_hash: hash_id("pad-b"),
                choke_hash: Some(hash_id("grp")),
                bus: PadBus::Sfx,
                mode: PlayMode::OneShot,
                gain_linear: 1.0,
                header_interleaved: silent_header,
                tail_consumer: None,
                loop_start_frame: None,
                loop_end_frame: None,
            }))
            .ok();
        mixer.process_block(&mic, &mut vmic, &mut mon);

        let mut choke_max_step = 0.0_f32;
        for f in 1..frames {
            let prev = mon[(f - 1) * 2];
            let curr = mon[f * 2];
            choke_max_step = choke_max_step.max((curr - prev).abs());
        }
        assert!(
            choke_max_step <= 0.05,
            "Choke group cut-off caused step discontinuity > 0.05: {choke_max_step}"
        );
    }

    #[test]
    fn monitor_mutes_mic_by_default_and_limiter_clamps_to_minus_1_dbtp() {
        let (mut mixer, _) = AudioMixer::new_pair();
        mixer.set_denoiser_enabled(false);

        let hot_mic = sine_stereo(480, 440.0, 1.5);
        let mut vmic = vec![0.0_f32; 480 * 2];
        let mut mon = vec![0.0_f32; 480 * 2];
        mixer.process_block(&hot_mic, &mut vmic, &mut mon);

        assert!(
            rms(&mon) < 1e-6,
            "local monitor must mute physical mic by default"
        );
        let max_vmic = vmic.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(
            max_vmic <= BRICKWALL_CEILING_LINEAR + 1e-4,
            "brickwall limiter exceeded -1.0 dBTP: {max_vmic}"
        );
    }

    #[test]
    fn release_pad_declicks_and_16_sfx_voices_mix_cleanly() {
        let (mut mixer, mut ctrl) = AudioMixer::new_pair();
        mixer.set_denoiser_enabled(false);

        let const_hdr: Arc<[f32]> = Arc::from(vec![0.5_f32; 48_000 * 2]);
        ctrl.cmd_tx
            .try_push(MixerCommand::TriggerVoice(TriggerVoicePayload {
                pad_hash: hash_id("hold-1"),
                choke_hash: None,
                bus: PadBus::Sfx,
                mode: PlayMode::Hold,
                gain_linear: 1.0,
                header_interleaved: Arc::clone(&const_hdr),
                tail_consumer: None,
                loop_start_frame: None,
                loop_end_frame: None,
            }))
            .ok();

        let frames = 480;
        let mic = vec![0.0_f32; frames * 2];
        let mut vmic = vec![0.0_f32; frames * 2];
        let mut mon = vec![0.0_f32; frames * 2];
        mixer.process_block(&mic, &mut vmic, &mut mon);
        assert!(rms(&mon) > 0.35);

        ctrl.cmd_tx
            .try_push(MixerCommand::ReleasePad {
                pad_hash: hash_id("hold-1"),
            })
            .ok();
        mixer.process_block(&mic, &mut vmic, &mut mon);
        let max_step = (1..frames)
            .map(|f| (mon[f * 2] - mon[(f - 1) * 2]).abs())
            .fold(0.0_f32, f32::max);
        assert!(max_step <= 0.05, "ReleasePad step > 0.05: {max_step}");

        // Trigger 16 simultaneous SFX voices and verify all 16 become active without clipping.
        let small_hdr: Arc<[f32]> = Arc::from(vec![0.1_f32; 2400 * 2]);
        for i in 0..16 {
            ctrl.cmd_tx
                .try_push(MixerCommand::TriggerVoice(TriggerVoicePayload {
                    pad_hash: 1000 + i,
                    choke_hash: None,
                    bus: PadBus::Sfx,
                    mode: PlayMode::OneShot,
                    gain_linear: 1.0,
                    header_interleaved: Arc::clone(&small_hdr),
                    tail_consumer: None,
                    loop_start_frame: None,
                    loop_end_frame: None,
                }))
                .ok();
        }
        mixer.process_block(&mic, &mut vmic, &mut mon);
        assert_eq!(ctrl.telemetry.active_voices.load(Ordering::Acquire), 16);
        let max_out = vmic.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(max_out <= BRICKWALL_CEILING_LINEAR + 1e-4);
    }

    #[test]
    fn monitor_chime_routes_strictly_to_local_monitor_and_never_virtual_mic() {
        let (mut mixer, mut ctrl) = AudioMixer::new_pair();
        mixer.set_denoiser_enabled(false);

        let frames = 4096;
        let mic = vec![0.0_f32; frames * 2];
        let mut vmic = vec![0.0_f32; frames * 2];
        let mut mon = vec![0.0_f32; frames * 2];

        // Trigger ascending ON chime and verify Virtual Mic remains exact 0.0 while Monitor plays.
        ctrl.cmd_tx
            .try_push(MixerCommand::PlayMonitorChime { ascending: true })
            .ok();
        mixer.process_block(&mic, &mut vmic, &mut mon);

        let max_vmic_on = vmic.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert_eq!(
            max_vmic_on, 0.0,
            "toggle chime must NEVER leak into Virtual Mic Out"
        );
        assert!(
            rms(&mon) > 0.01,
            "ascending toggle chime must play on Local Monitor Out"
        );
        assert_eq!(
            ctrl.telemetry.active_voices.load(Ordering::Acquire),
            0,
            "monitor chime must not count as a soundboard pad voice"
        );

        // Drain the rest of the 140 ms chime so monitor returns to silence.
        mixer.process_block(&mic, &mut vmic, &mut mon);
        mixer.process_block(&mic, &mut vmic, &mut mon);
        assert!(rms(&mon) < 1e-6);

        // Trigger descending OFF chime and confirm same strict isolation.
        ctrl.cmd_tx
            .try_push(MixerCommand::PlayMonitorChime { ascending: false })
            .ok();
        mixer.process_block(&mic, &mut vmic, &mut mon);
        let max_vmic_off = vmic.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert_eq!(max_vmic_off, 0.0);
        assert!(rms(&mon) > 0.01);
    }
}
