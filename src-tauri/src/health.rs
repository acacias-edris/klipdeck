//! 15-Second Audio Health Check engine & Discord setup diagnostics (Milestone 6).
//!
//! Evaluates virtual microphone presence (Linux PipeWire `"KlipDeck Virtual Mic"` / Windows
//! VB-Cable), Bluetooth HFP 8/16 kHz mono traps, Windows Exclusive Mode conflict risks,
//! `CallbackWatchdog` status, and OS microphone privacy `silent_zero_mic_detected` blocks.
//! Generates and triggers a 400 ms diagnostic test tone on Bus 3 (`Sfx`) for loopback
//! verification and returns a structured `AudioHealthReport` with a step-by-step Discord
//! Krisp / Echo Cancellation / AGC checklist.

use std::f32::consts::PI;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use klipdeck_audio::backend::{AudioBackend, AudioDeviceInfo};
use klipdeck_audio::mixer::{hash_id, MixerCommand, MixerTelemetry, TriggerVoicePayload};
use klipdeck_audio::{INTERNAL_CHANNELS, INTERNAL_SAMPLE_RATE_HZ};
use klipdeck_core::protocol::{PadBus, PlayMode, WatchdogState};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::{sleep, Instant};

/// Default virtual microphone node name created by PipeWire on Linux.
pub const DEFAULT_VIRTUAL_MIC_NAME: &str = "KlipDeck Virtual Mic";

/// Deterministic internal pad ID used when triggering the 400 ms diagnostic tone.
pub const DIAGNOSTIC_TONE_PAD_ID: &str = "__klipdeck_health_diagnostic_tone__";

/// Duration of the diagnostic loopback test tone in milliseconds.
pub const DIAGNOSTIC_TONE_DURATION_MS: u32 = 400;

/// Total stereo frames in the 400 ms diagnostic tone at 48 kHz (`19_200` frames).
pub const DIAGNOSTIC_TONE_FRAMES: usize =
    (INTERNAL_SAMPLE_RATE_HZ as usize * DIAGNOSTIC_TONE_DURATION_MS as usize) / 1000;

/// Total interleaved stereo `f32` samples in the 400 ms diagnostic tone (`38_400` samples).
pub const DIAGNOSTIC_TONE_SAMPLES: usize =
    DIAGNOSTIC_TONE_FRAMES * (INTERNAL_CHANNELS as usize);

/// Safe peak linear amplitude for the diagnostic tone (~ -12.0 dBFS).
pub const DIAGNOSTIC_TONE_PEAK_AMP: f32 = 0.25;

/// Minimum observed peak amplitude on `MixerTelemetry` to confirm loopback signal activity.
pub const LOOPBACK_SIGNAL_THRESHOLD: f32 = 0.005;

const LOOPBACK_POLL_TIMEOUT_MS: u64 = 280;
const LOOPBACK_POLL_INTERVAL_MS: u64 = 20;

/// Overall health severity matching the frontend JSON contract (`"healthy" | "warning" | "error"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthSeverity {
    Healthy,
    Warning,
    Error,
}

impl HealthSeverity {
    fn escalate(&mut self, candidate: HealthSeverity) {
        match (*self, candidate) {
            (HealthSeverity::Error, _) => {}
            (_, HealthSeverity::Error) => *self = HealthSeverity::Error,
            (HealthSeverity::Healthy, HealthSeverity::Warning) => *self = HealthSeverity::Warning,
            _ => {}
        }
    }
}

/// Interactive checklist entry guiding users through Discord voice settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordChecklistItem {
    pub id: String,
    pub title: String,
    pub recommended_setting: String,
    pub why: String,
    pub completed: bool,
}

/// Canonical JSON contract returned by the 15-Second Audio Health Check engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioHealthReport {
    pub overall_status: HealthSeverity,
    pub virtual_mic_detected: bool,
    pub virtual_mic_name: Option<String>,
    pub virtual_mic_details: String,
    pub watchdog_state: WatchdogState,
    pub silent_zero_mic_detected: bool,
    pub bluetooth_hfp_detected: bool,
    pub bluetooth_hfp_details: Option<String>,
    pub exclusive_mode_risk: bool,
    pub exclusive_mode_details: Option<String>,
    pub diagnostic_tone_played: bool,
    pub loopback_verified: bool,
    pub sample_rate_hz: u32,
    pub discord_checklist: Vec<DiscordChecklistItem>,
    pub remediation_steps: Vec<String>,
}

/// Target operating system hint for platform-specific diagnostics and remediation text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetPlatform {
    Linux,
    Windows,
    Other,
}

impl TargetPlatform {
    pub fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

/// Pure, lock-free input bundle consumed by `evaluate_health_inputs` and `run_health_check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthCheckInputs {
    pub platform: TargetPlatform,
    pub input_devices: Vec<AudioDeviceInfo>,
    pub output_devices: Vec<AudioDeviceInfo>,
    pub selected_input_device_id: Option<String>,
    pub watchdog_state: WatchdogState,
    pub silent_zero_mic_detected: bool,
    pub diagnostic_tone_played: bool,
    pub loopback_signal_observed: Option<bool>,
    pub sample_rate_hz: u32,
    pub backend_error: Option<String>,
    pub exclusive_mode_steal_suspected: bool,
}

impl Default for HealthCheckInputs {
    fn default() -> Self {
        Self {
            platform: TargetPlatform::current(),
            input_devices: Vec::new(),
            output_devices: Vec::new(),
            selected_input_device_id: None,
            watchdog_state: WatchdogState::Active,
            silent_zero_mic_detected: false,
            diagnostic_tone_played: false,
            loopback_signal_observed: None,
            sample_rate_hz: INTERNAL_SAMPLE_RATE_HZ,
            backend_error: None,
            exclusive_mode_steal_suspected: false,
        }
    }
}

