//! Bidirectional WebSocket hub, lock-free mixer command dispatch, 20 Hz VU meter
//! broadcaster, and 5-second Ping/Pong heartbeat cleanup.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use klipdeck_audio::backend::{CallbackWatchdog, SilentZeroDetector};
use klipdeck_audio::decoder::{start_tail_stream, CachedClipHeader, TailStreamHandle};
use klipdeck_audio::mixer::{
    hash_id, linear_to_db, sanitize_bus_gain_db, sanitize_ducking_db, MixerCommand,
    MixerTelemetry, TriggerVoicePayload, DEFAULT_DUCKING_DB,
};
use klipdeck_core::protocol::{
    BoardProfile, BusGainState, BusId, BusVuLevel, ClientCommand, PadBus, PadRuntimeState,
    PlayMode, ServerEvent, WatchdogState,
};
use ringbuf::traits::{Producer as _, Split as _};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::{interval, Instant, MissedTickBehavior};
use tracing::{debug, warn};

use crate::discovery::{constant_time_token_eq, generate_session_token};

/// 20 Hz VU meter broadcast cadence (50 ms).
pub const VU_BROADCAST_INTERVAL: Duration = Duration::from_millis(50);

/// Default WebSocket Ping/Pong heartbeat interval (5 seconds).
pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// Default WebSocket Pong timeout before a stale client is disconnected.
pub const DEFAULT_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(15);

/// Default maximum upload payload size (25 MiB).
pub const DEFAULT_MAX_UPLOAD_BYTES: usize = 25 * 1024 * 1024;

/// Compact 120-bar clip waveform snapshot served by `GET /api/clips/{id}/waveform`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipWaveformSnapshot {
    pub clip_id: String,
    pub duration_ms: u64,
    pub sample_rate_hz: u32,
    pub peak_waveform: Vec<f32>,
}

/// Registered pad metadata enabling immediate lock-free `TriggerVoice` dispatch from `ws.rs`.
#[derive(Debug, Clone)]
pub struct RegisteredPadVoice {
    pub pad_id: String,
    pub choke_group: Option<String>,
    pub bus: PadBus,
    pub mode: PlayMode,
    pub gain_linear: f32,
    pub header_interleaved: Arc<[f32]>,
    pub total_frames: u64,
    pub source_path: Option<PathBuf>,
    pub loop_start_frame: Option<usize>,
    pub loop_end_frame: Option<usize>,
}

/// Active paired mobile session stored server-side (per-device credential for S1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDeviceSession {
    pub device_id: String,
    pub label: String,
    pub token: String,
    pub created_at_ms: u64,
}

/// Public paired-device metadata exposed to Desktop UI without exposing secret tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceInfo {
    pub device_id: String,
    pub label: String,
    pub created_at_ms: u64,
}

/// Snapshot of state sent immediately on WebSocket connection (`ServerEvent::StateSync`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateSyncSnapshot {
    pub profiles: Vec<BoardProfile>,
    pub active_profile_id: String,
    pub active_board_id: String,
    pub bus_states: Vec<BusGainState>,
    pub auto_ducking_enabled: bool,
    pub ducking_active: bool,
    pub active_pads: Vec<PadRuntimeState>,
}

impl Default for StateSyncSnapshot {
    fn default() -> Self {
        Self {
            profiles: Vec::new(),
            active_profile_id: String::new(),
            active_board_id: String::new(),
            bus_states: vec![
                BusGainState {
                    bus: BusId::Mic,
                    gain_db: 0.0,
                    muted: false,
                },
                BusGainState {
                    bus: BusId::Ambience,
                    gain_db: 0.0,
                    muted: false,
                },
                BusGainState {
                    bus: BusId::Sfx,
                    gain_db: 0.0,
                    muted: false,
                },
                BusGainState {
                    bus: BusId::Monitor,
                    gain_db: 0.0,
                    muted: false,
                },
            ],
            auto_ducking_enabled: true,
            ducking_active: false,
            active_pads: Vec::new(),
        }
    }
}