/// Synchronously probes an `AudioBackend` to collect device lists, watchdog state, and
/// silent-zero detection into an owned `HealthCheckInputs` (safe to pass across `.await`).
pub fn probe_backend_inputs(
    backend: &dyn AudioBackend,
    selected_input_device_id: Option<String>,
    backend_error: Option<String>,
) -> HealthCheckInputs {
    let mut captured_error = backend_error;

    let input_devices = match backend.list_input_devices() {
        Ok(devs) => devs,
        Err(err) => {
            if captured_error.is_none() {
                captured_error = Some(err.to_string());
            }
            Vec::new()
        }
    };

    let output_devices = match backend.list_output_devices() {
        Ok(devs) => devs,
        Err(err) => {
            if captured_error.is_none() {
                captured_error = Some(err.to_string());
            }
            Vec::new()
        }
    };

    HealthCheckInputs {
        platform: TargetPlatform::current(),
        input_devices,
        output_devices,
        selected_input_device_id,
        watchdog_state: backend.watchdog_status().into(),
        silent_zero_mic_detected: backend.silent_zero_mic_detected(),
        diagnostic_tone_played: false,
        loopback_signal_observed: None,
        sample_rate_hz: INTERNAL_SAMPLE_RATE_HZ,
        backend_error: captured_error,
        exclusive_mode_steal_suspected: false,
    }
}

/// Generates a 400 ms, 48 kHz stereo `f32` interleaved two-note studio chime (`523.25 Hz` C5 ->
/// `659.25 Hz` E5) with smooth raised-cosine envelopes to prevent clicks.
pub fn build_diagnostic_tone_400ms() -> Vec<f32> {
    let mut out = Vec::with_capacity(DIAGNOSTIC_TONE_SAMPLES);
    let sr = INTERNAL_SAMPLE_RATE_HZ as f32;
    let half_frames = DIAGNOSTIC_TONE_FRAMES / 2;
    let attack_frames = (INTERNAL_SAMPLE_RATE_HZ as usize * 10) / 1000; // 10 ms = 480 frames
    let note1_release_frames = (INTERNAL_SAMPLE_RATE_HZ as usize * 10) / 1000;
    let note2_release_frames = (INTERNAL_SAMPLE_RATE_HZ as usize * 15) / 1000;

    for frame_idx in 0..DIAGNOSTIC_TONE_FRAMES {
        let (freq_hz, local_idx, note_len, release_frames) = if frame_idx < half_frames {
            (523.25_f32, frame_idx, half_frames, note1_release_frames)
        } else {
            (
                659.25_f32,
                frame_idx - half_frames,
                DIAGNOSTIC_TONE_FRAMES - half_frames,
                note2_release_frames,
            )
        };

        let attack_env = if local_idx < attack_frames {
            let p = local_idx as f32 / attack_frames.max(1) as f32;
            0.5 * (1.0 - (PI * p).cos())
        } else {
            1.0
        };

        let release_start = note_len.saturating_sub(release_frames);
        let release_env = if local_idx >= release_start {
            let rem = note_len.saturating_sub(local_idx);
            let p = rem as f32 / release_frames.max(1) as f32;
            0.5 * (1.0 - (PI * p).cos())
        } else {
            1.0
        };

        let t = local_idx as f32 / sr;
        let sample = (2.0 * PI * freq_hz * t).sin()
            * DIAGNOSTIC_TONE_PEAK_AMP
            * attack_env
            * release_env;
        out.push(sample);
        out.push(sample);
    }

    out
}

/// Wraps `build_diagnostic_tone_400ms()` in a Bus 3 (`PadBus::Sfx`) `TriggerVoicePayload`.
pub fn build_diagnostic_tone_payload() -> TriggerVoicePayload {
    TriggerVoicePayload {
        pad_hash: hash_id(DIAGNOSTIC_TONE_PAD_ID),
        choke_hash: None,
        bus: PadBus::Sfx,
        mode: PlayMode::OneShot,
        gain_linear: 1.0,
        header_interleaved: Arc::from(build_diagnostic_tone_400ms()),
        tail_consumer: None,
        tail_finished: None,
        loop_start_frame: None,
        loop_end_frame: None,
    }
}

/// Pushes the 400 ms diagnostic test tone into `mixer_cmd_tx` without blocking.
pub fn trigger_diagnostic_tone(mixer_cmd_tx: &mpsc::Sender<MixerCommand>) -> bool {
    let payload = build_diagnostic_tone_payload();
    mixer_cmd_tx
        .try_send(MixerCommand::TriggerVoice(payload))
        .is_ok()
}

/// Runs the 15-Second Audio Health Check asynchronously: triggers the 400 ms diagnostic test tone
/// when `play_tone` and `mixer_cmd_tx` are provided, optionally verifies loopback energy via
/// `MixerTelemetry`, and evaluates all audio/OS/Discord diagnostics.
pub async fn run_health_check(
    mut inputs: HealthCheckInputs,
    mixer_cmd_tx: Option<&mpsc::Sender<MixerCommand>>,
    telemetry: Option<&MixerTelemetry>,
    play_tone: bool,
) -> AudioHealthReport {
    if play_tone {
        if let Some(tx) = mixer_cmd_tx {
            let played = trigger_diagnostic_tone(tx);
            inputs.diagnostic_tone_played = played;

            if played {
                if let Some(telem) = telemetry {
                    let observed = poll_loopback_signal(telem).await;
                    inputs.loopback_signal_observed = Some(observed);
                }
            }
        }
    }

    evaluate_health_inputs(&inputs)
}