impl StateSyncSnapshot {
    pub fn to_server_event(&self) -> ServerEvent {
        ServerEvent::StateSync {
            profiles: self.profiles.clone(),
            active_profile_id: self.active_profile_id.clone(),
            active_board_id: self.active_board_id.clone(),
            bus_states: self.bus_states.clone(),
            auto_ducking_enabled: self.auto_ducking_enabled,
            ducking_active: self.ducking_active,
            active_pads: self.active_pads.clone(),
        }
    }
}

/// Snapshot of audio backend health returned in `/api/health` and `ServerEvent::AudioHealthStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioHealthSnapshot {
    pub silent_zero_mic_detected: bool,
    pub watchdog_state: WatchdogState,
    pub sample_rate_hz: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_mic_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

impl Default for AudioHealthSnapshot {
    fn default() -> Self {
        Self {
            silent_zero_mic_detected: false,
            watchdog_state: WatchdogState::Active,
            sample_rate_hz: klipdeck_audio::INTERNAL_SAMPLE_RATE_HZ,
            input_device_name: None,
            output_device_name: None,
            virtual_mic_name: Some("KlipDeck Virtual Mic".to_string()),
            error_message: None,
        }
    }
}

impl AudioHealthSnapshot {
    pub fn to_server_event(&self) -> ServerEvent {
        ServerEvent::AudioHealthStatus {
            silent_zero_mic_detected: self.silent_zero_mic_detected,
            watchdog_state: self.watchdog_state,
            sample_rate_hz: self.sample_rate_hz,
            input_device_name: self.input_device_name.clone(),
            output_device_name: self.output_device_name.clone(),
            virtual_mic_name: self.virtual_mic_name.clone(),
            error_message: self.error_message.clone(),
        }
    }
}

/// Shared non-audio-thread state powering Axum HTTP routes and WebSocket clients.
///
/// Audio threads NEVER lock or borrow this struct; they only share `Arc<MixerTelemetry>`,
/// `Arc<CallbackWatchdog>`, `Arc<SilentZeroDetector>`, and consume from a lock-free
/// `ringbuf::HeapCons<MixerCommand>`.
pub struct ServerState {
    pub session_token: String,
    pub pairing_bootstrap_token: RwLock<Option<String>>,
    pub paired_devices: RwLock<HashMap<String, PairedDeviceSession>>,
    pub session_revoke_tx: watch::Sender<u64>,
    pub allowed_hosts: RwLock<HashSet<String>>,
    pub bound_port: AtomicU16,
    pub active_clients: AtomicUsize,
    pub upload_dir: std::path::PathBuf,
    pub max_upload_bytes: usize,
    pub heartbeat_interval: Duration,
    pub heartbeat_timeout: Duration,
    pub vpn_detected: AtomicBool,
    pub vpn_warning: RwLock<Option<String>>,
    pub event_tx: broadcast::Sender<ServerEvent>,
    pub client_cmd_tx: mpsc::Sender<ClientCommand>,
    pub mixer_cmd_tx: Option<mpsc::Sender<MixerCommand>>,
    pub telemetry: Arc<MixerTelemetry>,
    pub watchdog: Option<Arc<CallbackWatchdog>>,
    pub silent_zero_detector: Option<Arc<SilentZeroDetector>>,
    pub state_snapshot: RwLock<StateSyncSnapshot>,
    pub health_snapshot: RwLock<AudioHealthSnapshot>,
    pub clip_waveforms: RwLock<HashMap<String, ClipWaveformSnapshot>>,
    pub pad_voices: RwLock<HashMap<String, RegisteredPadVoice>>,
    pub active_ws_tails: std::sync::Mutex<Vec<TailStreamHandle>>,
}

impl ServerState {
    pub fn active_client_count(&self) -> usize {
        self.active_clients.load(Ordering::Acquire)
    }

    pub fn port(&self) -> u16 {
        self.bound_port.load(Ordering::Acquire)
    }

    /// Returns the currently active one-time pairing bootstrap token, if unconsumed.
    pub fn current_pairing_token(&self) -> Option<String> {
        self.pairing_bootstrap_token
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Rotates the one-time QR pairing bootstrap token (e.g. whenever Pair Phone opens)
    /// without invalidating already-paired per-device cookies/sessions.
    pub fn rotate_pairing_token(&self) -> Option<String> {
        let next = generate_session_token().ok()?;
        if let Ok(mut guard) = self.pairing_bootstrap_token.write() {
            *guard = Some(next.clone());
        }
        Some(next)
    }

    /// Validates whether `candidate` matches an unrevoked per-device token or an unconsumed bootstrap QR token.
    pub fn is_token_valid(&self, candidate: &str) -> bool {
        if let Ok(devices) = self.paired_devices.read() {
            for dev in devices.values() {
                if constant_time_token_eq(&dev.token, candidate) {
                    return true;
                }
            }
        }
        if let Ok(boot) = self.pairing_bootstrap_token.read() {
            if let Some(ref btok) = *boot {
                if constant_time_token_eq(btok, candidate) {
                    return true;
                }
            }
        }
        false
    }

    /// Exchanges a one-time pairing bootstrap token (or already-paired device token) for a
    /// persistent per-device credential + `PairedDeviceSession`.
    pub fn exchange_pairing_token(
        &self,
        candidate: &str,
        device_label: &str,
    ) -> Option<PairedDeviceSession> {
        if let Ok(devices) = self.paired_devices.read() {
            for dev in devices.values() {
                if constant_time_token_eq(&dev.token, candidate) {
                    return Some(dev.clone());
                }
            }
        }

        let matched_bootstrap = {
            let mut guard = self.pairing_bootstrap_token.write().ok()?;
            match guard.as_deref() {
                Some(btok) if constant_time_token_eq(btok, candidate) => {
                    *guard = None; // One-time QR exchange: invalidate bootstrap token once redeemed.
                    true
                }
                _ => false,
            }
        };
        if !matched_bootstrap {
            return None;
        }

        let per_device_token = generate_session_token().ok()?;
        static DEVICE_COUNTER: AtomicU64 = AtomicU64::new(1);
        let seq = DEVICE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(0);
        let clean_label = if device_label.trim().is_empty() {
            format!("Phone #{seq}")
        } else {
            device_label.chars().take(48).collect()
        };
        let session = PairedDeviceSession {
            device_id: format!("dev-{seq}"),
            label: clean_label,
            token: per_device_token,
            created_at_ms: now_ms,
        };
        if let Ok(mut devices) = self.paired_devices.write() {
            devices.insert(session.device_id.clone(), session.clone());
        }
        Some(session)
    }

    pub fn list_paired_devices(&self) -> Vec<PairedDeviceInfo> {
        let Ok(devices) = self.paired_devices.read() else {
            return Vec::new();
        };
        let mut out: Vec<PairedDeviceInfo> = devices
            .values()
            .map(|d| PairedDeviceInfo {
                device_id: d.device_id.clone(),
                label: d.label.clone(),
                created_at_ms: d.created_at_ms,
            })
            .collect();
        out.sort_by_key(|d| d.created_at_ms);
        out
    }

    pub fn revoke_paired_device(&self, device_id: &str) -> bool {
        let removed = self
            .paired_devices
            .write()
            .map(|mut map| map.remove(device_id).is_some())
            .unwrap_or(false);
        if removed {
            let next_epoch = self.session_revoke_tx.borrow().wrapping_add(1);
            let _ = self.session_revoke_tx.send(next_epoch);
        }
        removed
    }

    pub fn is_allowed_host(&self, host_only: &str) -> bool {
        let norm = host_only.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return false;
        }
        self.allowed_hosts
            .read()
            .map(|set| set.contains(&norm))
            .unwrap_or(false)
    }