async fn poll_loopback_signal(telemetry: &MixerTelemetry) -> bool {
    let deadline = Instant::now() + Duration::from_millis(LOOPBACK_POLL_TIMEOUT_MS);
    loop {
        let sfx_l = f32::from_bits(telemetry.sfx_peak_l_bits.load(Ordering::Acquire));
        let sfx_r = f32::from_bits(telemetry.sfx_peak_r_bits.load(Ordering::Acquire));
        let mon_l = f32::from_bits(telemetry.monitor_peak_l_bits.load(Ordering::Acquire));
        let mon_r = f32::from_bits(telemetry.monitor_peak_r_bits.load(Ordering::Acquire));

        if sfx_l.max(sfx_r) >= LOOPBACK_SIGNAL_THRESHOLD
            || mon_l.max(mon_r) >= LOOPBACK_SIGNAL_THRESHOLD
        {
            return true;
        }

        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(LOOPBACK_POLL_INTERVAL_MS)).await;
    }
}

/// Pure deterministic evaluator mapping device descriptors, watchdog state, silent-zero state,
/// and diagnostic tone status into an `AudioHealthReport`.
pub fn evaluate_health_inputs(inputs: &HealthCheckInputs) -> AudioHealthReport {
    let mut overall = HealthSeverity::Healthy;
    let mut remediation_steps: Vec<String> = Vec::new();

    // 1. Virtual Mic inspection (Linux PipeWire "KlipDeck Virtual Mic" / Windows VB-Cable).
    let vmic_eval = evaluate_virtual_mic(inputs);
    overall.escalate(vmic_eval.severity);
    if let Some(step) = vmic_eval.remediation {
        remediation_steps.push(step);
    }

    // 2. Callback Watchdog state (>500 ms stall -> dummy silent clock or rebinding).
    match inputs.watchdog_state {
        WatchdogState::Active => {}
        WatchdogState::FallbackDummyClock => {
            overall.escalate(HealthSeverity::Error);
            remediation_steps.push(
                "Audio backend stalled (>500 ms) and is running on the fallback dummy silent clock. Check your mic/headset connection, ensure PipeWire/Windows Audio service is running, and click Re-run Health Check."
                    .to_string(),
            );
        }
        WatchdogState::Rebinding => {
            overall.escalate(HealthSeverity::Warning);
            remediation_steps.push(
                "Audio backend is rebinding after a device topology change. Wait 1-2 seconds and re-run the health check."
                    .to_string(),
            );
        }
    }

    // 3. OS Microphone Privacy Silent-Zero Trap (pure 0.0 digital silence across 500 ms).
    if inputs.silent_zero_mic_detected {
        overall.escalate(HealthSeverity::Error);
        remediation_steps.push(
            "OS microphone privacy block detected (pure 0.0 digital silence for 500 ms). Enable microphone access for desktop apps in OS Privacy Settings (Windows: Privacy & security -> Microphone; Linux: PipeWire/Flatpak microphone portal) and verify your physical mic mute switch is off."
                .to_string(),
        );
    }

    // 4. Bluetooth HFP 8 kHz / 16 kHz mono trap detection.
    let bt_details = evaluate_bluetooth_hfp(inputs);
    let bluetooth_hfp_detected = bt_details.is_some();
    if bluetooth_hfp_detected {
        overall.escalate(HealthSeverity::Warning);
        remediation_steps.push(
            "Bluetooth Hands-Free (HFP) mic detected. Switch your input microphone to a wired/USB mic so your Bluetooth headphones stay in high-quality A2DP stereo output mode."
                .to_string(),
        );
    }

    // 5. Windows Exclusive Mode conflict risk detection.
    let (exclusive_mode_risk, exclusive_mode_details, exclusive_severity) =
        evaluate_exclusive_mode_risk(inputs, vmic_eval.matched_device.as_ref());
    if exclusive_mode_risk {
        overall.escalate(exclusive_severity);
        remediation_steps.push(
            "Disable 'Allow applications to take exclusive control of this device' in Windows Sound Settings -> Device Properties -> Advanced for your mic, headphones, and VB-Cable, and set default format to 48000 Hz."
                .to_string(),
        );
    }

    // 6. Loopback verification evaluation.
    let audio_path_ready = vmic_eval.detected
        && inputs.watchdog_state == WatchdogState::Active
        && !inputs.silent_zero_mic_detected;
    let loopback_verified = inputs.diagnostic_tone_played
        && audio_path_ready
        && inputs.loopback_signal_observed.unwrap_or(true);

    if inputs.diagnostic_tone_played && audio_path_ready && !loopback_verified {
        overall.escalate(HealthSeverity::Warning);
        remediation_steps.push(
            "Diagnostic test tone was triggered, but loopback signal was not detected on the mixer output. Confirm the SFX bus is unmuted and audio callbacks are active."
                .to_string(),
        );
    }

    if let Some(ref err) = inputs.backend_error {
        let trimmed = err.trim();
        if !trimmed.is_empty() && overall == HealthSeverity::Healthy {
            overall.escalate(HealthSeverity::Warning);
        }
        if !trimmed.is_empty() && !remediation_steps.iter().any(|s| s.contains(trimmed)) {
            remediation_steps.push(format!("Backend diagnostic detail: {trimmed}"));
        }
    }

    let discord_checklist = build_discord_checklist(vmic_eval.name.as_deref());
    let sample_rate_hz = if inputs.sample_rate_hz > 0 {
        inputs.sample_rate_hz
    } else {
        INTERNAL_SAMPLE_RATE_HZ
    };

    dedup_preserve_order(&mut remediation_steps);

    AudioHealthReport {
        overall_status: overall,
        virtual_mic_detected: vmic_eval.detected,
        virtual_mic_name: vmic_eval.name,
        virtual_mic_details: vmic_eval.details,
        watchdog_state: inputs.watchdog_state,
        silent_zero_mic_detected: inputs.silent_zero_mic_detected,
        bluetooth_hfp_detected,
        bluetooth_hfp_details: bt_details,
        exclusive_mode_risk,
        exclusive_mode_details,
        diagnostic_tone_played: inputs.diagnostic_tone_played,
        loopback_verified,
        sample_rate_hz,
        discord_checklist,
        remediation_steps,
    }
}

struct VirtualMicEval {
    detected: bool,
    name: Option<String>,
    details: String,
    severity: HealthSeverity,
    remediation: Option<String>,
    matched_device: Option<AudioDeviceInfo>,
}

fn is_klipdeck_virtual_mic(dev: &AudioDeviceInfo) -> bool {
    let lower = dev.name.to_ascii_lowercase();
    let id_lower = dev.id.to_ascii_lowercase();
    lower.contains("klipdeck virtual mic")
        || id_lower.contains("klipdeck virtual mic")
        || (dev.is_virtual && lower.contains("klipdeck"))
}

fn is_vbcable_capture(dev: &AudioDeviceInfo) -> bool {
    let lower = dev.name.to_ascii_lowercase();
    lower.contains("cable output")
        || (dev.is_virtual
            && (lower.contains("vb-audio") || lower.contains("vb-cable"))
            && !lower.contains("cable input"))
        || (dev.is_virtual && lower.contains("voicemeeter"))
}

fn is_vbcable_render(dev: &AudioDeviceInfo) -> bool {
    let lower = dev.name.to_ascii_lowercase();
    (lower.contains("cable input")
        || lower.contains("vb-audio")
        || lower.contains("vb-cable")
        || (dev.is_virtual && lower.contains("voicemeeter")))
        && !lower.contains("cable output")
}

fn evaluate_virtual_mic(inputs: &HealthCheckInputs) -> VirtualMicEval {
    // Prefer KlipDeck Virtual Mic or VB-Cable Output in input (capture) devices.
    if let Some(dev) = inputs
        .input_devices
        .iter()
        .find(|d| is_klipdeck_virtual_mic(d))
        .or_else(|| inputs.input_devices.iter().find(|d| is_vbcable_capture(d)))
    {
        let is_vbcable = is_vbcable_capture(dev);
        if is_vbcable
            && !inputs.output_devices.is_empty()
            && !inputs.output_devices.iter().any(is_vbcable_render)
        {
            return VirtualMicEval {
                detected: false,
                name: Some(dev.name.clone()),
                details: format!(
                    "Found '{}', but VB-Cable Input playback endpoint is missing or disabled.",
                    dev.name
                ),
                severity: HealthSeverity::Error,
                remediation: Some(
                    "Enable 'CABLE Input (VB-Audio Virtual Cable)' under Windows Sound -> Playback devices so KlipDeck can route audio into VB-Cable."
                        .to_string(),
                ),
                matched_device: Some(dev.clone()),
            };
        }

        let label = if is_vbcable {
            "VB-Cable virtual mic"
        } else {
            "PipeWire virtual mic"
        };
        return VirtualMicEval {
            detected: true,
            name: Some(dev.name.clone()),
            details: format!(
                "Detected {label} '{}' ({} Hz, {} ch).",
                dev.name, dev.sample_rate_hz, dev.channels
            ),
            severity: HealthSeverity::Healthy,
            remediation: None,
            matched_device: Some(dev.clone()),
        };
    }

    // Fallback: check output_devices in case only CABLE Input is visible (CABLE Output disabled).
    if let Some(render_dev) = inputs.output_devices.iter().find(|d| is_vbcable_render(d)) {
        return VirtualMicEval {
            detected: false,
            name: None,
            details: format!(
                "Found playback device '{}', but recording endpoint 'CABLE Output' was not detected.",
                render_dev.name
            ),
            severity: HealthSeverity::Error,
            remediation: Some(
                "Enable 'CABLE Output (VB-Audio Virtual Cable)' in Windows Sound -> Recording devices so Discord can select it as your microphone."
                    .to_string(),
            ),
            matched_device: Some(render_dev.clone()),
        };
    }

    // Fallback: check if KlipDeck Virtual Mic appeared in output_devices.
    if let Some(dev) = inputs
        .output_devices
        .iter()
        .find(|d| is_klipdeck_virtual_mic(d))
    {
        return VirtualMicEval {
            detected: true,
            name: Some(dev.name.clone()),
            details: format!(
                "Detected virtual mic '{}' ({} Hz, {} ch).",
                dev.name, dev.sample_rate_hz, dev.channels
            ),
            severity: HealthSeverity::Healthy,
            remediation: None,
            matched_device: Some(dev.clone()),
        };
    }

    let (details, remediation) = match inputs.platform {
        TargetPlatform::Linux => (
            "Linux PipeWire virtual mic ('KlipDeck Virtual Mic') was not detected.".to_string(),
            "Verify PipeWire (`pipewire` & `wireplumber`) is running, then restart KlipDeck or click Re-run Health Check to recreate 'KlipDeck Virtual Mic'.".to_string(),
        ),
        TargetPlatform::Windows => (
            "Windows VB-Cable virtual microphone ('CABLE Output') was not detected.".to_string(),
            "Install VB-Audio Virtual Cable (or enable 'CABLE Input' & 'CABLE Output' in Windows Sound Control Panel) and reboot before re-running the check.".to_string(),
        ),
        TargetPlatform::Other => (
            "No KlipDeck virtual microphone device was detected.".to_string(),
            "Ensure a supported virtual audio driver ('KlipDeck Virtual Mic' or VB-Cable) is installed and active.".to_string(),
        ),
    };

    VirtualMicEval {
        detected: false,
        name: None,
        details,
        severity: HealthSeverity::Error,
        remediation: Some(remediation),
        matched_device: None,
    }
}