    /// Reads current audio health combining live lock-free atomics (if attached) with metadata.
    pub fn current_audio_health(&self) -> AudioHealthSnapshot {
        let mut snapshot = self
            .health_snapshot
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        if let Some(wd) = &self.watchdog {
            snapshot.watchdog_state = wd.status().into();
        }
        if let Some(sz) = &self.silent_zero_detector {
            snapshot.silent_zero_mic_detected = sz.is_detected();
        }
        snapshot
    }

    /// Broadcasts a `ServerEvent` to all connected WebSocket clients simultaneously.
    pub fn broadcast_event(&self, event: ServerEvent) {
        let _ = self.event_tx.send(event);
    }

    /// Dispatches a decoded `ClientCommand` into the lock-free audio pipeline (<5 ms, zero audio locks).
    pub fn dispatch_client_command(&self, cmd: ClientCommand) {
        // R8: Reject non-finite gain/ducking payloads from untrusted network inputs.
        let sanitized_cmd = match cmd {
            ClientCommand::SetBusGain {
                bus,
                gain_db,
                muted,
            } => {
                if !gain_db.is_finite() {
                    warn!("rejected non-finite WS SetBusGain gain_db");
                    return;
                }
                ClientCommand::SetBusGain {
                    bus,
                    gain_db: sanitize_bus_gain_db(gain_db),
                    muted,
                }
            }
            ClientCommand::SetAutoDucking {
                enabled,
                attenuation_db,
            } => {
                if let Some(att) = attenuation_db {
                    if !att.is_finite() {
                        warn!("rejected non-finite WS SetAutoDucking attenuation_db");
                        return;
                    }
                }
                ClientCommand::SetAutoDucking {
                    enabled,
                    attenuation_db: Some(sanitize_ducking_db(
                        attenuation_db.unwrap_or(DEFAULT_DUCKING_DB),
                    )),
                }
            }
            other => other,
        };

        // R9: Set dedicated atomic panic flag immediately so trigger bursts cannot swallow PanicStopAll.
        if matches!(sanitized_cmd, ClientCommand::PanicStopAll) {
            self.telemetry.panic_requested.store(true, Ordering::Release);
        }

        // 1. Non-blocking push to M5/host command consumer (`try_send` is lock-free).
        if let Err(err) = self.client_cmd_tx.try_send(sanitized_cmd.clone()) {
            warn!("client command queue full or closed: {err}");
        }

        // 2. Immediate lock-free translation to `MixerCommand` when a mixer channel is attached.
        if let Some(mixer_tx) = &self.mixer_cmd_tx {
            match &sanitized_cmd {
                ClientCommand::TriggerPad { pad_id } => {
                    let voice = self
                        .pad_voices
                        .read()
                        .ok()
                        .and_then(|map| map.get(pad_id).cloned());
                    if let Some(v) = voice {
                        let header_frames = (v.header_interleaved.len() / 2) as u64;
                        let mut tail_consumer: Option<HeapCons<f32>> = None;
                        let mut tail_finished: Option<Arc<AtomicBool>> = None;
                        if let Some(ref src_path) = v.source_path {
                            if v.total_frames > header_frames {
                                let hdr_meta = CachedClipHeader {
                                    header_interleaved: Arc::clone(&v.header_interleaved),
                                    total_frames: v.total_frames,
                                    source_sample_rate: klipdeck_audio::INTERNAL_SAMPLE_RATE_HZ,
                                    source_channels: klipdeck_audio::INTERNAL_CHANNELS,
                                    measured_lufs: -14.0,
                                    lufs_gain_db: 0.0,
                                    duration_ms: 0,
                                    peak_waveform: Vec::new(),
                                    source_path: src_path.clone(),
                                };
                                if let Ok(mut tail_handle) = start_tail_stream(&hdr_meta) {
                                    let (_, dummy_cons) = HeapRb::<f32>::new(1).split();
                                    let real_cons =
                                        std::mem::replace(&mut tail_handle.consumer, dummy_cons);
                                    tail_finished = Some(Arc::clone(&tail_handle.finished));
                                    tail_consumer = Some(real_cons);
                                    if let Ok(mut tails) = self.active_ws_tails.lock() {
                                        tails.retain(|t| !t.finished.load(Ordering::Acquire));
                                        tails.push(tail_handle);
                                    }
                                }
                            }
                        }

                        let payload = TriggerVoicePayload {
                            pad_hash: hash_id(&v.pad_id),
                            choke_hash: v.choke_group.as_deref().map(hash_id),
                            bus: v.bus,
                            mode: v.mode,
                            gain_linear: v.gain_linear,
                            header_interleaved: v.header_interleaved,
                            tail_consumer,
                            tail_finished,
                            loop_start_frame: v.loop_start_frame,
                            loop_end_frame: v.loop_end_frame,
                        };
                        let _ = mixer_tx.try_send(MixerCommand::TriggerVoice(payload));
                    }
                }
                ClientCommand::ReleasePad { pad_id } => {
                    let _ = mixer_tx.try_send(MixerCommand::ReleasePad {
                        pad_hash: hash_id(pad_id),
                    });
                }
                ClientCommand::StopPad { pad_id } => {
                    let _ = mixer_tx.try_send(MixerCommand::StopPad {
                        pad_hash: hash_id(pad_id),
                    });
                }
                ClientCommand::PanicStopAll => {
                    let _ = mixer_tx.try_send(MixerCommand::PanicStopAll);
                }
                ClientCommand::SetBusGain {
                    bus,
                    gain_db,
                    muted,
                } => {
                    let _ = mixer_tx.try_send(MixerCommand::SetBusGain {
                        bus: *bus,
                        gain_db: sanitize_bus_gain_db(*gain_db),
                        muted: *muted,
                    });
                }
                ClientCommand::SetAutoDucking {
                    enabled,
                    attenuation_db,
                } => {
                    let _ = mixer_tx.try_send(MixerCommand::SetAutoDucking {
                        enabled: *enabled,
                        attenuation_db: sanitize_ducking_db(
                            attenuation_db.unwrap_or(DEFAULT_DUCKING_DB),
                        ),
                    });
                }
                ClientCommand::RequestClipSnapshot { .. }
                | ClientCommand::SaveTrimmedClip { .. } => {}
            }
        }

        // 3. Keep the HTTP/WS `StateSyncSnapshot` coherent and broadcast if standalone mixer handles it.
        let mut updated_snapshot_event: Option<ServerEvent> = None;
        match &sanitized_cmd {
            ClientCommand::PanicStopAll => {
                if let Ok(mut guard) = self.state_snapshot.write() {
                    guard.active_pads.clear();
                    if self.mixer_cmd_tx.is_some() {
                        updated_snapshot_event = Some(guard.to_server_event());
                    }
                }
            }
            ClientCommand::SetBusGain {
                bus,
                gain_db,
                muted,
            } => {
                if let Ok(mut guard) = self.state_snapshot.write() {
                    if let Some(entry) = guard.bus_states.iter_mut().find(|b| b.bus == *bus) {
                        entry.gain_db = *gain_db;
                        entry.muted = *muted;
                    } else {
                        guard.bus_states.push(BusGainState {
                            bus: *bus,
                            gain_db: *gain_db,
                            muted: *muted,
                        });
                    }
                    if self.mixer_cmd_tx.is_some() {
                        updated_snapshot_event = Some(guard.to_server_event());
                    }
                }
            }
            ClientCommand::SetAutoDucking { enabled, .. } => {
                if let Ok(mut guard) = self.state_snapshot.write() {
                    guard.auto_ducking_enabled = *enabled;
                    if self.mixer_cmd_tx.is_some() {
                        updated_snapshot_event = Some(guard.to_server_event());
                    }
                }
            }
            _ => {}
        }
        if let Some(evt) = updated_snapshot_event {
            self.broadcast_event(evt);
        }
    }

    /// Reads a 20 Hz `ServerEvent::VuLevels` frame from lock-free `MixerTelemetry` atomics.
    pub fn snapshot_vu_levels(&self) -> ServerEvent {
        let f32_from_bits = |bits: u32| -> f32 { f32::from_bits(bits).clamp(0.0, 4.0) };

        let mic_l = linear_to_db(f32_from_bits(
            self.telemetry.mic_peak_l_bits.load(Ordering::Acquire),
        ));
        let mic_r = linear_to_db(f32_from_bits(
            self.telemetry.mic_peak_r_bits.load(Ordering::Acquire),
        ));
        let amb_l = linear_to_db(f32_from_bits(
            self.telemetry.ambience_peak_l_bits.load(Ordering::Acquire),
        ));
        let amb_r = linear_to_db(f32_from_bits(
            self.telemetry.ambience_peak_r_bits.load(Ordering::Acquire),
        ));
        let sfx_l = linear_to_db(f32_from_bits(
            self.telemetry.sfx_peak_l_bits.load(Ordering::Acquire),
        ));
        let sfx_r = linear_to_db(f32_from_bits(
            self.telemetry.sfx_peak_r_bits.load(Ordering::Acquire),
        ));
        let mon_l = linear_to_db(f32_from_bits(
            self.telemetry.monitor_peak_l_bits.load(Ordering::Acquire),
        ));
        let mon_r = linear_to_db(f32_from_bits(
            self.telemetry.monitor_peak_r_bits.load(Ordering::Acquire),
        ));
        let ducking_active = self.telemetry.ducking_active.load(Ordering::Acquire);

        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(0);

        ServerEvent::VuLevels {
            timestamp_ms,
            buses: vec![
                BusVuLevel {
                    bus: BusId::Mic,
                    peak_db_l: mic_l,
                    peak_db_r: mic_r,
                    rms_db_l: mic_l,
                    rms_db_r: mic_r,
                },
                BusVuLevel {
                    bus: BusId::Ambience,
                    peak_db_l: amb_l,
                    peak_db_r: amb_r,
                    rms_db_l: amb_l,
                    rms_db_r: amb_r,
                },
                BusVuLevel {
                    bus: BusId::Sfx,
                    peak_db_l: sfx_l,
                    peak_db_r: sfx_r,
                    rms_db_l: sfx_l,
                    rms_db_r: sfx_r,
                },
                BusVuLevel {
                    bus: BusId::Monitor,
                    peak_db_l: mon_l,
                    peak_db_r: mon_r,
                    rms_db_l: mon_l,
                    rms_db_r: mon_r,
                },
            ],
            ducking_active,
        }
    }
}