fn active_physical_input_devices(inputs: &HealthCheckInputs) -> Vec<&AudioDeviceInfo> {
    let physical: Vec<&AudioDeviceInfo> = inputs
        .input_devices
        .iter()
        .filter(|d| !d.is_virtual && !is_klipdeck_virtual_mic(d) && !is_vbcable_capture(d))
        .collect();

    if let Some(ref selected_id) = inputs.selected_input_device_id {
        let trimmed = selected_id.trim();
        if !trimmed.is_empty() {
            let matched: Vec<&AudioDeviceInfo> = physical
                .iter()
                .copied()
                .filter(|d| d.id == trimmed || d.name == trimmed)
                .collect();
            if !matched.is_empty() {
                return matched;
            }
        }
    }

    let defaults: Vec<&AudioDeviceInfo> =
        physical.iter().copied().filter(|d| d.is_default).collect();
    if !defaults.is_empty() {
        defaults
    } else {
        physical
    }
}

fn detect_bluetooth_hfp_reason(dev: &AudioDeviceInfo) -> Option<String> {
    let lower = dev.name.to_ascii_lowercase();
    let explicit_hfp = lower.contains("hfp")
        || lower.contains("hands-free")
        || lower.contains("hands free")
        || lower.contains("ag audio");
    let low_rate_mono =
        dev.channels <= 1 && (dev.sample_rate_hz == 8_000 || dev.sample_rate_hz == 16_000);
    let headset_trap = lower.contains("headset")
        && (dev.sample_rate_hz <= 16_000
            || dev.channels <= 1
            || lower.contains("bluetooth")
            || lower.contains("bt"));

    if low_rate_mono || explicit_hfp || headset_trap {
        Some(format!(
            "Bluetooth HFP/mono headset trap detected on '{}' ({} Hz, {} ch). KlipDeck isolates this via 48 kHz I/O resampling, but call audio quality will be degraded.",
            dev.name, dev.sample_rate_hz, dev.channels
        ))
    } else {
        None
    }
}

fn evaluate_bluetooth_hfp(inputs: &HealthCheckInputs) -> Option<String> {
    for dev in active_physical_input_devices(inputs) {
        if let Some(reason) = detect_bluetooth_hfp_reason(dev) {
            return Some(reason);
        }
    }
    None
}

fn evaluate_exclusive_mode_risk(
    inputs: &HealthCheckInputs,
    virtual_mic: Option<&AudioDeviceInfo>,
) -> (bool, Option<String>, HealthSeverity) {
    if let Some(ref err) = inputs.backend_error {
        let lower = err.to_ascii_lowercase();
        if lower.contains("exclusive")
            || lower.contains("device in use")
            || lower.contains("audclnt_e_device_in_use")
            || lower.contains("audclnt_e_exclusive_mode")
            || lower.contains("0x8889000a")
        {
            return (
                true,
                Some(format!(
                    "Active Windows WASAPI Exclusive Mode conflict detected: {err}"
                )),
                HealthSeverity::Error,
            );
        }
    }

    if inputs.exclusive_mode_steal_suspected {
        return (
            true,
            Some(
                "Another application appears to have claimed Exclusive Mode on an audio endpoint."
                    .to_string(),
            ),
            HealthSeverity::Error,
        );
    }

    if let Some(vmic) = virtual_mic {
        let vmic_lower = vmic.name.to_ascii_lowercase();
        if vmic_lower.contains("exclusive") || vmic_lower.contains("asio") {
            return (
                true,
                Some(format!(
                    "Virtual audio device '{}' indicates Exclusive/ASIO routing which can block shared-mode mixing.",
                    vmic.name
                )),
                HealthSeverity::Warning,
            );
        }
        if vmic.sample_rate_hz != INTERNAL_SAMPLE_RATE_HZ {
            return (
                true,
                Some(format!(
                    "Virtual mic '{}' is running at {} Hz instead of 48000 Hz, risking WASAPI Exclusive Mode/format rejection.",
                    vmic.name, vmic.sample_rate_hz
                )),
                HealthSeverity::Warning,
            );
        }
    }

    let check_devices = active_physical_input_devices(inputs);
    for dev in check_devices {
        let lower = dev.name.to_ascii_lowercase();
        if lower.contains("exclusive") || lower.contains("asio") {
            return (
                true,
                Some(format!(
                    "Input device '{}' indicates Exclusive/ASIO mode that can hijack shared audio streams.",
                    dev.name
                )),
                HealthSeverity::Warning,
            );
        }
        if inputs.platform == TargetPlatform::Windows
            && (dev.sample_rate_hz > INTERNAL_SAMPLE_RATE_HZ || dev.channels > 2)
        {
            return (
                true,
                Some(format!(
                    "Input device '{}' is configured at {} Hz / {} ch, which increases Windows Exclusive Mode and format-mismatch conflict risk.",
                    dev.name, dev.sample_rate_hz, dev.channels
                )),
                HealthSeverity::Warning,
            );
        }
    }

    if inputs.platform == TargetPlatform::Windows {
        for dev in inputs
            .output_devices
            .iter()
            .filter(|d| d.is_default || is_vbcable_render(d))
        {
            let lower = dev.name.to_ascii_lowercase();
            if lower.contains("exclusive") || lower.contains("asio") {
                return (
                    true,
                    Some(format!(
                        "Output device '{}' indicates Exclusive/ASIO mode.",
                        dev.name
                    )),
                    HealthSeverity::Warning,
                );
            }
            if dev.sample_rate_hz > INTERNAL_SAMPLE_RATE_HZ || dev.channels > 2 {
                return (
                    true,
                    Some(format!(
                        "Output device '{}' is configured at {} Hz / {} ch (spatial/hi-res mode increases Exclusive Mode conflict risk).",
                        dev.name, dev.sample_rate_hz, dev.channels
                    )),
                    HealthSeverity::Warning,
                );
            }
        }
    }

    (false, None, HealthSeverity::Healthy)
}