/// RAII guard ensuring `active_clients` is always decremented when a WebSocket task exits.
struct ActiveClientGuard {
    state: Arc<ServerState>,
}

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.state.active_clients.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Spawns a single-owner Tokio forwarder draining `mpsc::Receiver<MixerCommand>` into the
/// lock-free `ringbuf::HeapProd<MixerCommand>` consumed by the real-time audio thread.
pub fn spawn_mixer_command_forwarder(
    mut rx: mpsc::Receiver<MixerCommand>,
    mut prod: HeapProd<MixerCommand>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                maybe_cmd = rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    if prod.try_push(cmd).is_err() {
                        warn!("audio mixer command ringbuffer full; dropping command");
                    }
                }
            }
        }
    })
}

/// Spawns the 20 Hz `ServerEvent::VuLevels` broadcaster task.
pub fn spawn_vu_broadcaster(
    state: Arc<ServerState>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = interval(VU_BROADCAST_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    if state.active_clients.load(Ordering::Relaxed) > 0 {
                        let vu = state.snapshot_vu_levels();
                        let _ = state.event_tx.send(vu);
                    }
                }
            }
        }
    })
}

/// Handles a single authenticated WebSocket connection with bidirectional JSON streaming,
/// per-device revocation enforcement, and 5-second Ping/Pong heartbeat cleanup.
pub async fn handle_ws_connection(
    socket: WebSocket,
    state: Arc<ServerState>,
    authenticated_token: Option<String>,
) {
    state.active_clients.fetch_add(1, Ordering::AcqRel);
    let _client_guard = ActiveClientGuard {
        state: Arc::clone(&state),
    };

    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut broadcast_rx = state.event_tx.subscribe();
    let mut revoke_rx = state.session_revoke_tx.subscribe();

    // Send immediate StateSync + AudioHealthStatus snapshots to the newly connected client.
    let initial_sync = state
        .state_snapshot
        .read()
        .map(|g| g.to_server_event())
        .unwrap_or_else(|_| StateSyncSnapshot::default().to_server_event());
    if let Ok(json) = serde_json::to_string(&initial_sync) {
        if ws_tx.send(Message::Text(json.into())).await.is_err() {
            return;
        }
    }

    let initial_health = state.current_audio_health().to_server_event();
    if let Ok(json) = serde_json::to_string(&initial_health) {
        if ws_tx.send(Message::Text(json.into())).await.is_err() {
            return;
        }
    }

    let mut heartbeat = interval(state.heartbeat_interval);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Consume the immediate first tick so the first Ping fires after `heartbeat_interval`.
    heartbeat.tick().await;
    let mut last_pong = Instant::now();

    loop {
        tokio::select! {
            _ = revoke_rx.changed() => {
                if let Some(ref tok) = authenticated_token {
                    if !state.is_token_valid(tok) {
                        debug!("closing revoked WebSocket session");
                        let _ = ws_tx.send(Message::Close(None)).await;
                        break;
                    }
                }
            }

            _ = heartbeat.tick() => {
                if last_pong.elapsed() > state.heartbeat_timeout {
                    debug!("closing stale WebSocket client after heartbeat timeout");
                    let _ = ws_tx.send(Message::Close(None)).await;
                    break;
                }
                if ws_tx.send(Message::Ping(Bytes::from_static(b"klipdeck"))).await.is_err() {
                    break;
                }
            }

            broadcast_res = broadcast_rx.recv() => {
                match broadcast_res {
                    Ok(event) => {
                        match serde_json::to_string(&event) {
                            Ok(json) => {
                                if ws_tx.send(Message::Text(json.into())).await.is_err() {
                                    break;
                                }
                            }
                            Err(err) => {
                                warn!("failed to serialize ServerEvent: {err}");
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        debug!("WebSocket broadcast lagged by {skipped} frames");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        break;
                    }
                }
            }

            ws_msg = ws_rx.next() => {
                match ws_msg {
                    Some(Ok(Message::Text(text))) => {
                        last_pong = Instant::now();
                        match serde_json::from_str::<ClientCommand>(text.as_str()) {
                            Ok(cmd) => {
                                state.dispatch_client_command(cmd);
                            }
                            Err(err) => {
                                debug!("ignoring invalid ClientCommand JSON: {err}");
                            }
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        last_pong = Instant::now();
                        if let Ok(cmd) = serde_json::from_slice::<ClientCommand>(&bin) {
                            state.dispatch_client_command(cmd);
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_pong = Instant::now();
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        last_pong = Instant::now();
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break;
                    }
                    Some(Err(err)) => {
                        debug!("WebSocket receive error: {err}");
                        break;
                    }
                }
            }
        }
    }
}