/// Builds the interactive 4-step Discord configuration checklist.
pub fn build_discord_checklist(virtual_mic_name: Option<&str>) -> Vec<DiscordChecklistItem> {
    let target_mic = virtual_mic_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("KlipDeck Virtual Mic / CABLE Output (VB-Audio Virtual Cable)");

    vec![
        DiscordChecklistItem {
            id: "discord-input-device".to_string(),
            title: "Set Discord Input Device".to_string(),
            recommended_setting: format!(
                "Select \"{target_mic}\" under Discord Voice & Video -> Input Device"
            ),
            why: "Routes your denoised voice, soundboard pads, and ambience loops into Discord while keeping local monitoring feedback-free.".to_string(),
            completed: false,
        },
        DiscordChecklistItem {
            id: "discord-krisp-off".to_string(),
            title: "Disable Discord Krisp Noise Suppression".to_string(),
            recommended_setting: "Set Noise Suppression to None (Off)".to_string(),
            why: "KlipDeck already denoises your microphone with RNNoise before mixing. Leaving Krisp enabled causes double-denoising artifacts and strips soundboard clips as background noise.".to_string(),
            completed: false,
        },
        DiscordChecklistItem {
            id: "discord-echo-cancellation-off".to_string(),
            title: "Disable Discord Echo Cancellation".to_string(),
            recommended_setting: "Turn Echo Cancellation OFF".to_string(),
            why: "Discord Echo Cancellation aggressively ducks and phase-distorts overlapping soundboard SFX and stereo ambience loops.".to_string(),
            completed: false,
        },
        DiscordChecklistItem {
            id: "discord-agc-off".to_string(),
            title: "Disable Discord Automatic Gain Control".to_string(),
            recommended_setting: "Turn Automatic Gain Control (AGC) OFF".to_string(),
            why: "KlipDeck normalizes every pad to -14.0 LUFS with a -1.0 dBTP brickwall limiter. Discord AGC fights your faders and pumps background noise between clips.".to_string(),
            completed: false,
        },
    ]
}

fn dedup_preserve_order(items: &mut Vec<String>) {
    let mut seen: Vec<String> = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        if !seen.contains(&item) {
            seen.push(item);
        }
    }
    *items = seen;
}

#[cfg(test)]
mod tests {
    use super::*;
    use klipdeck_audio::mixer::{AudioMixer, BRICKWALL_CEILING_LINEAR};
    use ringbuf::traits::Consumer as _;

    fn healthy_pipewire_devices() -> (Vec<AudioDeviceInfo>, Vec<AudioDeviceInfo>) {
        let inputs = vec![
            AudioDeviceInfo {
                id: "alsa_input.usb-mic".to_string(),
                name: "USB Studio Microphone".to_string(),
                is_default: true,
                is_virtual: false,
                sample_rate_hz: 48_000,
                channels: 2,
            },
            AudioDeviceInfo {
                id: DEFAULT_VIRTUAL_MIC_NAME.to_string(),
                name: DEFAULT_VIRTUAL_MIC_NAME.to_string(),
                is_default: false,
                is_virtual: true,
                sample_rate_hz: 48_000,
                channels: 2,
            },
        ];
        let outputs = vec![AudioDeviceInfo {
            id: "alsa_output.headphones".to_string(),
            name: "Studio Headphones".to_string(),
            is_default: true,
            is_virtual: false,
            sample_rate_hz: 48_000,
            channels: 2,
        }];
        (inputs, outputs)
    }

    fn healthy_vbcable_devices() -> (Vec<AudioDeviceInfo>, Vec<AudioDeviceInfo>) {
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
        ];
        let outputs = vec![
            AudioDeviceInfo {
                id: "hp-out".to_string(),
                name: "Headphones (Realtek Audio)".to_string(),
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
    fn silent_zero_mic_flags_os_privacy_block_error_and_remediation() {
        let (inputs, outputs) = healthy_pipewire_devices();
        let report = evaluate_health_inputs(&HealthCheckInputs {
            platform: TargetPlatform::Windows,
            input_devices: inputs,
            output_devices: outputs,
            silent_zero_mic_detected: true,
            diagnostic_tone_played: true,
            ..HealthCheckInputs::default()
        });

        assert_eq!(report.overall_status, HealthSeverity::Error);
        assert!(report.silent_zero_mic_detected);
        assert!(!report.loopback_verified);
        assert!(
            report
                .remediation_steps
                .iter()
                .any(|s| s.contains("privacy") && s.contains("0.0")),
            "expected OS privacy remediation step, got {:?}",
            report.remediation_steps
        );
    }

    #[test]
    fn bluetooth_hfp_8khz_and_16khz_mono_are_detected() {
        let (_, outputs) = healthy_pipewire_devices();

        for (name, rate, ch) in [
            ("Sony WH-1000XM5", 16_000_u32, 1_u16),
            ("AirPods Pro Hands-Free AG Audio", 8_000_u32, 1_u16),
            ("Jabra Bluetooth Headset", 16_000_u32, 2_u16),
            ("Logitech HFP Mic", 48_000_u32, 2_u16),
        ] {
            let report = evaluate_health_inputs(&HealthCheckInputs {
                platform: TargetPlatform::Linux,
                input_devices: vec![
                    AudioDeviceInfo {
                        id: "bt-mic".to_string(),
                        name: name.to_string(),
                        is_default: true,
                        is_virtual: false,
                        sample_rate_hz: rate,
                        channels: ch,
                    },
                    AudioDeviceInfo {
                        id: DEFAULT_VIRTUAL_MIC_NAME.to_string(),
                        name: DEFAULT_VIRTUAL_MIC_NAME.to_string(),
                        is_default: false,
                        is_virtual: true,
                        sample_rate_hz: 48_000,
                        channels: 2,
                    },
                ],
                output_devices: outputs.clone(),
                ..HealthCheckInputs::default()
            });

            assert!(
                report.bluetooth_hfp_detected,
                "expected HFP detection for '{name}' ({rate} Hz, {ch} ch)"
            );
            assert_eq!(report.overall_status, HealthSeverity::Warning);
            assert!(report.bluetooth_hfp_details.is_some());
        }

        // Healthy stereo USB headset @ 48 kHz must NOT trigger false positive.
        let usb_report = evaluate_health_inputs(&HealthCheckInputs {
            platform: TargetPlatform::Linux,
            input_devices: vec![
                AudioDeviceInfo {
                    id: "usb-headset".to_string(),
                    name: "HyperX Cloud II Headset".to_string(),
                    is_default: true,
                    is_virtual: false,
                    sample_rate_hz: 48_000,
                    channels: 2,
                },
                AudioDeviceInfo {
                    id: DEFAULT_VIRTUAL_MIC_NAME.to_string(),
                    name: DEFAULT_VIRTUAL_MIC_NAME.to_string(),
                    is_default: false,
                    is_virtual: true,
                    sample_rate_hz: 48_000,
                    channels: 2,
                },
            ],
            output_devices: outputs,
            ..HealthCheckInputs::default()
        });
        assert!(!usb_report.bluetooth_hfp_detected);
        assert_eq!(usb_report.overall_status, HealthSeverity::Healthy);
    }

    #[test]
    fn missing_virtual_mic_vs_healthy_pipewire_and_vbcable_states() {
        // 1. Missing virtual mic -> Error + remediation.
        let missing = evaluate_health_inputs(&HealthCheckInputs {
            platform: TargetPlatform::Linux,
            input_devices: vec![AudioDeviceInfo {
                id: "usb".to_string(),
                name: "USB Mic".to_string(),
                is_default: true,
                is_virtual: false,
                sample_rate_hz: 48_000,
                channels: 2,
            }],
            output_devices: Vec::new(),
            diagnostic_tone_played: true,
            ..HealthCheckInputs::default()
        });
        assert_eq!(missing.overall_status, HealthSeverity::Error);
        assert!(!missing.virtual_mic_detected);
        assert!(missing.virtual_mic_name.is_none());
        assert!(!missing.loopback_verified);
        assert!(!missing.remediation_steps.is_empty());

        // 2. Healthy Linux PipeWire state -> Healthy + loopback verified.
        let (pw_in, pw_out) = healthy_pipewire_devices();
        let pw_report = evaluate_health_inputs(&HealthCheckInputs {
            platform: TargetPlatform::Linux,
            input_devices: pw_in,
            output_devices: pw_out,
            diagnostic_tone_played: true,
            ..HealthCheckInputs::default()
        });
        assert_eq!(pw_report.overall_status, HealthSeverity::Healthy);
        assert!(pw_report.virtual_mic_detected);
        assert_eq!(
            pw_report.virtual_mic_name.as_deref(),
            Some(DEFAULT_VIRTUAL_MIC_NAME)
        );
        assert!(pw_report.loopback_verified);
        assert!(!pw_report.exclusive_mode_risk);

        // 3. Healthy Windows VB-Cable state -> Healthy + loopback verified.
        let (win_in, win_out) = healthy_vbcable_devices();
        let win_report = evaluate_health_inputs(&HealthCheckInputs {
            platform: TargetPlatform::Windows,
            input_devices: win_in,
            output_devices: win_out,
            diagnostic_tone_played: true,
            ..HealthCheckInputs::default()
        });
        assert_eq!(win_report.overall_status, HealthSeverity::Healthy);
        assert!(win_report.virtual_mic_detected);
        assert_eq!(
            win_report.virtual_mic_name.as_deref(),
            Some("CABLE Output (VB-Audio Virtual Cable)")
        );
        assert!(win_report.loopback_verified);
        assert!(!win_report.exclusive_mode_risk);
    }

    #[test]
    fn diagnostic_tone_400ms_length_and_amplitude_sanity() {
        let tone = build_diagnostic_tone_400ms();
        assert_eq!(tone.len(), DIAGNOSTIC_TONE_SAMPLES);
        assert_eq!(tone.len(), 38_400);

        let mut max_abs = 0.0_f32;
        for pair in tone.chunks_exact(2) {
            let l = pair[0];
            let r = pair[1];
            assert!(l.is_finite() && r.is_finite());
            assert!((l - r).abs() < 1e-6);
            max_abs = max_abs.max(l.abs());
        }

        assert!(
            max_abs >= 0.20 && max_abs <= DIAGNOSTIC_TONE_PEAK_AMP + 1e-4,
            "unexpected diagnostic tone peak amplitude: {max_abs}"
        );
        assert!(max_abs < BRICKWALL_CEILING_LINEAR);

        // Raised-cosine fade-in / fade-out keeps endpoints click-free.
        assert!(tone[0].abs() < 1e-6);
        assert!(tone[tone.len() - 1].abs() < 1e-3);

        let payload = build_diagnostic_tone_payload();
        assert_eq!(payload.bus, PadBus::Sfx);
        assert_eq!(payload.mode, PlayMode::OneShot);
        assert_eq!(payload.header_interleaved.len(), DIAGNOSTIC_TONE_SAMPLES);
    }

    #[test]
    fn json_contract_and_discord_checklist_match_schema() {
        let (pw_in, pw_out) = healthy_pipewire_devices();
        let report = evaluate_health_inputs(&HealthCheckInputs {
            platform: TargetPlatform::Linux,
            input_devices: pw_in,
            output_devices: pw_out,
            diagnostic_tone_played: true,
            ..HealthCheckInputs::default()
        });

        assert_eq!(report.discord_checklist.len(), 4);
        assert!(report
            .discord_checklist
            .iter()
            .any(|item| item.id == "discord-krisp-off" && !item.completed));
        assert!(report
            .discord_checklist
            .iter()
            .any(|item| item.id == "discord-echo-cancellation-off" && !item.completed));
        assert!(report
            .discord_checklist
            .iter()
            .any(|item| item.id == "discord-agc-off" && !item.completed));
        assert!(report.discord_checklist.iter().any(|item| {
            item.id == "discord-input-device"
                && item.recommended_setting.contains(DEFAULT_VIRTUAL_MIC_NAME)
        }));

        let value = serde_json::to_value(&report).expect("serialize AudioHealthReport");
        let obj = value.as_object().expect("report is JSON object");
        for key in [
            "overall_status",
            "virtual_mic_detected",
            "virtual_mic_name",
            "virtual_mic_details",
            "watchdog_state",
            "silent_zero_mic_detected",
            "bluetooth_hfp_detected",
            "bluetooth_hfp_details",
            "exclusive_mode_risk",
            "exclusive_mode_details",
            "diagnostic_tone_played",
            "loopback_verified",
            "sample_rate_hz",
            "discord_checklist",
            "remediation_steps",
        ] {
            assert!(obj.contains_key(key), "missing contract key '{key}'");
        }
        assert_eq!(obj["overall_status"], "healthy");
        assert_eq!(obj["watchdog_state"], "Active");
        assert_eq!(obj["sample_rate_hz"], 48_000);
        assert!(obj["bluetooth_hfp_details"].is_null());
        assert!(obj["exclusive_mode_details"].is_null());
    }

    #[test]
    fn exclusive_mode_conflict_and_watchdog_fallback_are_flagged() {
        let (mut win_in, win_out) = healthy_vbcable_devices();
        win_in[0].sample_rate_hz = 192_000;
        win_in[0].channels = 6;

        let report = evaluate_health_inputs(&HealthCheckInputs {
            platform: TargetPlatform::Windows,
            input_devices: win_in,
            output_devices: win_out,
            watchdog_state: WatchdogState::FallbackDummyClock,
            ..HealthCheckInputs::default()
        });

        assert_eq!(report.overall_status, HealthSeverity::Error);
        assert_eq!(report.watchdog_state, WatchdogState::FallbackDummyClock);
        assert!(report.exclusive_mode_risk);
        assert!(report.exclusive_mode_details.is_some());
    }

    #[tokio::test]
    async fn run_health_check_triggers_mixer_and_verifies_loopback_telemetry() {
        let (mut mixer, mut control) = AudioMixer::new_pair();
        mixer.set_denoiser_enabled(false);
        let telemetry = Arc::clone(&control.telemetry);
        let (tx, mut rx) = mpsc::channel::<MixerCommand>(16);

        // Background task simulates the audio thread pumping 48 kHz blocks.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let pump_handle = tokio::spawn(async move {
            let mic_silence = vec![0.0_f32; 480 * 2];
            let mut vmic_out = vec![0.0_f32; 480 * 2];
            let mut mon_out = vec![0.0_f32; 480 * 2];
            while !stop_bg.load(Ordering::Acquire) {
                while let Ok(cmd) = rx.try_recv() {
                    let _ = ringbuf::traits::Producer::try_push(&mut control.cmd_tx, cmd);
                }
                mixer.process_block(&mic_silence, &mut vmic_out, &mut mon_out);
                while control.retired_rx.try_pop().is_some() {}
                sleep(Duration::from_millis(10)).await;
            }
        });

        let (pw_in, pw_out) = healthy_pipewire_devices();
        let report = run_health_check(
            HealthCheckInputs {
                platform: TargetPlatform::Linux,
                input_devices: pw_in,
                output_devices: pw_out,
                ..HealthCheckInputs::default()
            },
            Some(&tx),
            Some(&telemetry),
            true,
        )
        .await;

        stop.store(true, Ordering::Release);
        let _ = pump_handle.await;

        assert!(report.diagnostic_tone_played);
        assert!(report.loopback_verified);
        assert_eq!(report.overall_status, HealthSeverity::Healthy);
    }
}
